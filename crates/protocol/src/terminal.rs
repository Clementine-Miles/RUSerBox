//! Monitor terminal ticket and WebSocket messages for protocol 3.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const TICKET_PATH: &str = "/api/v1/ws-ticket";
pub const SOCKET_PATH: &str = "/api/v1/terminal/ws";
pub const TICKET_SUBPROTOCOL_PREFIX: &str = "sbm-ticket.";

#[derive(Deserialize, Serialize)]
pub struct TicketResponse {
    pub ticket: String,
    pub expires_in: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Request {
    Open {
        auth: Auth,
        /// A non-null target is rejected by the host-login-shell service.
        #[serde(skip_serializing_if = "Option::is_none")]
        target: Option<Value>,
        #[serde(default = "default_cols")]
        cols: u16,
        #[serde(default = "default_rows")]
        rows: u16,
        #[serde(default = "default_term")]
        term: String,
    },
    Attach,
    Resize {
        cols: u16,
        rows: u16,
    },
    Close,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Auth {
    Local {},
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Event {
    Ready {
        session: String,
        since: u64,
    },
    Exit {
        status: Option<u32>,
    },
    Error {
        code: String,
        message: String,
    },
    #[serde(rename = "hb")]
    Heartbeat,
}

fn default_cols() -> u16 {
    80
}

fn default_rows() -> u16 {
    24
}

fn default_term() -> String {
    "xterm-256color".to_owned()
}
