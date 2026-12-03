use std::{net::IpAddr, sync::Arc, time::Duration};

use chrono::Utc;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{self, HeaderMap},
};
use ruserbox_protocol::{self as protocol, Capabilities, CapabilityAccess, TerminalDenial};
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
    terminal::{self, Terminal},
    velocity::Velocity,
};
use crate::control::{Access, Control, Error};

type Reply = Response<Full<Bytes>>;

#[derive(Clone)]
pub(super) struct State {
    control: Arc<Control>,
    workers: Arc<Semaphore>,
    password_worker: Arc<Semaphore>,
    history: Arc<History>,
    history_workers: Arc<Semaphore>,
    snapshot: watch::Receiver<Option<Arc<Snapshot>>>,
    velocity: Arc<Velocity>,
    terminal: Arc<Terminal>,
    tls_active: bool,
}

impl State {
    pub fn new(
        control: Control,
        snapshot: watch::Receiver<Option<Arc<Snapshot>>>,
        history: Arc<History>,
        velocity: Arc<Velocity>,
        terminal: Terminal,
        tls_active: bool,
    ) -> Self {
        Self {
            control: Arc::new(control),
            workers: Arc::new(Semaphore::new(8)),
            password_worker: Arc::new(Semaphore::new(1)),
            history,
            history_workers: Arc::new(Semaphore::new(2)),
            snapshot,
            velocity,
            terminal: Arc::new(terminal),
            tls_active,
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
            return if path == "/api/v1/terminal/ws" {
                self.upgrade_terminal(peer, req).await
            } else {
                Ok(not_found())
            };
        }
        let client = match req.headers().get(protocol::HEADER) {
            None => None,
            Some(value) => match value
                .to_str()
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
            {
                Some(client) => Some(client),
                None => {
                    return Ok(json_reply(
                        StatusCode::BAD_REQUEST,
                        json!({"error": "bad_protocol"}),
                    ));
                }
            },
        };
        if client.is_none_or(|client| client < protocol::MIN_CLIENT_PROTOCOL) {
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
                    .control_job(&self.password_worker, move |control| {
                        control.login(peer, &password, input.device.as_deref(), &name)
                    })
                    .await?;
                Ok(json_reply(StatusCode::OK, json!(result)))
            }
            (&Method::GET, "/api/v1/capabilities") => {
                let access = self.access(req.headers()).await?;
                let owner = access == Access::Owner;
                let why = owner.then(|| self.terminal_denial(peer)).flatten();
                let history = self.history.clone();
                let oldest_sample = blocking(&self.history_workers, move || history.oldest())
                    .await?
                    .map_err(|_| Error::MetricsHistory)?;
                Ok(json_reply(
                    StatusCode::OK,
                    Capabilities {
                        version: env!("CARGO_PKG_VERSION").into(),
                        access: CapabilityAccess {
                            ok: owner && why.is_none(),
                            why,
                        },
                        features: if self.terminal.available() {
                            vec!["terminal".into()]
                        } else {
                            Vec::new()
                        },
                        platform: "linux".into(),
                        retention_days: self.history.retention_days,
                        oldest_sample,
                    },
                ))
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
                let points = blocking(&self.history_workers, move || history.read(window))
                    .await?
                    .map_err(|_| Error::MetricsHistory)?;
                Ok(json_reply(StatusCode::OK, points))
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
            (&Method::POST, "/api/v1/ws-ticket") => {
                let token = bearer(req.headers())?;
                let changes = self.control.authorization_changes();
                let generation = *changes.borrow();
                let owner = self
                    .control(move |control| control.owner_lease(&token))
                    .await?;
                let TicketBody {
                    purpose: TicketPurpose::Terminal,
                } = body(req.into_body()).await?;
                if let Some(why) = self.terminal_denial(peer) {
                    return Ok(terminal_forbidden(why));
                }
                if *changes.borrow() != generation {
                    return Err(Error::Unauthorized);
                }
                Ok(json_reply(
                    StatusCode::OK,
                    self.terminal.issue(owner, generation)?,
                ))
            }
            (&Method::PUT, "/api/v1/me/password") => {
                let owner = self.owner(req.headers()).await?;
                let input: PasswordBody = body(req.into_body()).await?;
                let current = Zeroizing::new(input.current_password);
                let password = Zeroizing::new(input.new_password);
                self.control_job(&self.password_worker, move |control| {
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

    fn terminal_denial(&self, peer: IpAddr) -> Option<TerminalDenial> {
        if !self.tls_active && !peer.is_loopback() {
            Some(TerminalDenial::InsecureTransport)
        } else if !self.terminal.available() {
            Some(TerminalDenial::TerminalUnavailable)
        } else {
            None
        }
    }

    async fn upgrade_terminal(
        &self,
        peer: IpAddr,
        mut req: Request<Incoming>,
    ) -> Result<Reply, Error> {
        use tokio_tungstenite::tungstenite::handshake::server::create_response_with_body;

        if !terminal::origin_allowed(req.headers(), self.tls_active) {
            return Err(Error::Unauthorized);
        }
        if let Some(why) = self.terminal_denial(peer) {
            return Ok(terminal_forbidden(why));
        }
        let offered = terminal::subprotocol(req.headers()).ok_or(Error::Unauthorized)?;
        let mut response = create_response_with_body(&req, || Full::new(Bytes::new()))
            .map_err(|_| Error::Invalid)?;
        let selected = header::HeaderValue::from_str(offered).map_err(|_| Error::Invalid)?;
        let authorized = self
            .terminal
            .authorize(offered, self.control.authorization_changes())?;
        let owner = authorized.owner;
        self.control(move |control| control.check_owner_lease(owner))
            .await?;
        response
            .headers_mut()
            .insert(header::SEC_WEBSOCKET_PROTOCOL, selected);
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        let upgrade = hyper::upgrade::on(&mut req);
        tokio::spawn(authorized.run(upgrade, self.control.clone()));
        Ok(response)
    }

    async fn control<R: Send + 'static>(
        &self,
        operation: impl FnOnce(&Control) -> Result<R, Error> + Send + 'static,
    ) -> Result<R, Error> {
        self.control_job(&self.workers, operation).await
    }

    async fn control_job<R: Send + 'static>(
        &self,
        workers: &Arc<Semaphore>,
        operation: impl FnOnce(&Control) -> Result<R, Error> + Send + 'static,
    ) -> Result<R, Error> {
        let control = self.control.clone();
        blocking(workers, move || operation(&control)).await?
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

#[derive(Deserialize)]
struct TicketBody {
    purpose: TicketPurpose,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum TicketPurpose {
    Terminal,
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

fn terminal_forbidden(why: TerminalDenial) -> Reply {
    json_reply(
        StatusCode::FORBIDDEN,
        json!({"error": "forbidden", "why": why}),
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
        Error::TicketCapacity(_) => (
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_tickets",
            "Too many outstanding WebSocket tickets",
        ),
        Error::Invalid => (StatusCode::BAD_REQUEST, "bad_request", "Invalid request"),
        Error::Worker => (
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "Monitor is busy",
        ),
        Error::MetricsHistory => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "metrics_history_unavailable",
            "Monitor metrics history is unavailable",
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Monitor control operation failed",
        ),
    };
    let mut response = json_reply(status, json!({"error": code, "message": message}));
    if let Error::Throttled(seconds) | Error::TicketCapacity(seconds) = error {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, seconds.into());
    }
    response
}
