//! Resolves saved machine identities and credentials on the storage worker.

use std::fmt::Write as _;

use ruserbox_ssh::{Credential, HostIdentity, Login};
use ruserbox_storage::{
    ClientStore, Credential as StoredCredential, CredentialKind, HostProfile, SshSettings,
};
use zeroize::Zeroizing;

const PAGE_SIZE: usize = 16;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    pub host: HostIdentity,
    pub user: String,
}

impl Endpoint {
    pub fn new(id: &str, address: &str, port: u16, user: &str) -> Result<Self, &'static str> {
        let host =
            HostIdentity::new(id, address.trim(), port).map_err(|_| "Invalid SSH endpoint")?;
        let user = user.trim();
        if user.is_empty() || user.len() > 512 || user.chars().any(char::is_control) {
            return Err("Enter a valid SSH username");
        }
        Ok(Self {
            host,
            user: user.to_owned(),
        })
    }

    pub fn login(self, password: Zeroizing<String>) -> Login {
        Login {
            host: self.host,
            user: self.user,
            credential: Credential::Password(password),
        }
    }

    pub fn label(&self) -> String {
        format!("{}@{}", self.user, address_label(&self.host))
    }
}

pub(crate) fn address_label(host: &HostIdentity) -> String {
    let address = host.address();
    if address.contains(':') {
        format!("[{address}]:{}", host.port())
    } else {
        format!("{address}:{}", host.port())
    }
}

#[derive(Clone)]
pub(crate) struct SavedHost {
    pub id: String,
    pub name: String,
    pub ssh: Option<DirectSsh>,
    revision: i64,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DirectSsh {
    pub endpoint: Endpoint,
    pub remembered: bool,
}

#[derive(Default)]
pub(crate) struct HostPage {
    pub hosts: Vec<SavedHost>,
    pub after: Option<String>,
    pub next: Option<String>,
}

pub(crate) struct NewHost {
    pub endpoint: Endpoint,
    pub name: String,
    pub password: Option<Zeroizing<String>>,
}

impl SavedHost {
    fn from_profile(profile: HostProfile) -> Self {
        let ssh = direct_ssh(&profile);
        Self {
            id: profile.id,
            name: profile.name,
            ssh,
            revision: profile.rev,
        }
    }
}

fn direct_ssh(profile: &HostProfile) -> Option<DirectSsh> {
    let ssh = &profile.ssh;
    if !ssh.enabled
        || profile.is_local
        || profile
            .system_type
            .as_ref()
            .is_some_and(|kind| kind.eq_ignore_ascii_case("windows"))
        || ssh.private_key_id.is_some()
        || ssh.key_path.is_some()
        || ssh.alternate_url.is_some()
        || ssh.proxy_command.is_some()
        || ssh.identity_agent.is_some()
        || ssh.control_path.is_some()
        || ssh.allow_legacy_algorithms
        || ssh.forward_agent
    {
        return None;
    }
    let endpoint = Endpoint::new(
        &profile.id,
        ssh.address.as_deref()?,
        ssh.port.unwrap_or(22),
        ssh.user.as_deref()?,
    )
    .ok()?;
    Some(DirectSsh {
        endpoint,
        remembered: ssh.password_id.is_some(),
    })
}

pub(crate) fn page(store: &ClientStore, after: Option<String>) -> Result<HostPage, String> {
    let mut profiles = store
        .list_host_profiles(after.as_deref(), PAGE_SIZE + 1)
        .map_err(storage_error)?;
    let next = if profiles.len() > PAGE_SIZE {
        profiles.truncate(PAGE_SIZE);
        Some(profiles[PAGE_SIZE - 1].id.clone())
    } else {
        None
    };
    Ok(HostPage {
        hosts: profiles.into_iter().map(SavedHost::from_profile).collect(),
        after,
        next,
    })
}

pub(crate) fn save(store: &ClientStore, new: NewHost) -> Result<SavedHost, String> {
    let updated_at = super::timestamp_millis()?;
    let name = new.name.trim();
    if name.len() > 512 || name.chars().any(char::is_control) {
        return Err("Enter a valid machine name".into());
    }
    let Endpoint { host, user } = new.endpoint;
    let id = random_id("host")?;
    let credential = new
        .password
        .map(|secret| {
            Ok::<_, String>(StoredCredential {
                id: random_id("password")?,
                kind: CredentialKind::SshPassword,
                secret,
                updated_at,
                rev: 1,
            })
        })
        .transpose()?;
    let host = HostProfile {
        id,
        name: if name.is_empty() {
            host.address()
        } else {
            name
        }
        .to_owned(),
        system_type: None,
        auto_connect: false,
        is_local: false,
        preferred_transport: Some("ssh".into()),
        ssh: SshSettings {
            address: Some(host.address().to_owned()),
            port: Some(host.port()),
            user: Some(user),
            password_id: credential.as_ref().map(|record| record.id.clone()),
            enabled: true,
            ..Default::default()
        },
        monitor: Default::default(),
        tags: Vec::new(),
        updated_at,
        rev: 1,
    };
    store
        .create_host_profile(&host, credential.as_ref())
        .map_err(storage_error)?;
    Ok(SavedHost::from_profile(host))
}

pub(crate) fn login(
    store: &ClientStore,
    selected: SavedHost,
    entered: Option<Zeroizing<String>>,
) -> Result<(String, Login), String> {
    let profile = store
        .host_profile(&selected.id)
        .map_err(storage_error)?
        .ok_or("The saved machine was removed")?;
    let ssh = direct_ssh(&profile).ok_or("This machine requires a different connection policy")?;
    if profile.rev != selected.revision || selected.ssh.as_ref() != Some(&ssh) {
        return Err("The machine changed. Select it again before connecting".into());
    }
    // Never dial a saved target directly if its profile requires jump hosts.
    if !store
        .host_jumps(&profile.id)
        .map_err(storage_error)?
        .is_empty()
    {
        return Err("This machine requires an SSH jump route".into());
    }
    let password = match (profile.ssh.password_id, entered) {
        (_, Some(password)) => password,
        (Some(id), None) => {
            store
                .credential(&id)
                .map_err(storage_error)?
                .filter(|record| record.kind == CredentialKind::SshPassword)
                .ok_or("The saved SSH password is unavailable")?
                .secret
        }
        (None, None) => return Err("Enter the SSH password".into()),
    };
    Ok((profile.name, ssh.endpoint.login(password)))
}

pub(crate) fn forget_password(
    store: &ClientStore,
    selected: SavedHost,
) -> Result<SavedHost, String> {
    store
        .forget_ssh_password(&selected.id, selected.revision, super::timestamp_millis()?)
        .map(SavedHost::from_profile)
        .map_err(storage_error)
}

fn random_id(prefix: &str) -> Result<String, String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| "Could not generate a stable ID")?;
    let mut id = String::with_capacity(prefix.len() + 1 + bytes.len() * 2);
    id.push_str(prefix);
    id.push('-');
    for byte in bytes {
        write!(id, "{byte:02x}").expect("writing to String is infallible");
    }
    Ok(id)
}

fn storage_error(error: ruserbox_storage::Error) -> String {
    format!("Client storage: {error}")
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
