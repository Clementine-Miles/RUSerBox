//! Bounded HTTP requests for one explicitly configured Monitor authority.

use std::{
    fmt,
    net::IpAddr,
    sync::{Arc, OnceLock},
    time::Duration,
};

use http_body_util::{BodyExt, Full};
use hyper::{
    Method, Request, StatusCode, Uri, body::Bytes, client::conn::http1, header,
    http::uri::Authority,
};
use hyper_util::rt::TokioIo;
use ring::digest::{SHA256, digest};
use ruserbox_protocol::{
    self as protocol, Capabilities, HealthResponse, LoginRequest, LoginResponse,
    MetricsHistoryPoint, ProtocolError,
    metrics::{LiveMetrics, Velocity},
};
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use serde::de::DeserializeOwned;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    task::JoinHandle,
    time::timeout,
};
use tokio_rustls::TlsConnector;
use zeroize::{Zeroize, Zeroizing};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const CONTROL_BYTES: usize = 16 * 1024;
const METRICS_BYTES: usize = 2 * 1024 * 1024;
const HISTORY_POINTS: usize = 120;
pub(crate) const MAX_PASSWORD_BYTES: usize = 1024;
pub(crate) const MAX_TOKEN_BYTES: usize = 128;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    authority: Authority,
    host: String,
    port: u16,
    transport: Transport,
}

#[derive(Clone, PartialEq, Eq)]
enum Transport {
    Https(Option<[u8; 32]>),
    Loopback,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    Endpoint,
    Insecure,
    PinFormat,
    Certificate,
    PinMismatch,
    Credential,
    Unauthorized,
    UnsupportedProtocol,
    Timeout,
    Network,
    Response,
    Limit,
    MetricsUnavailable,
    Throttled(Option<u64>),
    Http(u16),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Endpoint => {
                f.write_str("Enter a Monitor origin such as https://monitor.example:9443")
            }
            Self::Insecure => f.write_str(
                "Plain HTTP requires explicit permission and a numeric loopback address",
            ),
            Self::PinFormat => {
                f.write_str("The HTTPS certificate pin must contain 64 SHA-256 hex digits")
            }
            Self::Certificate => f.write_str("Monitor TLS verification failed"),
            Self::PinMismatch => {
                f.write_str("Monitor TLS leaf certificate does not match the configured pin")
            }
            Self::Credential => f.write_str("Invalid Monitor credential"),
            Self::Unauthorized => {
                f.write_str("Monitor credentials were rejected, revoked or expired")
            }
            Self::UnsupportedProtocol => {
                f.write_str("The Monitor and client protocol versions are incompatible")
            }
            Self::Timeout => f.write_str("The Monitor request timed out"),
            Self::Network => f.write_str("Could not communicate with the Monitor"),
            Self::Response => f.write_str("The Monitor returned a malformed response"),
            Self::Limit => f.write_str("The Monitor response exceeded its size limit"),
            Self::MetricsUnavailable => f.write_str("The Monitor has no fresh measurements"),
            Self::Throttled(Some(seconds)) => {
                write!(f, "Monitor rate limit. Try again in {seconds} seconds")
            }
            Self::Throttled(None) => f.write_str("Monitor rate limit. Try again later"),
            Self::Http(status) => write!(f, "Monitor request failed with HTTP {status}"),
        }
    }
}

