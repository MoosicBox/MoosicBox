//! Push notifications for a `HyperChad` app's server: send a [`Message`] to a
//! user's phones through whichever push service each one registered with.
//!
//! A phone registers with a provider through `hyperchad_notifications` and
//! hands the app's server a [`Registration`]: the provider's name and an
//! opaque token. The server keeps them per user and sends with [`Push`],
//! which hands each registration to the [`Backend`] for its provider:
//! Firebase Cloud Messaging ([`fcm::Fcm`], feature `fcm`), or the app's own.
//!
//! A send that finds a registration dead (the app uninstalled, the token
//! replaced) answers [`Outcome::Gone`]: the server should forget it.
//!
//! ```rust,no_run
//! # #[cfg(all(feature = "fcm", any(feature = "reqwest", feature = "simulator")))]
//! # async fn example(service_account: &str) -> Result<(), hyperchad_push::Error> {
//! use hyperchad_push::{Message, Push, Registration};
//!
//! let push = Push::new().with_backend(hyperchad_push::fcm::Fcm::from_service_account(service_account)?);
//! let registration = Registration { provider: "fcm".into(), token: "…".into() };
//! let message = Message {
//!     title: Some("Your turn".into()),
//!     page: Some("/games/42".into()),
//!     channel: Some("turns".into()),
//!     ..Message::default()
//! };
//! if push.send(&registration, &message).await? == hyperchad_push::Outcome::Gone {
//!     // forget the registration
//! }
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

// Sending needs one of `switchy_http`'s clients.
#[cfg(all(feature = "fcm", any(feature = "reqwest", feature = "simulator")))]
pub mod fcm;

use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// A phone's registration with a push provider, as
/// `hyperchad_notifications` hands it to the app.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Registration {
    /// The provider: the [`Backend::provider`] that sends to it.
    pub provider: String,
    /// The phone's address with the provider.
    pub token: String,
}

/// A notification to push.
///
/// Each field travels in the message's data under its name, where the phone's
/// `hyperchad_notifications` reads it: with a `title`, the phone shows a
/// notification even when the app isn't running; without one, only the
/// running app gets the message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Message {
    /// A notification with the same id replaces this one.
    pub id: Option<String>,
    pub title: Option<String>,
    pub body: Option<String>,
    /// The app's page the notification's tap opens (`/games/42`).
    pub page: Option<String>,
    /// The Android notification channel it shows in.
    pub channel: Option<String>,
    /// Notifications in the same group show together.
    pub group: Option<String>,
    /// Anything else for the app; the fields above win over keys named like
    /// them.
    pub data: BTreeMap<String, String>,
}

/// The data key of a message that clears a notification: its value is the
/// notification's id (see [`Message::clear`]).
pub const CLEAR: &str = "clear";

impl Message {
    /// A silent message that clears the notification `id` from the phone,
    /// showing nothing: for when what it said no longer applies (the user
    /// acted on it somewhere else, say). `hyperchad_notifications` handles it.
    #[must_use]
    pub fn clear(id: impl Into<String>) -> Self {
        Self {
            data: BTreeMap::from([(CLEAR.to_owned(), id.into())]),
            ..Self::default()
        }
    }

    /// Everything the message carries, as the phone reads it.
    #[must_use]
    pub fn to_data(&self) -> BTreeMap<String, String> {
        let mut data = self.data.clone();
        let fields = [
            ("id", &self.id),
            ("title", &self.title),
            ("body", &self.body),
            ("page", &self.page),
            ("channel", &self.channel),
            ("group", &self.group),
        ];
        for (name, value) in fields {
            if let Some(value) = value {
                data.insert(name.to_owned(), value.clone());
            }
        }
        data
    }
}

/// What became of a send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The provider took the message.
    Delivered,
    /// The registration is dead: forget it.
    Gone,
}

/// Why a send failed. A failed send may work later; a dead registration is
/// [`Outcome::Gone`], not an error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No backend sends to the registration's provider.
    #[error("no push backend for the provider {0:?}")]
    UnknownProvider(String),
    /// The backend's configuration (its credentials, say) is unusable.
    #[error("push backend configuration: {0}")]
    Config(String),
    /// The provider couldn't be reached.
    #[error("push provider unreachable: {0}")]
    Http(String),
    /// The provider refused the backend's credentials.
    #[error("push provider refused the credentials: {0}")]
    Unauthorized(String),
    /// The provider refused the message.
    #[error("push provider refused the message ({status}): {message}")]
    Rejected { status: u16, message: String },
}

