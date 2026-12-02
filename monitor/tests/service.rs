#![cfg(target_os = "linux")]

#[path = "velocity/cases.rs"]
mod velocity;
#[path = "terminal/cases.rs"]
mod terminal;

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

use serde_json::{Value, json};

const COMMAND: &str = env!("CARGO_BIN_EXE_server_box_monitor");
const PASSWORD: &str = "monitor-test-password";
const PROTOCOL: Option<&str> = Some("2");

struct Monitor {
    process: Child,
    address: String,
}

impl Monitor {
    fn start(dir: &Path) -> Self {
        let mut command = Command::new(COMMAND);
        command
            .arg("serve")
            .arg("--data-dir")
            .arg(dir)
            .args(["--listen", "127.0.0.1:0"]);
        Self::launch(command)
    }

    fn launch(mut command: Command) -> Self {
        let process = command.stderr(Stdio::piped()).spawn().unwrap();
        let mut monitor = Self {
            process,
            address: String::new(),
        };
        let stderr = monitor.process.stderr.take().unwrap();
        let mut diagnostic = BufReader::new(stderr);
        let mut first = String::new();
        diagnostic.read_line(&mut first).unwrap();
        monitor.address = first
            .trim()
            .strip_prefix("Monitor listening on ")
            .unwrap_or_else(|| panic!("startup failed: {first}"))
            .to_owned();
        monitor
    }

