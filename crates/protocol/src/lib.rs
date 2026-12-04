//! Shared wire definitions for the native Monitor.

use serde::{Deserialize, Serialize};

mod history;
pub mod metrics;
mod request;
pub mod terminal;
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
pub const HEALTH_PATH: &str = "/api/v1/health";
pub const LOGIN_PATH: &str = "/api/v1/login";
pub const CAPABILITIES_PATH: &str = "/api/v1/capabilities";
pub const METRICS_PATH: &str = "/api/v1/metrics";
pub const METRICS_HISTORY_PATH: &str = "/api/v1/metrics/history";
pub const VELOCITY_PATH: &str = "/api/v1/velocity";
pub const VELOCITY_HISTORY_PATH: &str = "/api/v1/velocity/history";

#[derive(Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub protocol: u32,
    pub min_client_protocol: u32,
}

#[derive(Serialize, Deserialize)]
pub struct LoginResponse {
    pub token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct WatchTokenResponse {
    pub token: String,
    pub expires_at: i64,
}

#[derive(Serialize, Deserialize)]
pub struct ProtocolError {
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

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
