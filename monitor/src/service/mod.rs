mod api;
mod collector;
mod history;
mod terminal;
mod velocity;

pub(crate) use history::{DEFAULT_RETENTION_DAYS, History, MAX_RETENTION_DAYS};

use std::{convert::Infallible, io, net::IpAddr, sync::Arc, time::Duration};

use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpListener,
    sync::{Semaphore, watch},
    time,
};
use tokio_rustls::TlsAcceptor;

use crate::control::Control;

const MAX_CONNECTIONS: usize = 64;
const LIVE_SAMPLE_MAX_AGE: Duration = Duration::from_secs(30);

pub(crate) async fn run(
    listener: TcpListener,
    control: Control,
    history: History,
    tls: Option<TlsAcceptor>,
) -> io::Result<()> {
    if tls.is_none() && !listener.local_addr()?.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "TLS is required for a non-loopback listener",
        ));
    }
    let history = Arc::new(history);
    let velocity = Arc::new(velocity::Velocity::default());
    let (snapshots, snapshot) = watch::channel(None);
    let sampler = tokio::spawn(collector::run(snapshots, history.clone(), velocity.clone()));
    let terminal = terminal::Terminal::load().await;
    let state = api::State::new(
        control,
        snapshot,
        history,
        velocity,
        terminal,
        tls.is_some(),
    );
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let result = loop {
        let (socket, peer) = match listener.accept().await {
            Ok(connection) => connection,
            Err(error) => break Err(error),
        };
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let tls = tls.clone();
        let state = state.clone();
        tokio::spawn(async move {
            let _slot = slot;
            if let Some(tls) = tls {
                if let Ok(Ok(stream)) =
                    time::timeout(Duration::from_secs(10), tls.accept(socket)).await
                {
                    connection(stream, state, peer.ip()).await;
                }
            } else {
                connection(socket, state, peer.ip()).await;
            }
        });
    };
    sampler.abort();
    result
}

async fn connection(
    socket: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    state: api::State,
    peer: IpAddr,
) {
    let handler = service_fn(move |request| {
        let state = state.clone();
        async move { Ok::<_, Infallible>(state.response(peer, request).await) }
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(10))
        .max_buf_size(32 * 1024)
        .serve_connection(TokioIo::new(socket), handler)
        .with_upgrades();
    let _ = time::timeout(Duration::from_secs(120), connection).await;
}
