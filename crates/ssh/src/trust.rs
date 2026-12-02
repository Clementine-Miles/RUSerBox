use std::sync::Arc;

use russh::client;
use russh::keys::{HashAlg, PublicKey, PublicKeyOrCertificate, ssh_key::Fingerprint};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::attempt::Attempt;
use crate::{AttemptId, Error, HostIdentity, Phase};

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct PinScope {
    pub host: HostIdentity,
    pub algorithm: String,
}

pub enum KnownHostKey {
    PublicKey(Vec<u8>),
    ImportedSha256([u8; 32]),
}

/// Called on blocking workers. Insert only when absent, accept an identical
/// concurrent insert, and return HostKeyMismatch for a conflicting winner.
/// A successful insert must be durable before authentication can proceed.
pub trait KnownHosts: Send + Sync + 'static {
    fn algorithms(&self, host: &HostIdentity) -> Result<Vec<String>, Error>;
    fn lookup(&self, scope: &PinScope) -> Result<Option<KnownHostKey>, Error>;
    fn remember(
        &self,
        scope: &PinScope,
        wire_key: &[u8],
        reviewed_import: Option<[u8; 32]>,
    ) -> Result<(), Error>;
}

pub struct HostKeyPrompt {
    pub attempt: AttemptId,
    pub scope: PinScope,
    pub matches_imported_pin: bool,
    fingerprint: String,
    cancel: CancellationToken,
    disposed: CancellationToken,
    reply: oneshot::Sender<bool>,
}

impl HostKeyPrompt {
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// The application can retire an obsolete dialog before accepting input.
    pub fn is_active(&self) -> bool {
        !self.cancel.is_cancelled() && !self.disposed.is_cancelled() && !self.reply.is_closed()
    }
    pub async fn cancelled(&self) {
        tokio::select! { _ = self.cancel.cancelled() => (), _ = self.disposed.cancelled() => () }
    }

    /// The UI returns the exact SHA256 fingerprint it showed the user.
    pub fn confirm(self, reviewed_fingerprint: &str) -> Result<(), Error> {
        if self.cancel.is_cancelled() || self.disposed.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if reviewed_fingerprint != self.fingerprint {
            return Err(Error::HostKeyRejected);
        }
        self.reply.send(true).map_err(|_| Error::Cancelled)
    }

    pub fn reject(self) {
        let _ = self.reply.send(false);
    }
}

pub struct HostKeyPrompts {
    entries: mpsc::Receiver<HostKeyPrompt>,
    disposed: CancellationToken,
}

impl Drop for HostKeyPrompts {
    fn drop(&mut self) {
        self.disposed.cancel();
    }
}

#[derive(Clone)]
pub(super) struct PromptSender {
    queue: mpsc::Sender<HostKeyPrompt>,
    disposed: CancellationToken,
}

impl PromptSender {
    pub fn new() -> (Self, HostKeyPrompts) {
        let (queue, entries) = mpsc::channel(8);
        let disposed = CancellationToken::new();
        (
            Self {
                queue,
                disposed: disposed.clone(),
            },
            HostKeyPrompts { entries, disposed },
        )
    }

    async fn request(
        &self,
        attempt: &Attempt,
        scope: PinScope,
        fingerprint: String,
        matches_imported_pin: bool,
    ) -> Result<(), Error> {
        let (reply, decision) = oneshot::channel();
        let prompt = HostKeyPrompt {
            attempt: attempt.id,
            scope,
            matches_imported_pin,
            fingerprint,
            cancel: attempt.cancel.clone(),
            disposed: self.disposed.clone(),
            reply,
        };
        self.queue
            .send(prompt)
            .await
            .map_err(|_| Error::HostKeyRejected)?;
        tokio::select! {
            biased;
            _ = self.disposed.cancelled() => Err(Error::HostKeyRejected),
            accepted = decision => if accepted.unwrap_or(false) { Ok(()) } else { Err(Error::HostKeyRejected) },
        }
    }
}

impl HostKeyPrompts {
    /// Skip requests invalidated before the UI reached them.
    pub async fn next(&mut self) -> Option<HostKeyPrompt> {
        while let Some(prompt) = self.entries.recv().await {
            if prompt.is_active() {
                return Some(prompt);
            }
        }
        None
    }
}

/// OpenSSH @cert-authority pattern list and its signing-key fingerprint.
#[derive(Clone)]
pub struct HostAuthority {
    patterns: String,
    fingerprint: Fingerprint,
}

