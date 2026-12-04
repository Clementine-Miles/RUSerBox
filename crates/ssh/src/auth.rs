use std::sync::Arc;

use russh::client::{Handle, KeyboardInteractiveAuthResponse};
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::attempt::Attempt;
use crate::trust::Verifier;
use crate::{AttemptId, Error};

#[cfg(unix)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentBindingPolicy {
    #[default]
    Required,
    /// The operator selected an agent without the OpenSSH session-binding extension.
    LegacyUnbound,
}

/// Supplied separately from the profile. Credentials have no Debug representation.
pub enum Credential {
    Password(Zeroizing<String>),
    Key(Arc<PrivateKey>),
    KeyboardInteractive(mpsc::Sender<KeyboardChallenge>),
    #[cfg(unix)]
    Agent {
        socket: std::path::PathBuf,
        binding: AgentBindingPolicy,
        identity: Option<russh::keys::ssh_key::Fingerprint>,
    },
}

impl Credential {
    /// Check the structure of an OpenSSH key selected for the native repository.
    /// An encrypted document is persisted without handling its passphrase.
    pub fn validate_saved_key(encoded: &str) -> Result<(), Error> {
        saved_key(encoded).map(|_| ())
    }

    /// Unlock a native OpenSSH key on a blocking worker with an ephemeral passphrase.
    pub fn load_saved_key(encoded: &str, passphrase: Option<&str>) -> Result<Self, Error> {
        let key = saved_key(encoded)?;
        let key = if key.is_encrypted() {
            key.decrypt(passphrase.ok_or(Error::InvalidKey)?)
                .map_err(|_| Error::InvalidKey)?
        } else {
            key
        };
        Ok(Self::Key(Arc::new(key)))
    }

    pub async fn decode_key(
        encoded: Zeroizing<String>,
        passphrase: Option<Zeroizing<String>>,
    ) -> Result<Self, Error> {
        tokio::task::spawn_blocking(move || {
            russh::keys::decode_secret_key(&encoded, passphrase.as_ref().map(|p| p.as_str()))
                .map(|key| Self::Key(Arc::new(key)))
                .map_err(|_| Error::InvalidKey)
        })
        .await
        .map_err(|_| Error::InvalidKey)?
    }

    pub fn keyboard_interactive() -> (Self, mpsc::Receiver<KeyboardChallenge>) {
        let (tx, rx) = mpsc::channel(1);
        (Self::KeyboardInteractive(tx), rx)
    }
}

fn saved_key(encoded: &str) -> Result<PrivateKey, Error> {
    use russh::keys::ssh_key::{Algorithm, Kdf};

    if encoded.len() > 64 * 1024 {
        return Err(Error::InvalidKey);
    }
    let key = PrivateKey::from_openssh(encoded).map_err(|_| Error::InvalidKey)?;
    if !matches!(
        key.algorithm(),
        Algorithm::Ed25519 | Algorithm::Rsa { .. } | Algorithm::Ecdsa { .. }
    ) || matches!(key.kdf(), Kdf::Bcrypt { rounds, .. } if *rounds > 256)
    {
        return Err(Error::InvalidKey);
    }
    Ok(key)
}

pub struct KeyboardQuestion {
    pub text: String,
    pub echo: bool,
}

pub struct KeyboardChallenge {
    pub attempt: AttemptId,
    pub name: String,
    pub instructions: String,
    pub questions: Vec<KeyboardQuestion>,
    cancel: CancellationToken,
    answers: oneshot::Sender<Vec<Zeroizing<String>>>,
}

impl KeyboardChallenge {
    pub async fn cancelled(&self) {
        self.cancel.cancelled().await;
    }

    pub fn answer(self, answers: Vec<Zeroizing<String>>) -> Result<(), Error> {
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if answers.len() != self.questions.len() {
            return Err(Error::Authentication);
        }
        self.answers.send(answers).map_err(|_| Error::Cancelled)
    }
}

