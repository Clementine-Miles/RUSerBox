//! Reviewed edits, deletion, search, trust replacement and Zellij
//! associations for saved machines. Runs on the storage worker.

use ruserbox_ssh::{Credential, wire_key_fingerprint};
use ruserbox_storage::{
    ClientStore, Credential as StoredCredential, CredentialKind, HostEdit, HostJump, HostProfile,
    KnownHostEndpoint, PinnedHostKey, PrivateKey, ZellijSession,
};
use zeroize::Zeroizing;

use super::{Endpoint, HostPage, PAGE_SIZE, SavedHost, random_id, ssh_profile, storage_error};

pub(crate) const MAX_TAGS: usize = 32;
const MAX_TAG_CHARS: usize = 64;

/// How a reviewed edit changes the machine's SSH authentication.
pub(crate) enum AuthChange {
    Keep,
    /// Ask for a password on each connection; stored credentials are released.
    PromptPassword,
    StorePassword(Zeroizing<String>),
    /// Replace the credential with a newly imported OpenSSH private key.
    ImportKey(Zeroizing<String>),
}

pub(crate) struct HostDraft {
    pub endpoint: Endpoint,
    pub name: String,
    pub tags: Vec<String>,
    pub authentication: AuthChange,
    /// `None` keeps the stored route.
    pub jumps: Option<Vec<String>>,
}

/// Split a comma-separated tag list, trimming and dropping duplicates.
pub(crate) fn parse_tags(text: &str) -> Result<Vec<String>, &'static str> {
    let mut tags: Vec<String> = Vec::new();
    for tag in text
        .split([',', '，'])
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        if tag.chars().count() > MAX_TAG_CHARS || tag.chars().any(char::is_control) {
            return Err("Tags are limited to 64 printable characters");
        }
        if !tags.iter().any(|known| known == tag) {
            tags.push(tag.to_owned());
        }
    }
    if tags.len() > MAX_TAGS {
        return Err("Use at most 32 tags");
    }
    Ok(tags)
}

/// Replace a saved machine after the user reviewed `selected`.
pub(crate) fn update(
    store: &ClientStore,
    selected: &SavedHost,
    draft: HostDraft,
) -> Result<SavedHost, String> {
    let updated_at = super::super::timestamp_millis()?;
    let current = store
        .host_profile(&selected.id)
        .map_err(storage_error)?
        .ok_or("The saved machine was removed")?;
    if current.rev != selected.revision {
        return Err("The machine changed. Select it again before editing".into());
    }
    if ssh_profile(&current).is_none() {
        return Err("This machine uses a connection policy that cannot be edited here".into());
    }
    let name = draft.name.trim();
    if name.len() > 512 || name.chars().any(char::is_control) {
        return Err("Enter a valid machine name".into());
    }
    let Endpoint { host, user } = draft.endpoint;
    if host.profile_id() != selected.id {
        return Err("The machine identity does not match the selection".into());
    }
    let mut profile: HostProfile = current.clone();
    profile.name = if name.is_empty() {
        host.address()
    } else {
        name
    }
    .to_owned();
    profile.tags = draft.tags;
    profile.ssh.address = Some(host.address().to_owned());
    profile.ssh.port = Some(host.port());
    profile.ssh.user = Some(user);
    let mut password = None;
    let mut key = None;
    match draft.authentication {
        AuthChange::Keep => {}
        AuthChange::PromptPassword => {
            profile.ssh.password_id = None;
            profile.ssh.private_key_id = None;
        }
        AuthChange::StorePassword(secret) => {
            let credential = StoredCredential {
                id: random_id("password")?,
                kind: CredentialKind::SshPassword,
                secret,
                updated_at,
                rev: 1,
            };
            profile.ssh.password_id = Some(credential.id.clone());
            profile.ssh.private_key_id = None;
            password = Some(credential);
        }
        AuthChange::ImportKey(text) => {
            Credential::validate_saved_key(&text).map_err(|_| {
                "Choose an OpenSSH Ed25519, RSA or ECDSA key within the supported unlock limits"
            })?;
            let id = random_id("key")?;
            profile.ssh.private_key_id = Some(id.clone());
            profile.ssh.password_id = None;
            key = Some(PrivateKey {
                name: format!("{} ({id})", profile.name),
                id,
                key: text,
                comment: None,
                updated_at,
                rev: 1,
            });
        }
    }
    let jumps = draft.jumps.map(|ids| {
        ids.into_iter()
            .enumerate()
            .map(|(index, target_id)| HostJump {
                ordinal: index as i64,
                target_id,
            })
            .collect::<Vec<_>>()
    });
    store
        .update_host_profile(HostEdit {
            host: &profile,
            expected_revision: selected.revision,
            updated_at,
            new_password: password.as_ref(),
            new_private_key: key.as_ref(),
            jumps: jumps.as_deref(),
        })
        .map_err(edit_error)
        .and_then(|profile| SavedHost::with_route(profile, store))
}

/// Delete a reviewed machine with its route, forwards, pins and sessions.
pub(crate) fn delete(store: &ClientStore, selected: &SavedHost) -> Result<(), String> {
    store
        .delete_host_profile(&selected.id, selected.revision)
        .map(drop)
        .map_err(edit_error)
}

