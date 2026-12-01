#[cfg(target_os = "linux")]
mod control;
#[cfg(target_os = "linux")]
mod service;

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("The Monitor service requires Linux");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    use anyhow::{Context, bail, ensure};
    use rustls::{
        ServerConfig,
        crypto::ring,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    };
    use std::{net::SocketAddr, path::PathBuf, sync::Arc};
    use tokio::{
        net::TcpListener,
        signal::unix::{SignalKind, signal},
    };
    use tokio_rustls::TlsAcceptor;
    use zeroize::Zeroizing;

    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "serve".into());
    if matches!(command.as_str(), "--help" | "-h" | "help") {
        println!(
            "server_box_monitor password --data-dir DIR --password-env VARIABLE\nserver_box_monitor serve --data-dir DIR [--listen ADDRESS] [--tls-cert PEM --tls-key PEM] [--metrics-days DAYS]"
        );
        return Ok(());
    }
    let mut directory = None;
    let mut listen: SocketAddr = "127.0.0.1:9527".parse()?;
    let mut password_env = None;
    let mut certificate = None;
    let mut private_key = None;
    let mut retention_days = service::DEFAULT_RETENTION_DAYS;
    while let Some(option) = args.next() {
        let value = args.next().context("option needs a value")?;
        match option.as_str() {
            "--data-dir" => directory = Some(PathBuf::from(value)),
            "--listen" if command == "serve" => {
                listen = value.parse().context("invalid listen address")?
            }
            "--password-env" if command == "password" => password_env = Some(value),
            "--tls-cert" if command == "serve" => certificate = Some(PathBuf::from(value)),
            "--tls-key" if command == "serve" => private_key = Some(PathBuf::from(value)),
            "--metrics-days" if command == "serve" => {
                retention_days = value.parse().context("invalid metrics retention")?;
                ensure!(
                    (1..=service::MAX_RETENTION_DAYS).contains(&retention_days),
                    "metrics retention must be between 1 and {} days",
                    service::MAX_RETENTION_DAYS
                );
            }
            _ => bail!("unknown Monitor option"),
        }
    }
    let dir = directory.context("--data-dir is required")?;
    if command == "password" {
        let password = Zeroizing::new(
            std::env::var(password_env.context("--password-env is required")?)
                .map_err(|_| anyhow::anyhow!("password environment variable unavailable"))?,
        );
        control::Control::set_password(&dir, &password)?;
        return Ok(());
    }
    if command != "serve" {
        bail!("unknown Monitor command");
    }
    let tls = match (certificate, private_key) {
        (Some(cert), Some(key)) => {
            let chain = CertificateDer::pem_file_iter(cert)?.collect::<Result<Vec<_>, _>>()?;
            let key = PrivateKeyDer::from_pem_file(key)?;
            let config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
                .with_safe_default_protocol_versions()?
                .with_no_client_auth()
                .with_single_cert(chain, key)?;
            Some(TlsAcceptor::from(Arc::new(config)))
        }
        (None, None) if listen.ip().is_loopback() => None,
        (None, None) => bail!("TLS is required for a non-loopback listener"),
        _ => bail!("pass both --tls-cert and --tls-key"),
    };
    let control = control::Control::open(&dir)?;
    let history = service::History::open(&dir, retention_days)?;
    let listener = TcpListener::bind(listen).await?;
    eprintln!("Monitor listening on {}", listener.local_addr()?);
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        result = service::run(listener, control, history, tls) => result?,
        result = tokio::signal::ctrl_c() => result?,
        _ = terminate.recv() => {}
    }
    Ok(())
}
