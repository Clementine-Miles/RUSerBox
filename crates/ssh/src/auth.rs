use std::sync::Arc;

use russh::client::{Handle, KeyboardInteractiveAuthResponse};
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::attempt::Attempt;
use crate::trust::Verifier;
use crate::{AttemptId, Error};

/// Supplied separately from the profile. Credentials have no Debug representation.
pub enum Credential {
    Password(Zeroizing<String>),
    Key(Arc<PrivateKey>),
    KeyboardInteractive(mpsc::Sender<KeyboardChallenge>),
}

impl Credential {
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
            let hash = if key.algorithm().is_rsa() {
                // Without server-sig-algs, try RSA/SHA-256. A legacy SHA-1-only
                // offer cannot implicitly enable SHA-1.
                match handle.best_supported_rsa_hash().await? {
                    Some(None) => return Err(Error::Authentication),
                    Some(hash) => hash,
                    None => Some(HashAlg::Sha256),
                }
            } else {
                None
            };
            handle
                .authenticate_publickey(user, PrivateKeyWithHashAlg::new(key, hash))
                .await?
                .success()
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