/// A push service the server sends through.
#[async_trait]
pub trait Backend: Send + Sync {
    /// The provider it sends to, as registrations name it (`fcm`, …).
    fn provider(&self) -> &str;

    /// Sends `message` to the phone `token` names.
    ///
    /// # Errors
    ///
    /// * If the message couldn't be sent (see [`Error`])
    async fn send(&self, token: &str, message: &Message) -> Result<Outcome, Error>;
}

/// The server's push backends, by provider.
#[derive(Clone, Default)]
pub struct Push {
    backends: BTreeMap<String, Arc<dyn Backend>>,
}

impl std::fmt::Debug for Push {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Push")
            .field("providers", &self.backends.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Push {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sends to `backend`'s provider with `backend`, instead of any backend
    /// before it.
    #[must_use]
    pub fn with_backend(mut self, backend: impl Backend + 'static) -> Self {
        self.backends
            .insert(backend.provider().to_owned(), Arc::new(backend));
        self
    }

    /// Whether a backend sends to `provider`.
    #[must_use]
    pub fn supports(&self, provider: &str) -> bool {
        self.backends.contains_key(provider)
    }

    /// Sends `message` to `registration`'s phone.
    ///
    /// # Errors
    ///
    /// * If no backend sends to the registration's provider
    /// * If the backend couldn't send it (see [`Error`])
    pub async fn send(
        &self,
        registration: &Registration,
        message: &Message,
    ) -> Result<Outcome, Error> {
        let backend = self
            .backends
            .get(&registration.provider)
            .ok_or_else(|| Error::UnknownProvider(registration.provider.clone()))?;
        backend.send(&registration.token, message).await
    }

    /// Sends `message` to each of `registrations`, one after another, and
    /// answers the dead ones (the server should forget them). A failure is
    /// logged and doesn't stop the rest.
    pub async fn send_all<'a>(
        &self,
        registrations: impl IntoIterator<Item = &'a Registration>,
        message: &Message,
    ) -> Vec<Registration> {
        let mut gone = Vec::new();
        for registration in registrations {
            match self.send(registration, message).await {
                Ok(Outcome::Delivered) => {}
                Ok(Outcome::Gone) => gone.push(registration.clone()),
                Err(e) => log::warn!(
                    "push to a {} registration failed: {e}",
                    registration.provider
                ),
            }
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Mutex};

    use async_trait::async_trait;

    use super::{Backend, Error, Message, Outcome, Push, Registration};

    struct Recorder {
        sent: Mutex<Vec<(String, Message)>>,
    }

    #[async_trait]
    impl Backend for Recorder {
        fn provider(&self) -> &'static str {
            "test"
        }

        async fn send(&self, token: &str, message: &Message) -> Result<Outcome, Error> {
            self.sent
                .lock()
                .unwrap()
                .push((token.to_owned(), message.clone()));
            Ok(if token == "dead" {
                Outcome::Gone
            } else {
                Outcome::Delivered
            })
        }
    }

    fn registration(provider: &str, token: &str) -> Registration {
        Registration {
            provider: provider.to_owned(),
            token: token.to_owned(),
        }
    }

    #[test]
    fn a_messages_fields_travel_in_its_data_over_keys_named_like_them() {
        let message = Message {
            title: Some("Your turn".to_owned()),
            page: Some("/games/42".to_owned()),
            data: BTreeMap::from([
                ("title".to_owned(), "ignored".to_owned()),
                ("game".to_owned(), "42".to_owned()),
            ]),
            ..Message::default()
        };
        let data = message.to_data();
        assert_eq!(data["title"], "Your turn");
        assert_eq!(data["page"], "/games/42");
        assert_eq!(data["game"], "42");
        assert!(!data.contains_key("body"));
    }

    #[switchy_async::test]
    async fn sends_go_to_the_backend_for_the_registrations_provider() {
        let push = Push::new().with_backend(Recorder {
            sent: Mutex::new(Vec::new()),
        });
        assert!(push.supports("test"));
        let message = Message {
            title: Some("Hi".to_owned()),
            ..Message::default()
        };
        assert_eq!(
            push.send(&registration("test", "a"), &message)
                .await
                .unwrap(),
            Outcome::Delivered
        );
        assert!(matches!(
            push.send(&registration("other", "a"), &message).await,
            Err(Error::UnknownProvider(provider)) if provider == "other"
        ));

        let gone = push
            .send_all(
                &[
                    registration("test", "a"),
                    registration("test", "dead"),
                    registration("other", "b"),
                ],
                &message,
            )
            .await;
        assert_eq!(gone, vec![registration("test", "dead")]);
    }
}
