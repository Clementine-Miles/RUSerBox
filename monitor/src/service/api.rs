use std::{net::IpAddr, sync::Arc, time::Duration};

use chrono::Utc;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{self, HeaderMap},
};
use sbm_parser::protocol;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    sync::{Semaphore, watch},
    time,
};
use zeroize::Zeroizing;

use super::{
    LIVE_SAMPLE_MAX_AGE,
    collector::Snapshot,
    history::{History, Window},
    velocity::Velocity,
};
use crate::control::{Access, Control, Error};

type Reply = Response<Full<Bytes>>;

#[derive(Clone)]
pub(super) struct State {
    control: Arc<Control>,
    workers: Arc<Semaphore>,
    history: Arc<History>,
    history_workers: Arc<Semaphore>,
    snapshot: watch::Receiver<Option<Arc<Snapshot>>>,
    velocity: Arc<Velocity>,
}

impl State {
    pub fn new(
        control: Control,
        snapshot: watch::Receiver<Option<Arc<Snapshot>>>,
        history: Arc<History>,
        velocity: Arc<Velocity>,
    ) -> Self {
        Self {
            control: Arc::new(control),
            workers: Arc::new(Semaphore::new(8)),
            history,
            history_workers: Arc::new(Semaphore::new(2)),
            snapshot,
            velocity,
        }
    }

    pub async fn response(&self, peer: IpAddr, req: Request<Incoming>) -> Reply {
        self.route(peer, req).await.unwrap_or_else(problem)
    }

    async fn route(&self, peer: IpAddr, req: Request<Incoming>) -> Result<Reply, Error> {
        let path = req.uri().path();
        if !path.starts_with("/api/v1/") {
            return Ok(not_found());
        }
        if req.method() == Method::GET && path == "/api/v1/health" {
            return Ok(json_reply(
                StatusCode::OK,
                json!({
                    "status": "ok",
                    "protocol": protocol::PROTOCOL,
                    "min_client_protocol": protocol::MIN_CLIENT_PROTOCOL,
                }),
            ));
        }
        if req.method() == Method::OPTIONS {
            return Ok(empty());
        }
        let is_upgrade = path.ends_with("/ws")
            && req
                .headers()
                .get(header::UPGRADE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
        if is_upgrade {
            return Ok(not_found());
        }
        let named = req
            .headers()
            .get(protocol::HEADER)
            .map(|value| value.to_str().unwrap_or(""));
        let Some(client) = protocol::client_protocol(named) else {
            return Ok(json_reply(
                StatusCode::BAD_REQUEST,
                json!({"error": "bad_protocol"}),
            ));
        };
        if !protocol::agent_serves(client) {
            return Ok(json_reply(
                StatusCode::UPGRADE_REQUIRED,
                json!({
                    "error": "client_too_old",
                    "protocol": protocol::PROTOCOL,
                    "min_client_protocol": protocol::MIN_CLIENT_PROTOCOL,
                }),
            ));
        }

        match (req.method(), path) {
            (&Method::POST, "/api/v1/login") => {
                let agent = req
                    .headers()
                    .get(header::USER_AGENT)
                    .and_then(|name| name.to_str().ok())
                    .map(str::to_owned);
                let input: LoginBody = body(req.into_body()).await?;
                let name = label(input.name.as_deref(), agent.as_deref());
                let password = Zeroizing::new(input.password);
                let result = self
                    .control(move |control| {
                        control.login(peer, &password, input.device.as_deref(), &name)
                    })
                    .await?;
                Ok(json_reply(StatusCode::OK, json!(result)))
            }
            (&Method::GET, "/api/v1/capabilities") => {
                let access = self.access(req.headers()).await?;
                let history = self.history.clone();
                let oldest =
                    blocking(&self.workers, move || history.oldest().ok().flatten()).await?;
                let mut body = json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "access": {"ok": access == Access::Owner},
                    "features": [],
                    "platform": "linux",
                    "retention_days": self.history.retention_days,
                    "oldest_sample": oldest,
                });
                if client == protocol::UNNAMED {
                    body["remote_access"] = json!({
                        "terminal": false, "full_access": false,
                        "files": false, "stream": false, "listen": false,
                    });
                    let denied = json!({"ok": false, "why": "not_granted"});
                    body["grants"] = json!({
                        "shell": denied, "ssh_terminal": denied, "files": denied,
                        "connect": denied, "listen": denied, "virt": denied,
                    });
                }
                Ok(json_reply(StatusCode::OK, body))
            }
            (&Method::GET, "/api/v1/metrics/history") => {
                self.access(req.headers()).await?;
                let window = match Window::parse(req.uri().query().unwrap_or(""), Utc::now()) {
                    Ok(window) => window,
                    Err(description) => {
                        return Ok(json_reply(
                            StatusCode::BAD_REQUEST,
                            json!({"error": description}),
                        ));
                    }
                };
                let history = self.history.clone();
                let response =
                    match blocking(&self.history_workers, move || history.read(window)).await? {
                        Ok(points) => json_reply(StatusCode::OK, points),
                        Err(_) => json_reply(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            json!({"error": "metrics_history_unavailable"}),
                        ),
                    };
                Ok(response)
            }
            (&Method::GET, "/api/v1/velocity") => {
                self.access(req.headers()).await?;
                Ok(json_reply(StatusCode::OK, self.velocity.current()))
            }
            (&Method::GET, "/api/v1/velocity/history") => {
                self.access(req.headers()).await?;
                let query = req.uri().query().unwrap_or("");
                Ok(json_reply(StatusCode::OK, self.velocity.history(query)))
            }
            (&Method::GET, "/api/v1/status" | "/api/v1/metrics") => {
                self.access(req.headers()).await?;
                let sample = self.snapshot.borrow();
                let Some(snapshot) = sample
                    .as_ref()
                    .filter(|sample| sample.taken.elapsed() < LIVE_SAMPLE_MAX_AGE)
                else {
                    return Ok(json_reply(
                        StatusCode::SERVICE_UNAVAILABLE,
                        json!({"error": "metrics_unavailable"}),
                    ));
                };
                let value = if path == "/api/v1/status" {
                    &snapshot.status
                } else {
                    &snapshot.metrics
                };
                Ok(json_reply(StatusCode::OK, value))
            }
            (&Method::PUT, "/api/v1/me/password") => {
                let owner = self.owner(req.headers()).await?;
                let input: PasswordBody = body(req.into_body()).await?;
                let current = Zeroizing::new(input.current_password);
                let password = Zeroizing::new(input.new_password);
                self.control(move |control| {
                    control.change_password(peer, &owner, &current, &password)
                })
                .await?;
                Ok(empty())
            }
            (&Method::POST | &Method::DELETE, "/api/v1/watch-token") => {
                let revoke = req.method() == Method::DELETE;
                let owner = self.owner(req.headers()).await?;
                let input: WatchBody = body(req.into_body()).await?;
                if revoke {
                    self.control(move |control| control.revoke_watch(&owner, &input.client_id))
                        .await?;
                    Ok(json_reply(StatusCode::OK, json!({"status": "revoked"})))
                } else {
                    let watch = self
                        .control(move |control| control.issue_watch(&owner, &input.client_id))
                        .await?;
                    Ok(json_reply(StatusCode::OK, json!(watch)))
                }
            }
            _ => Ok(not_found()),
        }
    }

    async fn control<R: Send + 'static>(
        &self,
        operation: impl FnOnce(&Control) -> Result<R, Error> + Send + 'static,
    ) -> Result<R, Error> {
        let control = self.control.clone();
        blocking(&self.workers, move || operation(&control)).await?
    }

    async fn access(&self, headers: &HeaderMap) -> Result<Access, Error> {
        let token = bearer(headers)?;
        self.control(move |control| control.access(&token)).await
    }

    async fn owner(&self, headers: &HeaderMap) -> Result<Zeroizing<String>, Error> {
        let token = bearer(headers)?;
        self.control(move |control| {
            if control.access(&token)? == Access::Owner {
                Ok(token)
            } else {
                Err(Error::Unauthorized)
            }
        })
        .await
    }
}

