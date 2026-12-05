//! Short remote operations on a saved machine through pooled connections.
//!
//! Each request runs one bounded command whose output is interpreted by an
//! existing generator/parser. Side-effecting requests are never repeated
//! when their outcome is unconfirmed.

use ruserbox_ssh::{ConnectionPolicy, ConnectionRoute, ExecError, Login};

use sbm_parser::{
    libvirt::{Guest, PowerAction},
    service::{DetectedManager, ServiceAction, ServiceManagerType, ServiceUnit},
};

use super::{
    admin::{self, Services, StatusSummary},
    connections::ConnectionPool,
    zellij::{self, Binary},
};

pub enum Request {
    ZellijFind,
    ZellijList(Binary),
    /// Explicit, user-confirmed termination of one named session.
    ZellijTerminate(Binary, String),
    Status,
    /// The service listing, of the given manager when the machine offers it.
    Services(Option<DetectedManager>),
    /// Explicit, user-confirmed action on one service unit.
    ServiceAction(ServiceManagerType, Box<ServiceUnit>, ServiceAction),
    Guests,
    /// Explicit, user-confirmed power action on one libvirt guest.
    GuestPower(Box<Guest>, PowerAction),
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    ZellijFound(Option<Binary>),
    ZellijSessions(Vec<String>),
    ZellijTerminated(String),
    Status(Box<StatusSummary>),
    Services(Box<Services>),
    /// The unit's full name and the action the manager confirmed.
    ServiceDone(String, ServiceAction),
    Guests(Vec<Guest>),
    /// The guest's name and the action libvirt accepted.
    GuestPowered(String, PowerAction),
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
        Request::Status => {
            let output = pool
                .execute(login, route, policy, &admin::status_command())
                .await
                .map_err(exec_error)?;
            admin::parse_status_output(&output).map(|summary| Outcome::Status(Box::new(summary)))
        }
        Request::Services(preferred) => pool
            .execute_batch(login, route, policy, async |batch| {
                admin::list_services(batch, preferred.as_ref()).await
            })
            .await
            .map_err(exec_error)?
            .map(|services| Outcome::Services(Box::new(services))),
        Request::ServiceAction(manager, unit, action) => {
            let command = admin::action_command(manager, &unit, action)?;
            let output = pool
                .execute(login, route, policy, &command)
                .await
                .map_err(exec_error)?;
            admin::action_result(&output)
                .map(|()| Outcome::ServiceDone(unit.full_name.clone(), action))
        }
        Request::Guests => {
            let output = pool
                .execute(login, route, policy, &admin::guests_command())
                .await
                .map_err(exec_error)?;
            admin::parse_guests(&output).map(Outcome::Guests)
        }
        Request::GuestPower(guest, action) => {
            let steps = admin::power_scripts(&guest, action)?;
            // Steps share one connection; a step that fails stops the plan.
            pool.execute_batch(login, route, policy, async |batch| {
                for (tolerate_stopped, script) in &steps {
                    let output = batch.execute(script).await?;
                    if let Err(error) = admin::power_result(&output, *tolerate_stopped) {
                        return Ok(Err(error));
                    }
                }
                Ok(Ok(()))
            })
            .await
            .map_err(exec_error)?
            .map(|()| Outcome::GuestPowered(guest.name.clone(), action))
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
