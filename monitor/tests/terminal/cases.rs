use super::*;

use tokio_tungstenite::tungstenite::{
    self, Message, WebSocket,
    client::{IntoClientRequest, client},
    http::header,
};

const TERMINAL_PATH: &str = "/api/v1/terminal/ws";
const TICKET_PATH: &str = "/api/v1/ws-ticket";

type Socket = WebSocket<TcpStream>;

fn issue(service: &Monitor, owner: &str) -> String {
    let (status, data, _) = service.call(
        "POST",
        TICKET_PATH,
        PROTOCOL,
        Some(owner),
        json!({"purpose":"terminal"}),
    );
    assert_eq!(status, 200);
    assert_eq!(data["expires_in"], 30);
    data["ticket"].as_str().unwrap().to_owned()
}

fn connect(
    service: &Monitor,
    path: &str,
    ticket: Option<&str>,
    origin: Option<&str>,
) -> Result<Socket, u16> {
    let mut request = format!("ws://{}{path}", service.address)
        .into_client_request()
        .unwrap();
    let subprotocol = ticket.map(|ticket| format!("sbm-ticket.{ticket}"));
    if let Some(protocol) = subprotocol.as_ref() {
        request
            .headers_mut()
            .insert(header::SEC_WEBSOCKET_PROTOCOL, protocol.parse().unwrap());
    }
    if let Some(origin) = origin {
        request
            .headers_mut()
            .insert(header::ORIGIN, origin.parse().unwrap());
    }
    // Native/browser upgrades do not require the HTTP protocol-version header.
    request
        .headers_mut()
        .insert("x-sbm-protocol", header::HeaderValue::from_static("0"));
    let stream = TcpStream::connect(&service.address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    match client(request, stream) {
        Ok((socket, response)) => {
            assert_eq!(response.status().as_u16(), 101);
            assert_eq!(
                response
                    .headers()
                    .get(header::SEC_WEBSOCKET_PROTOCOL)
                    .and_then(|value| value.to_str().ok()),
                subprotocol.as_deref(),
            );
            Ok(socket)
        }
        Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response))) => {
            Err(response.status().as_u16())
        }
        Err(_) => panic!("unexpected WebSocket handshake failure"),
    }
}

fn control(socket: &mut Socket, value: Value) {
    socket
        .send(Message::Text(value.to_string().into()))
        .unwrap();
}

fn text(socket: &mut Socket) -> Value {
    for _ in 0..256 {
        let frame = socket.read().unwrap();
        if let Message::Text(value) = frame {
            let data: Value = serde_json::from_str(&value).unwrap();
            if data["type"] != "hb" {
                return data;
            }
        }
    }
    panic!("no control frame received");
}

fn open(socket: &mut Socket) {
    control(socket, json!({"type":"open", "auth":{"kind":"local"}}));
    let reply = text(socket);
    assert_eq!(reply["type"], "ready", "{reply}");
    assert_eq!(reply["since"], 0);
    assert_eq!(reply["session"].as_str().unwrap().len(), 64);
}

#[test]
fn owner_ticket_opens_real_resizable_pty_and_password_change_revokes_sockets() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("monitor");
    assert!(provision(&data_dir).status.success());
    let service = Monitor::start(&data_dir);
    let (code, login, _) = service.login(PASSWORD, None);
    assert_eq!(code, 200);
    let owner = login["token"].as_str().unwrap();
    let (code, capabilities, _) = service.read("/api/v1/capabilities", owner);
    assert_eq!(code, 200);
    assert!(
        capabilities["features"]
            .as_array()
            .unwrap()
            .contains(&json!("terminal"))
    );

    let (code, watch, _) = service.call(
        "POST",
        "/api/v1/watch-token",
        PROTOCOL,
        Some(owner),
        json!({"client_id":"terminal-check"}),
    );
    assert_eq!(code, 200);
    let watch = watch["token"].as_str().unwrap();
    let terminal_body = json!({"purpose":"terminal"});
    assert_eq!(
        service
            .call("POST", TICKET_PATH, PROTOCOL, None, terminal_body.clone())
            .0,
        401
    );
    assert_eq!(
        service
            .call(
                "POST",
                TICKET_PATH,
                PROTOCOL,
                Some(watch),
                terminal_body.clone()
            )
            .0,
        401
    );
    assert_eq!(
        service
            .call("POST", TICKET_PATH, Some("0"), Some(owner), terminal_body)
            .0,
        426
    );
    assert_eq!(
        service
            .call(
                "POST",
                TICKET_PATH,
                PROTOCOL,
                Some(owner),
                json!({"purpose":"stream"})
            )
            .0,
        400
    );

    let once = issue(&service, owner);
    assert_eq!(
        connect(
            &service,
            &format!("{TERMINAL_PATH}?ticket={once}"),
            None,
            None
        )
        .err(),
        Some(401)
    );
    assert_eq!(
        connect(
            &service,
            TERMINAL_PATH,
            Some(&once),
            Some("https://other.example.test")
        )
        .err(),
        Some(401)
    );
    let origin = format!("http://{}", service.address);
    let mut socket = connect(&service, TERMINAL_PATH, Some(&once), Some(&origin)).unwrap();
    assert_eq!(
        connect(&service, TERMINAL_PATH, Some(&once), None).err(),
        Some(401)
    );

    control(
        &mut socket,
        json!({"type":"open","auth":{"kind":"local","password":"unexpected"}}),
    );
    assert_eq!(text(&mut socket)["code"], "bad_request");
    control(
        &mut socket,
        json!({"type":"open","auth":{"kind":"local"}, "target":{"kind":"container","id":"test"}}),
    );
    assert_eq!(text(&mut socket)["code"], "target_unavailable");
    open(&mut socket);
    control(&mut socket, json!({"type":"resize","cols":93,"rows":37}));
    socket
        .send(Message::Binary(
            b"printf '[%s]\\n' \"$TERM\"; stty size; exit 7\n"
                .as_slice()
                .into(),
        ))
        .unwrap();
    let mut output = Vec::new();
    let mut exit = None;
    for _ in 0..256 {
        match socket.read().unwrap() {
            Message::Binary(bytes) => output.extend_from_slice(&bytes),
            Message::Text(value) => {
                let event: Value = serde_json::from_str(&value).unwrap();
                if event["type"] == "exit" {
                    exit = event["status"].as_u64();
                    break;
                }
            }
            _ => {}
        }
    }
    assert_eq!(exit, Some(7));
    let output = String::from_utf8_lossy(&output);
    assert!(output.contains("[xterm-256color]"), "{output}");
    assert!(output.contains("37 93"), "{output}");

    let live = issue(&service, owner);
    let unredeemed = issue(&service, owner);
    let mut socket = connect(&service, TERMINAL_PATH, Some(&live), None).unwrap();
    open(&mut socket);
    let (code, _, _) = service.call(
        "PUT",
        "/api/v1/me/password",
        PROTOCOL,
        Some(owner),
        json!({
            "current_password":PASSWORD, "new_password":"terminal-test-new-password",
        }),
    );
    assert_eq!(code, 204);
    assert_eq!(text(&mut socket)["code"], "password_changed");
    assert_eq!(
        connect(&service, TERMINAL_PATH, Some(&unredeemed), None).err(),
        Some(401)
    );
}
