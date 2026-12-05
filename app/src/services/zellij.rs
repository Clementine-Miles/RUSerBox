//! One-shot management and independently owned PTYs for Zellij on a verified host.

use ruserbox_ssh::{
    ConnectionFactory, ConnectionPolicy, ConnectionRoute, ExecError, ExecOutput, Login, PtyRequest,
    SessionSlot,
};
use sbm_parser::{script::shell_quote_unix, zellij as cli};

use super::terminal::{TerminalControl, TerminalTask};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Exec(ExecError),
    Pty(ruserbox_ssh::Error),
    InvalidBinary,
    InvalidName,
    InvalidWorkingDirectory,
    InvalidResponse,
    RemoteExit(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binary(String);

impl Binary {
    pub fn at(path: String) -> Result<Self, Error> {
        if !valid_path(&path) || !path.ends_with("/zellij") {
            return Err(Error::InvalidBinary);
        }
        Ok(Self(path))
    }

    pub fn path(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug)]
pub enum AttachMode<'a> {
    /// Reconnect only when the remote CLI lists the exact live session name.
    Existing,
    CreateIfAbsent {
        working_directory: Option<&'a str>,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct Attach<'a> {
    pub name: &'a str,
    pub mode: AttachMode<'a>,
    pub terminal: PtyRequest<'a>,
}

pub struct Zellij<'a> {
    factory: &'a ConnectionFactory,
    policy: &'a ConnectionPolicy,
}

impl<'a> Zellij<'a> {
    pub fn new(factory: &'a ConnectionFactory, policy: &'a ConnectionPolicy) -> Self {
        Self { factory, policy }
    }

    pub async fn discover(
        &self,
        slot: &SessionSlot,
        login: Login,
        route: ConnectionRoute,
    ) -> Result<Option<Binary>, Error> {
        let output = self
            .factory
            .execute(slot, login, route, self.policy, FIND_COMMAND)
            .await
            .map_err(Error::Exec)?;
        found(&output)
    }

    pub async fn list(
        &self,
        slot: &SessionSlot,
        login: Login,
        route: ConnectionRoute,
        binary: &Binary,
    ) -> Result<Vec<String>, Error> {
        let output = self
            .factory
            .execute(slot, login, route, self.policy, &list_command(binary))
            .await
            .map_err(Error::Exec)?;
        sessions(&output)
    }

    pub async fn attach(
        &self,
        slot: &SessionSlot,
        login: Login,
        route: ConnectionRoute,
        binary: &Binary,
        request: Attach<'_>,
    ) -> Result<(TerminalTask, TerminalControl), Error> {
        let command = attach_command(binary, request)?;
        TerminalTask::open_command(
            self.factory,
            slot,
            login,
            route,
            self.policy,
            request.terminal,
            &command,
        )
        .await
        .map_err(Error::Pty)
    }

    /// Explicitly end the named remote session after the user confirms termination.
    /// Dropping a local terminal control has its own detach semantics.
    pub async fn terminate(
        &self,
        slot: &SessionSlot,
        login: Login,
        route: ConnectionRoute,
        binary: &Binary,
        name: &str,
    ) -> Result<(), Error> {
        let output = self
            .factory
            .execute(
                slot,
                login,
                route,
                self.policy,
                &kill_command(binary, name)?,
            )
            .await
            .map_err(Error::Exec)?;
        terminated(&output)
    }
}

/// Locates Zellij through the remote login PATH.
pub const FIND_COMMAND: &str = cli::FIND_COMMAND;

pub fn list_command(binary: &Binary) -> String {
    cli::list_sessions_command(binary.path())
}

pub fn kill_command(binary: &Binary, name: &str) -> Result<String, Error> {
    validate_name(name)?;
    cli::kill_session_command(binary.path(), name).ok_or(Error::InvalidName)
}

/// Interpret the find command. A missing executable is `Ok(None)`.
pub fn found(output: &ExecOutput) -> Result<Option<Binary>, Error> {
    let stdout = std::str::from_utf8(&output.stdout).map_err(|_| Error::InvalidResponse)?;
    match output.exit_status {
        0 => {
            let path = cli::parse_find(stdout).ok_or(Error::InvalidResponse)?;
            Binary::at(path).map(Some)
        }
        1 | 127 if stdout.trim().is_empty() => Ok(None),
        code => Err(Error::RemoteExit(code)),
    }
}

pub fn sessions(output: &ExecOutput) -> Result<Vec<String>, Error> {
    let stdout = std::str::from_utf8(&output.stdout).map_err(|_| Error::InvalidResponse)?;
    let stderr = std::str::from_utf8(&output.stderr).map_err(|_| Error::InvalidResponse)?;
    let code = i32::try_from(output.exit_status).map_err(|_| Error::InvalidResponse)?;
    cli::read_sessions(stdout, stderr, code).ok_or(match code {
        0 => Error::InvalidResponse,
        _ => Error::RemoteExit(output.exit_status),
    })
}

pub fn terminated(output: &ExecOutput) -> Result<(), Error> {
    match output.exit_status {
        0 => Ok(()),
        code => Err(Error::RemoteExit(code)),
    }
}

fn valid_path(path: &str) -> bool {
    path.starts_with('/') && path.len() <= 1024 && !path.chars().any(char::is_control)
}

fn validate_name(name: &str) -> Result<(), Error> {
    if name.len() > 128 || !cli::valid_name(name) {
        return Err(Error::InvalidName);
    }
    Ok(())
}

fn attach_command(binary: &Binary, request: Attach<'_>) -> Result<String, Error> {
    validate_name(request.name)?;
    let AttachMode::CreateIfAbsent { working_directory } = request.mode else {
        return cli::attach_live_command(binary.path(), request.name).ok_or(Error::InvalidName);
    };
    let command =
        cli::attach_command(binary.path(), request.name, true).ok_or(Error::InvalidName)?;
    match working_directory {
        Some(path) if valid_path(path) => Ok(format!("cd {} && {command}", shell_quote_unix(path))),
        Some(_) => Err(Error::InvalidWorkingDirectory),
        None => Ok(command),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(status: u32, stdout: &str, stderr: &str) -> ExecOutput {
        ExecOutput {
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
            exit_status: status,
        }
    }

    #[test]
    fn find_accepts_an_absolute_zellij_path_or_reports_absence() {
        let path = found(&output(0, "/usr/local/bin/zellij\n", ""))
            .unwrap()
            .unwrap();
        assert_eq!(path.path(), "/usr/local/bin/zellij");
        assert_eq!(found(&output(1, "", "")).unwrap(), None);
        assert_eq!(found(&output(127, "", "")).unwrap(), None);
        assert_eq!(found(&output(2, "", "")), Err(Error::RemoteExit(2)));
        assert!(found(&output(0, "relative/zellij\n", "")).is_err());
    }

    #[test]
    fn termination_requires_a_valid_name_and_success() {
        let binary = Binary::at("/usr/bin/zellij".into()).unwrap();
        assert!(kill_command(&binary, "work").unwrap().contains("work"));
        assert_eq!(kill_command(&binary, "bad\nname"), Err(Error::InvalidName));
        assert_eq!(terminated(&output(0, "", "")), Ok(()));
        assert_eq!(terminated(&output(1, "", "")), Err(Error::RemoteExit(1)));
        assert!(list_command(&binary).contains("/usr/bin/zellij"));
    }
}
