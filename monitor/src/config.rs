//! Command-line and TOML configuration for the independent Linux service.

use std::{
    fs::File,
    io::Read,
    net::{Ipv4Addr, SocketAddr},
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use toml_edit::{Document, TableLike};

use crate::service::{DEFAULT_RETENTION_DAYS, MAX_RETENTION_DAYS};

const MAX_CONFIG_BYTES: usize = 64 * 1024;

pub(super) enum Command {
    Help,
    Password {
        directory: PathBuf,
        password_env: String,
    },
    Serve(Serve),
}

pub(super) struct Serve {
    pub directory: PathBuf,
    pub listen: SocketAddr,
    pub retention_days: u32,
    pub tls: Option<TlsPaths>,
}

pub(super) struct TlsPaths {
    pub certificate: PathBuf,
    pub private_key: PathBuf,
}

#[derive(Default)]
struct Settings {
    directory: Option<PathBuf>,
    listen: Option<SocketAddr>,
    retention_days: Option<u32>,
    tls: Option<TlsPaths>,
}

pub(super) fn parse(mut args: impl Iterator<Item = String>) -> Result<Command> {
    let command = args.next().unwrap_or_else(|| "serve".into());
    let serving = match command.as_str() {
        "--help" | "-h" | "help" => return Ok(Command::Help),
        "serve" => true,
        "password" => false,
        _ => bail!("unknown Monitor command"),
    };
    let mut overrides = Settings::default();
    let mut config_file = None;
    let mut password_env = None;
    let mut certificate = None;
    let mut private_key = None;
    while let Some(option) = args.next() {
        let value = args.next().context("option needs a value")?;
        match option.as_str() {
            "--config" => config_file = Some(PathBuf::from(value)),
            "--data-dir" => overrides.directory = Some(PathBuf::from(value)),
            "--password-env" if !serving => password_env = Some(value),
            "--listen" if serving => {
                overrides.listen = Some(value.parse().context("invalid listen address")?);
            }
            "--tls-cert" if serving => certificate = Some(PathBuf::from(value)),
            "--tls-key" if serving => private_key = Some(PathBuf::from(value)),
            "--metrics-days" if serving => {
                overrides.retention_days = Some(retention(
                    value.parse().context("invalid metrics retention")?,
                )?);
            }
            _ => bail!("unknown Monitor option"),
        }
    }
    let settings = config_file
        .as_deref()
        .map(load)
        .transpose()?
        .unwrap_or_default();
    let directory = overrides
        .directory
        .or(settings.directory)
        .context("set --data-dir or data_dir in the configuration")?;
    if !serving {
        let password_env = password_env.context("--password-env is required")?;
        return Ok(Command::Password {
            directory,
            password_env,
        });
    }
    let listen = overrides
        .listen
        .or(settings.listen)
        .unwrap_or_else(|| SocketAddr::from((Ipv4Addr::LOCALHOST, 9527)));
    let tls = match (certificate, private_key) {
        (None, None) => settings.tls,
        (Some(certificate), Some(private_key)) => Some(TlsPaths {
            certificate,
            private_key,
        }),
        _ => bail!("pass both --tls-cert and --tls-key"),
    };
    ensure!(
        tls.is_some() || listen.ip().is_loopback(),
        "TLS is required for a non-loopback listener"
    );
    let retention_days = overrides
        .retention_days
        .or(settings.retention_days)
        .unwrap_or(DEFAULT_RETENTION_DAYS);
    Ok(Command::Serve(Serve {
        directory,
        listen,
        retention_days,
        tls,
    }))
}

fn load(path: &Path) -> Result<Settings> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .context("open Monitor configuration")?;
    ensure!(
        file.metadata()?.is_file(),
        "Monitor configuration must be a regular file"
    );
    let mut text = String::new();
    file.take((MAX_CONFIG_BYTES + 1) as u64)
        .read_to_string(&mut text)
        .context("read Monitor configuration as UTF-8")?;
    ensure!(
        text.len() <= MAX_CONFIG_BYTES,
        "Monitor configuration exceeds the size limit"
    );
    let document = Document::parse(&text)
        .map_err(|_| anyhow::anyhow!("invalid Monitor configuration TOML"))?;
    let table = document.as_table();
    check_fields(table, &["data_dir", "listen", "metrics_days", "tls"])?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let directory = string(table, "data_dir")?.map(|dir| base.join(dir));
    let listen = string(table, "listen")?
        .map(|value| {
            value
                .parse::<SocketAddr>()
                .context("invalid listen address")
        })
        .transpose()?;
    let retention_days = table
        .get("metrics_days")
        .map(|value| {
            let integer = value
                .as_integer()
                .context("metrics_days must be an integer")?;
            retention(u32::try_from(integer).context("invalid metrics retention")?)
        })
        .transpose()?;
    let tls = table
        .get("tls")
        .map(|value| {
            let tls = value.as_table_like().context("tls must be a table")?;
            check_fields(tls, &["certificate", "private_key"])?;
            Ok::<_, anyhow::Error>(TlsPaths {
                certificate: base
                    .join(string(tls, "certificate")?.context("tls.certificate is required")?),
                private_key: base
                    .join(string(tls, "private_key")?.context("tls.private_key is required")?),
            })
        })
        .transpose()?;
    Ok(Settings {
        directory,
        listen,
        retention_days,
        tls,
    })
}

fn string<'a>(table: &'a dyn TableLike, field: &str) -> Result<Option<&'a str>> {
    table
        .get(field)
        .map(|item| {
            item.as_str()
                .filter(|text| !text.is_empty())
                .with_context(|| format!("{field} must be a nonempty string"))
        })
        .transpose()
}

fn check_fields(table: &dyn TableLike, allowed: &[&str]) -> Result<()> {
    ensure!(
        table.iter().all(|(field, _)| allowed.contains(&field)),
        "unknown Monitor configuration field"
    );
    Ok(())
}

fn retention(days: u32) -> Result<u32> {
    ensure!(
        (1..=MAX_RETENTION_DAYS).contains(&days),
        "metrics retention must be between 1 and {MAX_RETENTION_DAYS} days"
    );
    Ok(days)
}

#[cfg(test)]
mod tests;