fn edit_error(error: ruserbox_storage::Error) -> String {
    use ruserbox_storage::Error as E;
    match error {
        E::HostMissing => "The saved machine was removed".into(),
        E::HostRevisionChanged => "The machine changed. Select it again before editing".into(),
        E::HostInUse => "Another machine uses this one as a jump host".into(),
        E::HostJumpReference => "A selected jump host was removed".into(),
        E::HostJumpCycle => "The jump route repeats a machine".into(),
        E::HostJumpLimit => "The jump route is too long".into(),
        E::HostTags => "Tags must be unique".into(),
        error => storage_error(error),
    }
}

/// Case-insensitive match on name, endpoint, user and tags. A `tag:` term
/// requires an exact tag; other terms must each appear somewhere.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct HostFilter {
    terms: Vec<String>,
    tags: Vec<String>,
}

impl HostFilter {
    pub fn parse(text: &str) -> Self {
        let mut filter = Self::default();
        for term in text.split_whitespace().take(16) {
            match term.strip_prefix("tag:") {
                Some(tag) if !tag.is_empty() => filter.tags.push(tag.to_lowercase()),
                _ => filter.terms.push(term.to_lowercase()),
            }
        }
        filter
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.tags.is_empty()
    }

    pub fn matches(&self, profile: &HostProfile) -> bool {
        let tags: Vec<String> = profile.tags.iter().map(|tag| tag.to_lowercase()).collect();
        if !self.tags.iter().all(|wanted| tags.contains(wanted)) {
            return false;
        }
        let haystack = [
            Some(profile.name.as_str()),
            profile.ssh.address.as_deref(),
            profile.ssh.user.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(str::to_lowercase)
        .chain(tags)
        .collect::<Vec<_>>()
        .join("\n");
        self.terms
            .iter()
            .all(|term| haystack.contains(term.as_str()))
    }
}

/// A filtered page. Pages can be shorter than the page size when the scan
/// budget ends first; `next` then continues from the last scanned row.
pub(crate) fn search(
    store: &ClientStore,
    after: Option<String>,
    filter: &HostFilter,
) -> Result<HostPage, String> {
    if filter.is_empty() {
        return super::page(store, after);
    }
    let (mut profiles, cursor) = store
        .find_host_profiles(after.as_deref(), PAGE_SIZE + 1, |profile| {
            filter.matches(profile)
        })
        .map_err(storage_error)?;
    let next = if profiles.len() > PAGE_SIZE {
        profiles.truncate(PAGE_SIZE);
        Some(profiles[PAGE_SIZE - 1].id.clone())
    } else {
        cursor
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

/// The pins the user reviews before replacing trust for a saved machine.
pub(crate) struct TrustReview {
    pub host: SavedHost,
    pins: Vec<PinnedHostKey>,
    /// Algorithm and SHA256 fingerprint of each stored pin, in storage order.
    pub fingerprints: Vec<(String, String)>,
}

fn pin_endpoint(host: &SavedHost) -> Result<KnownHostEndpoint<'_>, String> {
    let ssh = host
        .ssh
        .as_ref()
        .ok_or("This machine has no editable SSH endpoint")?;
    Ok(KnownHostEndpoint {
        profile_id: &host.id,
        address: ssh.endpoint.host.address(),
        port: ssh.endpoint.host.port(),
    })
}

pub(crate) fn trust_review(store: &ClientStore, host: SavedHost) -> Result<TrustReview, String> {
    let pins = store
        .pinned_host_keys(pin_endpoint(&host)?)
        .map_err(storage_error)?;
    let fingerprints = pins
        .iter()
        .map(|pin| {
            let fingerprint = wire_key_fingerprint(&pin.wire_key)
                .unwrap_or_else(|_| "unreadable stored key".into());
            (pin.algorithm.clone(), fingerprint)
        })
        .collect();
    Ok(TrustReview {
        host,
        pins,
        fingerprints,
    })
}

/// Forget exactly the reviewed pins. The next connection shows the
/// presented key's fingerprint for an explicit first-use confirmation.
pub(crate) fn replace_trust(store: &ClientStore, review: TrustReview) -> Result<usize, String> {
    store
        .forget_host_keys(pin_endpoint(&review.host)?, &review.pins)
        .map_err(|error| match error {
            ruserbox_storage::Error::HostKeysChanged => {
                "The stored host keys changed. Review them again".into()
            }
            error => storage_error(error),
        })
}

pub(crate) fn remember_session(
    store: &ClientStore,
    host_id: &str,
    session: &str,
    working_directory: Option<&str>,
) -> Result<(), String> {
    let now = super::super::timestamp_millis()?;
    store
        .remember_zellij_session(&ZellijSession {
            host_id: host_id.to_owned(),
            session: session.to_owned(),
            working_directory: working_directory.map(str::to_owned),
            created_at: now,
            last_attached_at: now,
        })
        .map_err(|error| match error {
            ruserbox_storage::Error::SessionLimit => {
                "Forget an older Zellij session before remembering another".into()
            }
            error => storage_error(error),
        })
}

pub(crate) fn sessions(store: &ClientStore, host_id: &str) -> Result<Vec<ZellijSession>, String> {
    store.zellij_sessions(host_id).map_err(storage_error)
}

pub(crate) fn forget_session(
    store: &ClientStore,
    host_id: &str,
    session: &str,
) -> Result<(), String> {
    store
        .forget_zellij_session(host_id, session)
        .map(drop)
        .map_err(storage_error)
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