impl Endpoint {
    pub(crate) fn parse(origin: &str, pin: &str, allow_loopback: bool) -> Result<Self, Error> {
        let origin = origin.trim();
        if origin.len() > 512 || origin.contains('#') {
            return Err(Error::Endpoint);
        }
        let uri: Uri = origin.parse().map_err(|_| Error::Endpoint)?;
        let authority = uri.authority().ok_or(Error::Endpoint)?.clone();
        if authority.as_str().contains('@')
            || !matches!(uri.path(), "" | "/")
            || uri.query().is_some()
        {
            return Err(Error::Endpoint);
        }
        let host = authority.host();
        let address = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
        let (transport, default_port) = match uri.scheme_str() {
            Some("https") => {
                ServerName::try_from(address).map_err(|_| Error::Endpoint)?;
                (Transport::Https(parse_pin(pin)?), 443)
            }
            Some("http")
                if allow_loopback && address.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) =>
            {
                if !pin.trim().is_empty() {
                    return Err(Error::PinFormat);
                }
                (Transport::Loopback, 80)
            }
            Some("http") => return Err(Error::Insecure),
            _ => return Err(Error::Endpoint),
        };
        let port = match authority.as_str().get(host.len()..) {
            Some("") => default_port,
            Some(suffix) if suffix.starts_with(':') => authority
                .port_u16()
                .filter(|p| *p != 0)
                .ok_or(Error::Endpoint)?,
            _ => return Err(Error::Endpoint),
        };
        Ok(Self {
            host: address.to_owned(),
            authority,
            port,
            transport,
        })
    }

    pub(crate) fn origin(&self) -> String {
        let scheme = match self.transport {
            Transport::Https(_) => "https",
            Transport::Loopback => "http",
        };
        format!("{scheme}://{}", self.authority)
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Bytes,
        limit: usize,
    ) -> Result<T, Error> {
        timeout(
            REQUEST_TIMEOUT,
            self.exchange(method, path, token, body, limit),
        )
        .await
        .map_err(|_| Error::Timeout)?
    }

    async fn exchange<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Bytes,
        limit: usize,
    ) -> Result<T, Error> {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, self.authority.as_str())
            .header(header::CONNECTION, "close")
            .header(header::USER_AGENT, "RUSerBox Android")
            .header(header::ACCEPT, "application/json")
            .header(protocol::HEADER, protocol::PROTOCOL.to_string());
        if !body.is_empty() {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        if let Some(token) = token {
            let mut value =
                header::HeaderValue::from_str(&Zeroizing::new(format!("Bearer {token}")))
                    .map_err(|_| Error::Credential)?;
            value.set_sensitive(true);
            builder = builder.header(header::AUTHORIZATION, value);
        }
        let request = builder.body(Full::new(body)).map_err(|_| Error::Response)?;
        let stream = timeout(
            CONNECT_TIMEOUT,
            TcpStream::connect((self.host.as_str(), self.port)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::Network)?;
        match &self.transport {
            Transport::Loopback => fetch(stream, request, limit).await,
            Transport::Https(pin) => {
                let name = ServerName::try_from(self.host.clone()).map_err(|_| Error::Endpoint)?;
                let tls = tls_connector()?
                    .connect(name, stream)
                    .await
                    .map_err(|error| {
                        if error
                            .get_ref()
                            .is_some_and(|source| source.is::<rustls::Error>())
                        {
                            Error::Certificate
                        } else {
                            Error::Network
                        }
                    })?;
                if let Some(pin) = pin {
                    let leaf = tls
                        .get_ref()
                        .1
                        .peer_certificates()
                        .and_then(|chain| chain.first())
                        .ok_or(Error::Certificate)?;
                    if digest(&SHA256, leaf.as_ref()).as_ref() != pin {
                        return Err(Error::PinMismatch);
                    }
                }
                fetch(tls, request, limit).await
            }
        }
    }

    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        token: Option<&str>,
        limit: usize,
    ) -> Result<T, Error> {
        self.request(Method::GET, path, token, Bytes::new(), limit)
            .await
    }

    pub(crate) async fn connect(
        self,
        credential: Credential,
        device: Option<Arc<Device>>,
    ) -> Result<Session, Error> {
        match &credential {
            Credential::Owner(password)
                if password.is_empty() || password.len() > MAX_PASSWORD_BYTES =>
            {
                return Err(Error::Credential);
            }
            Credential::Watch(token) => validate_token(token)?,
            Credential::Owner(_) => (),
        }
        let health: HealthResponse = self.get(protocol::HEALTH_PATH, None, CONTROL_BYTES).await?;
        if health.status != "ok"
            || health.protocol < protocol::MIN_CLIENT_PROTOCOL
            || health.min_client_protocol > protocol::PROTOCOL
        {
            return Err(Error::UnsupportedProtocol);
        }
        let (bearer, device, owner) = match credential {
            Credential::Owner(mut password) => {
                let previous = device.filter(|device| device.endpoint == self);
                let token = previous.as_ref().map(|device| device.token.to_string());
                let mut login = LoginRequest {
                    password: std::mem::take(&mut *password),
                    device: token,
                    name: Some("RUSerBox Android".into()),
                };
                let body = serde_json::to_vec(&login);
                login.password.zeroize();
                login.device.zeroize();
                let body = Bytes::from_owner(Zeroizing::new(body.map_err(|_| Error::Credential)?));
                let response: LoginResponse = self
                    .request(
                        Method::POST,
                        protocol::LOGIN_PATH,
                        None,
                        body,
                        CONTROL_BYTES,
                    )
                    .await?;
                let bearer = Zeroizing::new(response.token);
                let device = response
                    .device
                    .map(|token| {
                        Arc::new(Device {
                            endpoint: self.clone(),
                            token: Zeroizing::new(token),
                        })
                    })
                    .or(previous);
                if let Some(device) = &device {
                    validate_token(&device.token)?;
                }
                (bearer, device, true)
            }
            Credential::Watch(token) => (token, None, false),
        };
        validate_token(&bearer)?;
        let capabilities = self
            .get(protocol::CAPABILITIES_PATH, Some(&bearer), CONTROL_BYTES)
            .await?;
        Ok(Session {
            endpoint: self,
            bearer,
            device,
            owner,
            capabilities,
        })
    }
}

