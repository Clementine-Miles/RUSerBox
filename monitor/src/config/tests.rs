use std::fs;

use super::*;

fn with_file(path: &Path, mode: &str, overrides: &[&str]) -> Result<Command> {
    parse(
        [
            mode.to_owned(),
            "--config".into(),
            path.to_str().unwrap().into(),
        ]
        .into_iter()
        .chain(overrides.iter().map(|arg| (*arg).to_owned())),
    )
}

#[test]
fn configuration_paths_and_cli_overrides_have_distinct_bases() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("monitor.toml");
    fs::write(&path, "data_dir = 'state'\nlisten = '0.0.0.0:9528'\nmetrics_days = 7\n[tls]\ncertificate = 'cert.pem'\nprivate_key = 'key.pem'\n").unwrap();
    let Command::Serve(settings) = with_file(&path, "serve", &[]).unwrap() else {
        panic!("expected serve")
    };
    assert_eq!(settings.directory, dir.path().join("state"));
    assert_eq!(
        settings.listen,
        "0.0.0.0:9528".parse::<SocketAddr>().unwrap()
    );
    assert_eq!(settings.retention_days, 7);
    let tls = settings.tls.unwrap();
    assert_eq!(tls.certificate, dir.path().join("cert.pem"));
    assert_eq!(tls.private_key, dir.path().join("key.pem"));
    let Command::Serve(settings) = with_file(
        &path,
        "serve",
        &[
            "--data-dir",
            "other",
            "--listen",
            "127.0.0.1:0",
            "--metrics-days",
            "9",
            "--tls-cert",
            "cli-cert.pem",
            "--tls-key",
            "cli-key.pem",
        ],
    )
    .unwrap() else {
        panic!("expected serve")
    };
    assert_eq!(settings.directory, Path::new("other"));
    assert_eq!(
        settings.listen,
        "127.0.0.1:0".parse::<SocketAddr>().unwrap()
    );
    assert_eq!(settings.retention_days, 9);
    assert_eq!(settings.tls.unwrap().certificate, Path::new("cli-cert.pem"));
    assert!(with_file(&path, "serve", &["--tls-key", "partial.pem"]).is_err());
}

#[test]
fn malformed_files_and_unprotected_non_loopback_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("monitor.toml");
    for (fields, message) in [
        (
            "listen = '0.0.0.0:0'\n",
            "TLS is required for a non-loopback listener",
        ),
        (
            "metrics_days = 91\n",
            "metrics retention must be between 1 and 90 days",
        ),
        ("metrics_days = '30'\n", "metrics_days must be an integer"),
        (
            "password = 'fixture secret'\n",
            "unknown Monitor configuration field",
        ),
        (
            "[tls]\ncertificate = 'cert'\n",
            "tls.private_key is required",
        ),
        (
            "[secret syntax error\n",
            "invalid Monitor configuration TOML",
        ),
    ] {
        fs::write(&path, format!("data_dir = 'state'\n{fields}")).unwrap();
        assert_eq!(
            with_file(&path, "serve", &[]).err().unwrap().to_string(),
            message
        );
    }
    fs::write(&path, " ".repeat(MAX_CONFIG_BYTES + 1)).unwrap();
    assert_eq!(
        with_file(&path, "serve", &[]).err().unwrap().to_string(),
        "Monitor configuration exceeds the size limit"
    );
}
