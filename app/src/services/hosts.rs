//! Resolves saved machine identities and credentials on the storage worker.

use std::fmt::Write as _;

use ruserbox_ssh::{ConnectionRoute, Credential, HostIdentity, Login};
use ruserbox_storage::{
    ClientStore, Credential as StoredCredential, CredentialKind, HostJump, HostProfile, PrivateKey,
    SshLoginProfile, SshSettings, StoredSshCredential,
};
use zeroize::Zeroizing;

pub(crate) mod edit;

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
        self.authenticated(Credential::Password(password))
    }

    fn authenticated(self, credential: Credential) -> Login {
        Login {
            host: self.host,
            user: self.user,
            credential,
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
    pub ssh: Option<SavedSsh>,
    pub tags: Vec<String>,
    /// Stable IDs of the saved jump route, in connection order.
    pub jumps: Vec<String>,
    revision: i64,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SavedSsh {
    pub endpoint: Endpoint,
    pub authentication: SavedAuth,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SavedAuth {
    Password { remembered: bool },
    PrivateKey,
}

pub(crate) struct ResolvedLogin {
    pub login: Login,
    pub route: ConnectionRoute,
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
    pub tags: Vec<String>,
    pub password: Option<Zeroizing<String>>,
    pub jumps: Vec<String>,
}

impl SavedHost {
    pub(crate) fn from_profile(profile: HostProfile) -> Self {
        let ssh = ssh_profile(&profile);
        Self {
            id: profile.id,
            name: profile.name,
            ssh,
            tags: profile.tags,
            jumps: Vec::new(),
            revision: profile.rev,
        }
    }

    /// Include the stored jump route, for display and editing.
    pub(crate) fn with_route(profile: HostProfile, store: &ClientStore) -> Result<Self, String> {
        let jumps = store
            .host_jumps(&profile.id)
            .map_err(storage_error)?
            .into_iter()
            .map(|jump| jump.target_id)
            .collect();
        Ok(Self {
            jumps,
            ..Self::from_profile(profile)
        })
    }
}

fn ssh_profile(profile: &HostProfile) -> Option<SavedSsh> {
    let ssh = &profile.ssh;
    if !ssh.enabled
        || profile.is_local
        || profile
            .system_type
            .as_ref()
            .is_some_and(|kind| kind.eq_ignore_ascii_case("windows"))
        || (ssh.private_key_id.is_some() && ssh.password_id.is_some())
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
    Some(SavedSsh {
        endpoint,
        authentication: if ssh.private_key_id.is_some() {
            SavedAuth::PrivateKey
        } else {
            SavedAuth::Password {
                remembered: ssh.password_id.is_some(),
            }
        },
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
        hosts: profiles
            .into_iter()
            .map(|profile| SavedHost::with_route(profile, store))
            .collect::<Result<_, _>>()?,
        after,
        next,
    })
}

pub(crate) fn save(store: &ClientStore, new: NewHost) -> Result<SavedHost, String> {
    save_with_key(store, new, None)
}

pub(crate) fn save_with_key(
    store: &ClientStore,
    new: NewHost,
    key: Option<Zeroizing<String>>,
) -> Result<SavedHost, String> {
    let updated_at = super::timestamp_millis()?;
    let name = new.name.trim();
    if name.len() > 512 || name.chars().any(char::is_control) {
        return Err("Enter a valid machine name".into());
    }
    let Endpoint { host, user } = new.endpoint;
    let id = random_id("host")?;
    let private_key = key.map(|key| {
        Credential::validate_saved_key(&key)
            .map_err(|_| "Choose an OpenSSH Ed25519, RSA or ECDSA key within the supported unlock limits")?;
        Ok::<_, String>(PrivateKey {
            id: random_id("key")?,
            name: format!("{} ({id})", if name.is_empty() { host.address() } else { name }),
            key,
            comment: None,
            updated_at,
            rev: 1,
        })
    }).transpose()?;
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
            private_key_id: private_key.as_ref().map(|record| record.id.clone()),
            enabled: true,
            ..Default::default()
        },
        monitor: Default::default(),
        tags: new.tags,
        updated_at,
        rev: 1,
    };
    let jumps = new
        .jumps
        .into_iter()
        .enumerate()
        .map(|(index, target_id)| HostJump {
            ordinal: index as i64,
            target_id,
        })
        .collect::<Vec<_>>();
    store
        .create_host_profile_with_route(&host, credential.as_ref(), private_key.as_ref(), &jumps)
        .map_err(storage_error)?;
    SavedHost::with_route(host, store)
}

pub(crate) fn login(
    store: &ClientStore,
    selected: SavedHost,
    entered: Option<Zeroizing<String>>,
) -> Result<(String, ResolvedLogin), String> {
    let profiles = store
        .ssh_route_profile(&selected.id, selected.revision, entered.is_none())
        .map_err(|error| match error {
            ruserbox_storage::Error::HostMissing => "The saved machine was removed".into(),
            ruserbox_storage::Error::HostRevisionChanged => {
                "The machine changed. Select it again before connecting".into()
            }
            ruserbox_storage::Error::CredentialReference => {
                "A saved SSH credential is missing or incompatible".into()
            }
            error => storage_error(error),
        })?;
    let ssh = ssh_profile(&profiles.target.host)
        .ok_or("This machine requires a different connection policy")?;
    if selected.ssh.as_ref() != Some(&ssh) {
        return Err("The machine changed. Select it again before connecting".into());
    }
    let mut route = ConnectionRoute::default();
    for hop in profiles.jumps {
        let ssh = ssh_profile(&hop.host)
            .ok_or("A jump host requires an unsupported connection policy")?;
        let login = credential_login(ssh, hop.credential, None)
            .map_err(|error| format!("Jump host {}: {error}", hop.host.name))?;
        route.jumps.push(login);
    }
    let SshLoginProfile { host, credential } = profiles.target;
    let login = credential_login(ssh, credential, entered)?;
    Ok((host.name, ResolvedLogin { login, route }))
}

fn credential_login(
    ssh: SavedSsh,
    stored: Option<StoredSshCredential>,
    entered: Option<Zeroizing<String>>,
) -> Result<Login, &'static str> {
    match (ssh.authentication, stored) {
        (SavedAuth::PrivateKey, Some(StoredSshCredential::Key(key))) => {
            let credential =
                Credential::load_saved_key(&key.key, entered.as_deref().map(String::as_str))
                    .map_err(|_| "Could not unlock the selected SSH key")?;
            Ok(ssh.endpoint.authenticated(credential))
        }
        (SavedAuth::Password { .. }, password) => {
            let password = entered
                .or_else(|| match password {
                    Some(StoredSshCredential::Password(password)) => Some(password.secret),
                    _ => None,
                })
                .ok_or("Enter the SSH password or save a password for this jump host")?;
            Ok(ssh.endpoint.login(password))
        }
        _ => Err("The selected SSH private key is missing"),
    }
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

pub(crate) fn random_id(prefix: &str) -> Result<String, String> {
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