pub(crate) enum Credential {
    Owner(Zeroizing<String>),
    Watch(Zeroizing<String>),
}

pub(crate) struct Device {
    endpoint: Endpoint,
    token: Zeroizing<String>,
}

pub(crate) struct Session {
    pub endpoint: Endpoint,
    bearer: Zeroizing<String>,
    pub device: Option<Arc<Device>>,
    pub owner: bool,
    pub capabilities: Capabilities,
}

impl Session {
    pub(crate) async fn snapshot(&self) -> Result<Snapshot, Error> {
        let live = self
            .endpoint
            .get(protocol::METRICS_PATH, Some(&self.bearer), METRICS_BYTES)
            .await?;
        let velocity = self
            .endpoint
            .get(protocol::VELOCITY_PATH, Some(&self.bearer), CONTROL_BYTES)
            .await?;
        Ok(Snapshot { live, velocity })
    }

    pub(crate) async fn history(&self, minutes: u16) -> Result<Vec<MetricsHistoryPoint>, Error> {
        let path = format!(
            "{}?minutes={}&max_points={HISTORY_POINTS}",
            protocol::METRICS_HISTORY_PATH,
            minutes.clamp(5, 24 * 60)
        );
        let data: Vec<MetricsHistoryPoint> = self
            .endpoint
            .get(&path, Some(&self.bearer), METRICS_BYTES)
            .await?;
        if data.len() > HISTORY_POINTS {
            return Err(Error::Limit);
        }
        Ok(data)
    }
}

pub(crate) struct Snapshot {
    pub live: LiveMetrics,
    pub velocity: Velocity,
}

fn validate_token(token: &str) -> Result<(), Error> {
    if token.is_empty()
        || token.len() > MAX_TOKEN_BYTES
        || !token.bytes().all(|byte| byte.is_ascii_graphic())
    {
        Err(Error::Credential)
    } else {
        Ok(())
    }
}

fn parse_pin(value: &str) -> Result<Option<[u8; 32]>, Error> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::PinFormat);
    }
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[i * 2..i * 2 + 2], 16).map_err(|_| Error::PinFormat)?;
    }
    Ok(Some(out))
}

fn tls_connector() -> Result<TlsConnector, Error> {
    static CONFIG: OnceLock<Result<Arc<ClientConfig>, Error>> = OnceLock::new();
    let config = CONFIG.get_or_init(|| {
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(|_| Error::Certificate)?
                .with_root_certificates(roots)
                .with_no_client_auth();
        Ok(Arc::new(config))
    });
    config
        .as_ref()
        .map(|config| TlsConnector::from(config.clone()))
        .map_err(|error| *error)
}

async fn fetch<T: DeserializeOwned>(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    request: Request<Full<Bytes>>,
    limit: usize,
) -> Result<T, Error> {
    let (mut sender, connection) = http1::Builder::new()
        .max_buf_size(64 * 1024)
        .max_headers(48)
        .handshake(TokioIo::new(stream))
        .await
        .map_err(|_| Error::Network)?;
    let _driver = Driver(tokio::spawn(connection));
    let response = sender
        .send_request(request)
        .await
        .map_err(|_| Error::Network)?;
    let status = response.status();
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok());
    if status == StatusCode::UNAUTHORIZED {
        return Err(Error::Unauthorized);
    }
    if status == StatusCode::UPGRADE_REQUIRED {
        return Err(Error::UnsupportedProtocol);
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err(Error::Throttled(retry_after));
    }
    let limit = if status.is_success() {
        limit
    } else {
        CONTROL_BYTES
    };
    let mut body = response.into_body();
    let mut bytes = Zeroizing::new(Vec::new());
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| Error::Response)?;
        if let Ok(data) = frame.into_data() {
            if data.len() > limit.saturating_sub(bytes.len()) {
                return Err(Error::Limit);
            }
            bytes.extend_from_slice(&data);
        }
    }
    if !status.is_success() {
        if status == StatusCode::SERVICE_UNAVAILABLE
            && serde_json::from_slice::<ProtocolError>(&bytes)
                .is_ok_and(|problem| problem.error == "metrics_unavailable")
        {
            return Err(Error::MetricsUnavailable);
        }
        return Err(Error::Http(status.as_u16()));
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::Response)
}

struct Driver(JoinHandle<Result<(), hyper::Error>>);

impl Drop for Driver {
    fn drop(&mut self) {
        self.0.abort();
    }
}
