use std::collections::HashSet;
use std::net::IpAddr;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use zeroize::Zeroizing;

use crate::attempt::Attempt;
use crate::{Credential, Endpoint, Error, HostIdentity};

pub(super) trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}

pub struct Login {
    pub host: HostIdentity,
    pub user: String,
    pub credential: Credential,
}

pub struct ProxyLogin {
    pub username: String,
    pub password: Zeroizing<String>,
}

pub struct Socks5Proxy {
    endpoint: Endpoint,
    auth: Option<ProxyLogin>,
}

impl Socks5Proxy {
    pub fn new(address: &str, port: u16, auth: Option<ProxyLogin>) -> Result<Self, Error> {
        if auth.as_ref().is_some_and(|a| {
            a.username.is_empty()
                || a.username.len() > 255
                || a.password.is_empty()
                || a.password.len() > 255
        }) {
            return Err(Error::InvalidProfile);
        }
        Ok(Self {
            endpoint: Endpoint::new(address, port)?,
            auth,
        })
    }

    async fn tunnel(&self, socket: &mut TcpStream, target: &Endpoint) -> Result<(), Error> {
        if target.address.contains('%') {
            return Err(Error::InvalidProfile);
        }
        let method = if self.auth.is_some() { 2 } else { 0 };
        socket
            .write_all(&[5, 1, method])
            .await
            .map_err(|_| Error::Network)?;
        let mut response = [0; 2];
        socket
            .read_exact(&mut response)
            .await
            .map_err(|_| Error::Network)?;
        if response[0] != 5 {
            return Err(Error::Protocol);
        }
        if response[1] != method {
            return Err(Error::ProxyAuthentication);
        }
        if let Some(auth) = &self.auth {
            let mut packet = Zeroizing::new(Vec::with_capacity(
                3 + auth.username.len() + auth.password.len(),
            ));
            packet.extend_from_slice(&[1, auth.username.len() as u8]);
            packet.extend_from_slice(auth.username.as_bytes());
            packet.push(auth.password.len() as u8);
            packet.extend_from_slice(auth.password.as_bytes());
            socket
                .write_all(&packet)
                .await
                .map_err(|_| Error::Network)?;
            socket
                .read_exact(&mut response)
                .await
                .map_err(|_| Error::Network)?;
            if response != [1, 0] {
                return Err(Error::ProxyAuthentication);
            }
        }
        let mut request = vec![5, 1, 0];
        match target.address.parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => {
                request.push(1);
                request.extend_from_slice(&ip.octets());
            }
            Ok(IpAddr::V6(ip)) => {
                request.push(4);
                request.extend_from_slice(&ip.octets());
            }
            Err(_) => {
                request.extend_from_slice(&[3, target.address.len() as u8]);
                request.extend_from_slice(target.address.as_bytes());
            }
        }
        request.extend_from_slice(&target.port.to_be_bytes());
        socket
            .write_all(&request)
            .await
            .map_err(|_| Error::Network)?;
        let mut header = [0; 4];
        socket
            .read_exact(&mut header)
            .await
            .map_err(|_| Error::Network)?;
        if header[0] != 5 || header[2] != 0 {
            return Err(Error::Protocol);
        }
        if header[1] != 0 {
            return Err(Error::Network);
        }
        let address_len = match header[3] {
            1 => 4,
            4 => 16,
            3 => match socket.read_u8().await.map_err(|_| Error::Network)? {
                0 => return Err(Error::Protocol),
                n => usize::from(n),
            },
            _ => return Err(Error::Protocol),
        };
        // Read exactly the bind address and port. The SSH banner may already
        // follow them in the same TCP segment.
        let mut bound = [0; 257];
        socket
            .read_exact(&mut bound[..address_len + 2])
            .await
            .map_err(|_| Error::Network)?;
        Ok(())
    }
}

/// The accounts and hops a routed login authenticates, without credentials.
/// Equal identities reach the same remote accounts through the same path, so
/// an authenticated connection can serve either.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RouteIdentity {
    hops: Vec<(HostIdentity, String)>,
    proxy: Option<(Endpoint, Option<String>)>,
}

impl RouteIdentity {
    /// Whether the saved profile authenticates any hop of this route: a
    /// change to its credentials or trust must not be served by a connection
    /// authenticated before the change.
    pub fn involves(&self, profile_id: &str) -> bool {
        self.hops
            .iter()
            .any(|(host, _)| host.profile_id() == profile_id)
    }
}

#[derive(Default)]
pub struct ConnectionRoute {
    pub proxy: Option<Socks5Proxy>,
    /// Ordered from the phone outward. Each hop has its own login and trust scope.
    pub jumps: Vec<Login>,
}

impl ConnectionRoute {
    /// Cache key for a login over this route. Credentials are excluded.
    pub fn identity(&self, target: &Login) -> RouteIdentity {
        RouteIdentity {
            hops: self
                .jumps
                .iter()
                .chain(std::iter::once(target))
                .map(|login| (login.host.clone(), login.user.clone()))
                .collect(),
            proxy: self.proxy.as_ref().map(|proxy| {
                (
                    proxy.endpoint.clone(),
                    proxy.auth.as_ref().map(|auth| auth.username.clone()),
                )
            }),
        }
    }

    pub(super) fn validate(&self, target: &Login) -> Result<(), Error> {
        let mut ids = HashSet::new();
        let mut endpoints = HashSet::new();
        for login in self.jumps.iter().chain(std::iter::once(target)) {
            if login.user.is_empty() {
                return Err(Error::InvalidProfile);
            }
            if !ids.insert(login.host.profile_id()) || !endpoints.insert(&login.host.endpoint) {
                return Err(Error::JumpCycle);
            }
        }
        Ok(())
    }

    pub(super) async fn connect_first(
        &self,
        attempt: &Attempt,
        first: &Endpoint,
    ) -> Result<TcpStream, Error> {
        let physical = self.proxy.as_ref().map_or(first, |p| &p.endpoint);
        let socket = TcpStream::connect((physical.address.as_str(), physical.port))
            .await
            .map_err(|_| Error::Network)?;
        socket.set_nodelay(true).map_err(|_| Error::Network)?;
        let socket = socket.into_std().map_err(|_| Error::Network)?;
        attempt.watch_socket(&socket)?;
        let mut socket = TcpStream::from_std(socket).map_err(|_| Error::Network)?;
        if let Some(proxy) = &self.proxy {
            proxy.tunnel(&mut socket, first).await?;
        }
        Ok(socket)
    }
}