async fn blocking<R: Send + 'static>(
    workers: &Arc<Semaphore>,
    operation: impl FnOnce() -> R + Send + 'static,
) -> Result<R, Error> {
    let permit = workers
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::Worker)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation()
    })
    .await
    .map_err(|_| Error::Worker)
}

#[derive(Deserialize)]
struct LoginBody {
    password: String,
    device: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct PasswordBody {
    #[serde(default)]
    current_password: String,
    new_password: String,
}

#[derive(Deserialize)]
struct WatchBody {
    client_id: String,
}

async fn body<T: serde::de::DeserializeOwned>(input: Incoming) -> Result<T, Error> {
    let bytes = time::timeout(Duration::from_secs(5), Limited::new(input, 8192).collect())
        .await
        .map_err(|_| Error::Invalid)?
        .map_err(|_| Error::Invalid)?
        .to_bytes();
    serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)
}

fn bearer(headers: &HeaderMap) -> Result<Zeroizing<String>, Error> {
    let value = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .ok_or(Error::Unauthorized)?;
    let (scheme, token) = value.split_once(' ').ok_or(Error::Unauthorized)?;
    if !scheme.eq_ignore_ascii_case("Bearer")
        || token.is_empty()
        || token.len() > 128
        || token.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return Err(Error::Unauthorized);
    }
    Ok(Zeroizing::new(token.to_owned()))
}

fn label(name: Option<&str>, user_agent: Option<&str>) -> String {
    name.filter(|name| !name.trim().is_empty())
        .or(user_agent)
        .unwrap_or("")
        .split(|ch: char| ch.is_whitespace() || ch.is_control())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect()
}

fn json_reply(status: StatusCode, value: impl Serialize) -> Reply {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Full::new(Bytes::from(
            serde_json::to_vec(&value).expect("serializable response"),
        )))
        .expect("fixed response headers")
}

fn empty() -> Reply {
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .body(Full::new(Bytes::new()))
        .expect("fixed response")
}

fn not_found() -> Reply {
    json_reply(
        StatusCode::NOT_FOUND,
        json!({"error":"not_found", "message":"Monitor route unavailable"}),
    )
}

fn problem(error: Error) -> Reply {
    let (status, code, message) = match &error {
        Error::Unauthorized => (
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Invalid or expired credential",
        ),
        Error::Reauth => (
            StatusCode::FORBIDDEN,
            "reauth",
            "The current password did not match",
        ),
        Error::Throttled(_) => (
            StatusCode::TOO_MANY_REQUESTS,
            "throttled",
            "Try again later",
        ),
        Error::Invalid => (StatusCode::BAD_REQUEST, "bad_request", "Invalid request"),
        Error::Worker => (
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "Monitor is busy",
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Monitor control operation failed",
        ),
    };
    let mut response = json_reply(status, json!({"error": code, "message": message}));
    if let Error::Throttled(seconds) = error {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, seconds.into());
    }
    response
}