    fn call(
        &self,
        method: &str,
        path: &str,
        version: Option<&str>,
        token: Option<&str>,
        body: Value,
    ) -> (u16, Value, String) {
        let mut conn = TcpStream::connect(&self.address).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        write!(
            conn,
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ).unwrap();
        if let Some(version) = version {
            write!(conn, "X-SBM-Protocol: {version}\r\n").unwrap();
        }
        if let Some(token) = token {
            write!(conn, "Authorization: Bearer {token}\r\n").unwrap();
        }
        write!(conn, "\r\n{body}").unwrap();
        let mut response = String::new();
        conn.read_to_string(&mut response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        let body = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body).unwrap()
        };
        (status, body, headers.to_ascii_lowercase())
    }

    fn login(&self, password: &str, device: Option<&str>) -> (u16, Value, String) {
        self.call("POST", "/api/v1/login", PROTOCOL, None, json!({
            "password": password, "name": "test device", "username": "ignored", "device": device,
        }))
    }

    fn read(&self, path: &str, token: &str) -> (u16, Value, String) {
        self.call("GET", path, PROTOCOL, Some(token), Value::Null)
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn provision(dir: &Path) -> std::process::Output {
    Command::new(COMMAND)
        .arg("password")
        .arg("--data-dir")
        .arg(dir)
        .args(["--password-env", "RUSERBOX_TEST_MONITOR_PASSWORD"])
        .env("RUSERBOX_TEST_MONITOR_PASSWORD", PASSWORD)
        .output()
        .unwrap()
}

#[test]
fn toml_configuration_provisions_and_starts_the_same_service() {
    let staging = tempfile::tempdir().unwrap();
    let config_dir = staging.path().join("etc");
    fs::create_dir(&config_dir).unwrap();
    let file = config_dir.join("monitor.toml");
    fs::write(
        &file,
        "data_dir = 'state'\nlisten = '127.0.0.1:0'\nmetrics_days = 7\n",
    )
    .unwrap();
    let result = Command::new(COMMAND)
        .current_dir(staging.path())
        .args(["password", "--config"])
        .arg(&file)
        .args(["--password-env", "RUSERBOX_TEST_MONITOR_PASSWORD"])
        .env("RUSERBOX_TEST_MONITOR_PASSWORD", PASSWORD)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(config_dir.join("state/control.redb").is_file());

    let mut command = Command::new(COMMAND);
    command
        .current_dir(staging.path())
        .args(["serve", "--config"])
        .arg(&file);
    let service = Monitor::launch(command);
    let (status, session, _) = service.login(PASSWORD, None);
    assert_eq!(status, 200);
    let (status, capabilities, _) =
        service.read("/api/v1/capabilities", session["token"].as_str().unwrap());
    assert_eq!(status, 200);
    assert_eq!(capabilities["retention_days"], 7);
}

#[test]
fn linux_service_checks_protocol_scopes_live_metrics_and_durable_revocation() {
    let staging = tempfile::tempdir().unwrap();
    let dir = staging.path().join("monitor");
    let initialized = provision(&dir);
    assert!(
        initialized.status.success(),
        "{}",
        String::from_utf8_lossy(&initialized.stderr)
    );
    let service = Monitor::start(&dir);
    let (code, health, _) = service.call("GET", "/api/v1/health", Some("0"), None, Value::Null);
    assert_eq!((code, health["protocol"].as_u64()), (200, Some(2)));
    let (code, data, _) = service.call("POST", "/api/v1/login", Some("0"), None, Value::Null);
    assert_eq!(
        (code, data["error"].as_str()),
        (426, Some("client_too_old"))
    );
    assert_eq!(
        service
            .call("GET", "/api/v1/metrics", PROTOCOL, None, Value::Null)
            .0,
        401
    );

    let (code, login, _) = service.login(PASSWORD, None);
    assert_eq!(code, 200);
    let owner = login["token"].as_str().unwrap();
    let device = login["device"].as_str().unwrap();
    let (code, old_client, _) = service.call(
        "GET",
        "/api/v1/capabilities",
        None,
        Some(owner),
        Value::Null,
    );
    assert_eq!(code, 200);
    let terminal = old_client["features"].as_array().unwrap().contains(&json!("terminal"));
    assert_eq!(old_client["grants"]["shell"]["ok"], terminal);
    let (code, known, _) = service.login(PASSWORD, Some(device));
    assert_eq!(code, 200);
    assert!(known.get("device").is_none());

    let watch_body = json!({"client_id":"watch-test"});
    let (code, watch, _) = service.call(
        "POST",
        "/api/v1/watch-token",
        PROTOCOL,
        Some(owner),
        watch_body.clone(),
    );
    assert_eq!(code, 200);
    let watch = watch["token"].as_str().unwrap();
    let (code, report, _) = service.read("/api/v1/capabilities", watch);
    assert_eq!(code, 200);
    assert_eq!(report["access"]["ok"], false);
    assert_eq!(
        service
            .call(
                "PUT",
                "/api/v1/me/password",
                PROTOCOL,
                Some(watch),
                Value::Null
            )
            .0,
        401
    );

    let metrics = (0..40)
        .find_map(|_| {
            let (code, report, _) = service.read("/api/v1/metrics", watch);
            if code == 200 {
                return Some(report);
            }
            assert_eq!(code, 503);
            thread::sleep(Duration::from_millis(250));
            None
        })
        .expect("live Linux sample");
    assert!(metrics["memory"]["total"].as_u64().unwrap() > 0);
    assert_eq!(
        metrics["network"]["rx_bytes_exact"].as_str().unwrap(),
        metrics["network"]["rx_bytes"].as_u64().unwrap().to_string(),
    );
    let sampled_at =
        chrono::DateTime::parse_from_rfc3339(metrics["timestamp"].as_str().unwrap()).unwrap();
    let from = sampled_at.timestamp();
    let to = from + 2;
    let history = format!("/api/v1/metrics/history?from={from}&to={to}&max_points=2");
    assert_eq!(
        service.call("GET", &history, PROTOCOL, None, Value::Null).0,
        401,
    );
    let (code, series, _) = service.read(&history, watch);
    assert_eq!(code, 200);
    let points = series.as_array().unwrap();
    assert_eq!(points.len(), 1);
    let timestamp =
        chrono::DateTime::parse_from_rfc3339(points[0]["timestamp"].as_str().unwrap()).unwrap();
    assert_eq!(timestamp.timestamp_millis(), sampled_at.timestamp_millis());
    assert!(points[0]["cpu"].is_number());
    if let Some(mount) = metrics["disk_details"]
        .as_array()
        .unwrap()
        .iter()
        .find(|mount| mount["total"].as_u64().unwrap() > 0 && mount["mount"] != "")
    {
        assert!(
            points[0]["mounts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|stored| {
                    stored["mount"] == mount["mount"] && stored["total"] == mount["total"]
                })
        );
        assert_eq!(mount["total"].as_u64().unwrap() % 1024, 0);
    }
    assert_eq!(
        service.read("/api/v1/metrics/history?from=0&to=1", watch).1,
        json!([]),
    );
    assert_eq!(
        service
            .read("/api/v1/metrics/history?from=yesterday", watch)
            .0,
        400,
    );
    let (code, report, _) = service.read("/api/v1/capabilities", watch);
    assert_eq!(code, 200);
    assert_eq!(report["retention_days"], 30);
    assert_eq!(report["oldest_sample"], points[0]["timestamp"]);
    assert_eq!(
        service
            .call(
                "GET",
                &format!("/api/v1/metrics/history?minutes=5&to={to}"),
                None,
                Some(owner),
                Value::Null,
            )
            .1,
        series,
    );

    drop(service);
    let service = Monitor::start(&dir);
    assert_eq!(service.read("/api/v1/capabilities", watch).0, 200);
    assert_eq!(service.read(&history, watch).1, series);
    assert_eq!(
        service
            .call(
                "DELETE",
                "/api/v1/watch-token",
                PROTOCOL,
                Some(owner),
                watch_body.clone()
            )
            .0,
        200
    );
    assert_eq!(service.read("/api/v1/capabilities", watch).0, 401);
    let (code, newer_watch, _) = service.call(
        "POST",
        "/api/v1/watch-token",
        PROTOCOL,
        Some(owner),
        watch_body,
    );
    assert_eq!(code, 200);
    let newer_watch = newer_watch["token"].as_str().unwrap();

    let (code, problem, _) = service.call(
        "PUT",
        "/api/v1/me/password",
        PROTOCOL,
        Some(owner),
        json!({"new_password":"new test password"}),
    );
    assert_eq!((code, problem["error"].as_str()), (403, Some("reauth")));
    assert_eq!(
        service
            .call(
                "PUT",
                "/api/v1/me/password",
                PROTOCOL,
                Some(owner),
                json!({"current_password": PASSWORD, "new_password": "new test password"})
            )
            .0,
        204
    );
    assert_eq!(service.read("/api/v1/capabilities", owner).0, 401);
    assert_eq!(service.read("/api/v1/capabilities", newer_watch).0, 401);
    let (code, fresh, _) = service.login("new test password", Some(device));
    assert_eq!(code, 200);
    assert!(fresh["device"].is_string());

    for _ in 0..3 {
        assert_eq!(service.login("invalid password", None).0, 401);
    }
    let (code, reply, headers) = service.login("invalid password", None);
    assert_eq!((code, reply["error"].as_str()), (429, Some("throttled")));
    assert!(headers.contains("retry-after: 1"));
}

#[test]
fn missing_key_leaves_the_existing_database_unmodified() {
    let staging = tempfile::tempdir().unwrap();
    let dir = staging.path().join("monitor");
    assert!(provision(&dir).status.success());
    let key = dir.join("credentials.key");
    assert_eq!(
        fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let original = fs::read(dir.join("control.redb")).unwrap();
    fs::rename(&key, dir.join("original.key")).unwrap();
    assert!(!provision(&dir).status.success());
    assert!(!key.exists());
    assert_eq!(fs::read(dir.join("control.redb")).unwrap(), original);
}
