#[cfg(target_os = "linux")]
mod config;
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
    use rustls::{
        ServerConfig,
        crypto::ring,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    };
    use std::sync::Arc;
    use tokio::{
        net::TcpListener,
        signal::unix::{SignalKind, signal},
    };
    use tokio_rustls::TlsAcceptor;
    use zeroize::Zeroizing;

    let config::Serve {
        directory,
        listen,
        retention_days,
        tls,
    } = match config::parse(std::env::args().skip(1))? {
        config::Command::Help => {
            println!(
                "server_box_monitor password (--data-dir DIR | --config FILE) --password-env VARIABLE\nserver_box_monitor serve [--config FILE] [--data-dir DIR] [--listen ADDRESS] [--tls-cert PEM --tls-key PEM] [--metrics-days DAYS]"
            );
            return Ok(());
        }
        config::Command::Password {
            directory,
            password_env,
        } => {
            let password = Zeroizing::new(
                std::env::var(password_env)
                    .map_err(|_| anyhow::anyhow!("password environment variable unavailable"))?,
            );
            control::Control::set_password(&directory, &password)?;
            return Ok(());
        }
        config::Command::Serve(settings) => settings,
    };
    let tls = match tls {
        Some(paths) => {
            let chain =
                CertificateDer::pem_file_iter(paths.certificate)?.collect::<Result<Vec<_>, _>>()?;
            let key = PrivateKeyDer::from_pem_file(paths.private_key)?;
            let config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
                .with_safe_default_protocol_versions()?
                .with_no_client_auth()
                .with_single_cert(chain, key)?;
            Some(TlsAcceptor::from(Arc::new(config)))
        }
        None => None,
    };
    let control = control::Control::open(&directory)?;
    let history = service::History::open(&directory, retention_days)?;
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