impl HostAuthority {
    pub fn from_openssh(patterns: &str, public_key: &str) -> Result<Self, Error> {
        if !patterns
            .split(',')
            .any(|p| !p.trim().is_empty() && !p.trim().starts_with('!'))
        {
            return Err(Error::InvalidProfile);
        }
        let key = PublicKey::from_openssh(public_key).map_err(|_| Error::InvalidProfile)?;
        Ok(Self {
            patterns: patterns.to_ascii_lowercase(),
            fingerprint: key.fingerprint(HashAlg::Sha256),
        })
    }

    pub(super) fn matches(&self, host: &HostIdentity) -> bool {
        let address = if host.port() == 22 {
            host.address().to_owned()
        } else {
            format!("[{}]:{}", host.address(), host.port())
        };
        let mut included = false;
        for pattern in self.patterns.split(',').map(str::trim) {
            if let Some(excluded) = pattern.strip_prefix('!') {
                if glob(excluded, &address) {
                    return false;
                }
            } else {
                included |= glob(pattern, &address);
            }
        }
        included
    }
}

// OpenSSH host patterns use '*' and '?'. Square brackets around a
// non-default-port endpoint are literal.
fn glob(pattern: &str, name: &str) -> bool {
    let (p, n) = (pattern.as_bytes(), name.as_bytes());
    let (mut i, mut j) = (0, 0);
    let mut star = None;
    while j < n.len() {
        match p.get(i) {
            Some(b'*') => {
                i += 1;
                star = Some((i, j));
            }
            Some(c) if *c == b'?' || c.eq_ignore_ascii_case(&n[j]) => {
                i += 1;
                j += 1;
            }
            _ => match star {
                Some((after, consumed)) => {
                    j = consumed + 1;
                    i = after;
                    star = Some((after, j));
                }
                None => return false,
            },
        }
    }
    p[i..].iter().all(|c| *c == b'*')
}

pub(super) struct Verifier {
    pub attempt: Attempt,
    pub host: HostIdentity,
    pub authorities: Vec<HostAuthority>,
    pub pins: Arc<dyn KnownHosts>,
    pub prompts: PromptSender,
}

impl Verifier {
    async fn verify(&self, presented: &PublicKeyOrCertificate) -> Result<bool, Error> {
        self.attempt.phase(Phase::VerifyingHostKey)?;
        if let PublicKeyOrCertificate::Certificate(cert) = presented {
            if !cert.cert_type().is_host()
                || !cert.critical_options().is_empty()
                || matches!(
                    cert.signature().algorithm(),
                    russh::keys::Algorithm::Rsa { hash: None }
                )
                || !(cert.valid_principals().is_empty()
                    || cert
                        .valid_principals()
                        .iter()
                        .any(|p| glob(p, self.host.address())))
            {
                return Err(Error::HostCertificate);
            }
            cert.validate(self.authorities.iter().map(|ca| &ca.fingerprint))
                .map_err(|_| Error::HostCertificate)?;
            return Ok(true);
        }
        if !self.authorities.is_empty() {
            return Err(Error::HostCertificate);
        }

        let public = presented.public_key();
        let scope = PinScope {
            host: self.host.clone(),
            algorithm: public.algorithm().as_str().to_owned(),
        };
        let wire = public.to_bytes().map_err(|_| Error::Protocol)?;
        let (pins, key) = (self.pins.clone(), scope.clone());
        let stored = tokio::task::spawn_blocking(move || pins.lookup(&key))
            .await
            .map_err(|_| Error::TrustStorage)??;
        let fingerprint = public.fingerprint(HashAlg::Sha256);
        let reviewed_import = match stored {
            Some(KnownHostKey::PublicKey(stored)) => {
                return if stored == wire {
                    Ok(true)
                } else {
                    Err(Error::HostKeyMismatch)
                };
            }
            Some(KnownHostKey::ImportedSha256(expected)) => {
                if fingerprint != Fingerprint::Sha256(expected) {
                    return Err(Error::HostKeyMismatch);
                }
                Some(expected)
            }
            None => None,
        };
        self.prompts
            .request(
                &self.attempt,
                scope.clone(),
                fingerprint.to_string(),
                reviewed_import.is_some(),
            )
            .await?;
        let pins = self.pins.clone();
        let cancel = self.attempt.cancel.clone();
        tokio::task::spawn_blocking(move || {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            pins.remember(&scope, &wire, reviewed_import)
        })
        .await
        .map_err(|_| Error::TrustStorage)??;
        Ok(true)
    }
}

impl client::Handler for Verifier {
    type Error = Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Error> {
        tokio::select! {
            biased;
            _ = self.attempt.cancel.cancelled() => Err(Error::Cancelled),
            decision = self.verify(key) => decision,
        }
    }
}
