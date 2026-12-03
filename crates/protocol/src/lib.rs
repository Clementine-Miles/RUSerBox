//! Shared wire definitions for the native Monitor.

use serde::{Deserialize, Serialize};

mod history;
mod request;
pub use history::{
    MetricsHistoryGpu, MetricsHistoryIface, MetricsHistoryMount, MetricsHistoryPoint,
    MetricsHistoryTemp,
};
pub use request::{
    ChangePasswordRequest, LoginRequest, WatchTokenRequest, WebSocketTicketPurpose,
    WebSocketTicketRequest,
};

pub const PROTOCOL: u32 = 3;
pub const MIN_CLIENT_PROTOCOL: u32 = PROTOCOL;
pub const HEADER: &str = "x-sbm-protocol";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capabilities {
    pub version: String,
    pub access: CapabilityAccess,
    pub features: Vec<String>,
    pub platform: String,
    pub retention_days: u32,
    pub oldest_sample: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityAccess {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<TerminalDenial>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalDenial {
    InsecureTransport,
    TerminalUnavailable,
}
