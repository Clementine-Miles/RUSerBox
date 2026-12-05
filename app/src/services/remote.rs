//! Short remote operations on a saved machine through pooled connections.
//!
//! Each request runs one bounded command whose output is interpreted by an
//! existing generator/parser. Side-effecting requests are never repeated
//! when their outcome is unconfirmed.

use ruserbox_ssh::{ConnectionPolicy, ConnectionRoute, ExecError, Login};

use super::{
    connections::ConnectionPool,
    zellij::{self, Binary},
};

pub enum Request {
    ZellijFind,
    ZellijList(Binary),
    /// Explicit, user-confirmed termination of one named session.
    ZellijTerminate(Binary, String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    ZellijFound(Option<Binary>),
    ZellijSessions(Vec<String>),
    ZellijTerminated(String),
}

pub async fn run(
    pool: &ConnectionPool,
    login: Login,
    route: ConnectionRoute,
    policy: &ConnectionPolicy,
    request: Request,
) -> Result<Outcome, String> {
    match request {
        Request::ZellijFind => {
            let output = pool
                .execute(login, route, policy, zellij::FIND_COMMAND)
                .await
                .map_err(exec_error)?;
            zellij::found(&output)
                .map(Outcome::ZellijFound)
                .map_err(zellij_error)
        }
        Request::ZellijList(binary) => {
            let output = pool
                .execute(login, route, policy, &zellij::list_command(&binary))
                .await
                .map_err(exec_error)?;
            zellij::sessions(&output)
                .map(Outcome::ZellijSessions)
                .map_err(zellij_error)
        }
        Request::ZellijTerminate(binary, name) => {
            let command = zellij::kill_command(&binary, &name).map_err(zellij_error)?;
            let output = pool
                .execute(login, route, policy, &command)
                .await
                .map_err(exec_error)?;
            zellij::terminated(&output)
                .map(|()| Outcome::ZellijTerminated(name))
                .map_err(zellij_error)
        }
    }
}

pub(crate) fn exec_error(error: ExecError) -> String {
    match error {
        ExecError::Setup(error) => format!("Could not start the remote command: {error}"),
        ExecError::Unconfirmed(error) => format!(
            "The remote command's outcome is unknown ({error}). Check the server before trying again"
        ),
        error => error.to_string(),
    }
}

fn zellij_error(error: zellij::Error) -> String {
    match error {
        zellij::Error::Exec(error) => exec_error(error),
        zellij::Error::RemoteExit(code) => format!("Zellij exited with status {code}"),
        zellij::Error::InvalidName => "Enter a valid Zellij session name".into(),
        zellij::Error::InvalidBinary => "Enter an absolute path ending in /zellij".into(),
        error => format!("Zellij: {error:?}"),
    }
}
