use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct LoginRequest {
    pub password: String,
    pub device: Option<String>,
    pub name: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct ChangePasswordRequest {
    #[serde(default)]
    pub current_password: String,
    pub new_password: String,
}

#[derive(Serialize, Deserialize)]
pub struct WatchTokenRequest {
    pub client_id: String,
}

#[derive(Serialize, Deserialize)]
pub struct WebSocketTicketRequest {
    pub purpose: WebSocketTicketPurpose,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebSocketTicketPurpose {
    Terminal,
}