pub(super) async fn authenticate(
    handle: &mut Handle<Verifier>,
    attempt: &Attempt,
    user: &str,
    credential: Credential,
) -> Result<(), Error> {
    let accepted = match credential {
        Credential::Password(mut password) => handle
            .authenticate_password(user, std::mem::take(&mut *password))
            .await?
            .success(),
        Credential::Key(key) => {
            let hash = signature_hash(handle, key.algorithm()).await?;
            handle
                .authenticate_publickey(user, PrivateKeyWithHashAlg::new(key, hash))
                .await?
                .success()
        }
        #[cfg(unix)]
        Credential::Agent {
            socket,
            binding,
            identity,
        } => {
            return authenticate_agent(handle, user, &socket, binding, identity).await;
        }
        Credential::KeyboardInteractive(questions) => {
            let mut step = handle
                .authenticate_keyboard_interactive_start(user, None)
                .await?;
            loop {
                match step {
                    KeyboardInteractiveAuthResponse::Success => break true,
                    KeyboardInteractiveAuthResponse::Failure { .. } => break false,
                    KeyboardInteractiveAuthResponse::InfoRequest {
                        name,
                        instructions,
                        prompts,
                    } => {
                        let responses = if prompts.is_empty() {
                            Vec::new()
                        } else {
                            let (answers, rx) = oneshot::channel();
                            let challenge = KeyboardChallenge {
                                attempt: attempt.id,
                                name,
                                instructions,
                                questions: prompts
                                    .into_iter()
                                    .map(|p| KeyboardQuestion {
                                        text: p.prompt,
                                        echo: p.echo,
                                    })
                                    .collect(),
                                cancel: attempt.cancel.clone(),
                                answers,
                            };
                            questions
                                .send(challenge)
                                .await
                                .map_err(|_| Error::Authentication)?;
                            rx.await
                                .map_err(|_| Error::Authentication)?
                                .into_iter()
                                .map(|mut s| std::mem::take(&mut *s))
                                .collect()
                        };
                        step = handle
                            .authenticate_keyboard_interactive_respond(responses)
                            .await?;
                    }
                }
            }
        }
    };
    if accepted {
        Ok(())
    } else {
        Err(Error::Authentication)
    }
}

#[cfg(unix)]
async fn authenticate_agent(
    handle: &mut Handle<Verifier>,
    user: &str,
    socket: &std::path::Path,
    binding_policy: AgentBindingPolicy,
    identity: Option<russh::keys::ssh_key::Fingerprint>,
) -> Result<(), Error> {
    use russh::keys::agent::{AgentIdentity, client::AgentClient};
    if !socket.is_absolute() {
        return Err(Error::InvalidProfile);
    }
    let mut agent = AgentClient::connect_uds(socket)
        .await
        .map_err(|_| Error::AgentUnavailable)?;
    if binding_policy == AgentBindingPolicy::Required {
        let binding = handle.agent_session_binding().ok_or(Error::AgentBinding)?;
        agent
            .bind_session(binding, false)
            .await
            .map_err(|_| Error::AgentBinding)?;
    }
    let keys = agent
        .request_identities()
        .await
        .map_err(|_| Error::AgentUnavailable)?;
    for offered in keys {
        let public = offered.public_key();
        if identity
            .as_ref()
            .is_some_and(|id| public.fingerprint(HashAlg::Sha256) != *id)
        {
            continue;
        }
        let hash = signature_hash(handle, public.algorithm()).await?;
        let auth = match offered {
            AgentIdentity::PublicKey { key, .. } => {
                handle
                    .authenticate_publickey_with(user, key, hash, &mut agent)
                    .await
            }
            AgentIdentity::Certificate { certificate, .. } => {
                handle
                    .authenticate_certificate_with(user, certificate, hash, &mut agent)
                    .await
            }
        }
        .map_err(|error| match error {
            russh::AgentAuthError::Send(_) => Error::Network,
            russh::AgentAuthError::Key(_) => Error::AgentSigning,
        })?;
        if auth.success() {
            return Ok(());
        }
    }
    Err(Error::Authentication)
}

async fn signature_hash(
    handle: &Handle<Verifier>,
    algorithm: russh::keys::Algorithm,
) -> Result<Option<HashAlg>, Error> {
    if !algorithm.is_rsa() {
        return Ok(None);
    }
    // Without server-sig-algs try RSA/SHA-256. A legacy SHA-1-only offer
    // cannot implicitly enable SHA-1 for either an imported or an agent key.
    match handle.best_supported_rsa_hash().await? {
        Some(None) => Err(Error::Authentication),
        Some(hash) => Ok(hash),
        None => Ok(Some(HashAlg::Sha256)),
    }
}
