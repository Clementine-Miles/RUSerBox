use super::*;

#[test]
fn velocity_routes_use_live_samples_and_read_scope() {
    let staging = tempfile::tempdir().unwrap();
    let dir = staging.path().join("monitor");
    let initialized = provision(&dir);
    assert!(initialized.status.success());
    let service = Monitor::start(&dir);
    let (code, login, _) = service.login(PASSWORD, None);
    assert_eq!(code, 200);
    let owner = login["token"].as_str().unwrap();
    let watch_body = json!({"client_id":"velocity-test"});
    let (code, watch, _) = service.call(
        "POST",
        "/api/v1/watch-token",
        PROTOCOL,
        Some(owner),
        watch_body.clone(),
    );
    assert_eq!(code, 200);
    let watch = watch["token"].as_str().unwrap();

    for path in ["/api/v1/velocity", "/api/v1/velocity/history"] {
        assert_eq!(
            service.call("GET", path, PROTOCOL, None, Value::Null).0,
            401
        );
        assert_eq!(
            service
                .call("GET", path, Some("0"), Some(watch), Value::Null)
                .0,
            426
        );
        assert_eq!(
            service.call("GET", path, None, Some(owner), Value::Null).0,
            200
        );
    }

    let sample = (0..40)
        .find_map(|_| {
            let (code, sample, _) = service.read("/api/v1/metrics", watch);
            if code == 503 {
                thread::sleep(Duration::from_millis(250));
                return None;
            }
            assert_eq!(code, 200);
            Some(sample)
        })
        .expect("sample collected by the real Linux service");
    let sampled_at =
        chrono::DateTime::parse_from_rfc3339(sample["timestamp"].as_str().unwrap()).unwrap();
    let cpu_usages = sample["cpu_cores"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|core| core["usage_percent"].as_f64())
        .collect::<Vec<_>>();
    assert!(!cpu_usages.is_empty());
    let mean = cpu_usages.iter().sum::<f64>() / cpu_usages.len() as f64;

    let (code, activity, _) = service.read("/api/v1/velocity", watch);
    assert_eq!(code, 200);
    assert!(activity["timestamp"].is_string());
    assert!(activity["network"].get("rx_speed_formatted").is_some());
    assert!(activity["network"].get("tx_total").is_some());
    assert!(activity["is_ready"].is_boolean());
    assert!(activity["cpu_usage_percent"].is_number());

    let (code, history, _) = service.read("/api/v1/velocity/history?limit=4", watch);
    assert_eq!(code, 200);
    let points = history.as_array().unwrap();
    let matching = points
        .iter()
        .find(|point| {
            chrono::DateTime::parse_from_rfc3339(point["timestamp"].as_str().unwrap()).unwrap()
                == sampled_at
        })
        .expect("velocity uses the exact metrics sample timestamp");
    assert!((matching["cpu_usage_percent"].as_f64().unwrap() - mean).abs() < 0.0001);
    assert!(matching.get("network_rx_speed").is_some());
    assert!(matching.get("network_tx_speed").is_some());
    let (code, last, _) = service.read("/api/v1/velocity/history?limit=1", watch);
    assert_eq!(code, 200);
    assert_eq!(last.as_array().unwrap().len(), 1);
    assert_eq!(
        service.read("/api/v1/velocity/history?limit=0", watch).1,
        json!([])
    );

    assert_eq!(
        service
            .call(
                "DELETE",
                "/api/v1/watch-token",
                PROTOCOL,
                Some(owner),
                watch_body,
            )
            .0,
        200
    );
    assert_eq!(service.read("/api/v1/velocity", watch).0, 401);
    assert_eq!(service.read("/api/v1/velocity/history", watch).0, 401);
}
