//! The seam between "a user is signed in" and how they proved it.
//!
//! Two providers sit behind it:
//!
//! - [`password::PasswordAuth`]: `m.login.password`. Offered on every
//!   homeserver, and how every session stored before OAuth existed was made.
//! - [`oauth::OAuthAuth`]: OAuth 2.0 (MSC3861), with the homeserver as the
//!   authorization server. Offered only when the homeserver advertises it
//!   ([`oauth::login_options`]).
//!
//! Signing in differs too much between the two to share a method — a
//! password is one call, OAuth is a browser round trip the host drives — so
//! each provider has its own. What they share is what happens after: a
//! session is persisted, restored on the next launch and signed out, and the
//! session layer does not need to know which one made it. A stored session's
//! key says which provider restores it, so a password session from an older
//! build restores exactly as before.

use async_trait::async_trait;
use matrix_sdk::Client;

use super::error::CoreResult;
use super::secrets::SecretStore;

pub mod oauth;
pub mod password;

/// How a user proves who they are to a homeserver, and how that proof is
/// kept around between app launches.
#[async_trait]
pub trait AuthProvider: Send + Sync {
    /// Restores a previously persisted session onto `client`.
    ///
    /// Returns `Ok(false)` when nothing was stored — the normal first-run
    /// path, not an error.
    async fn restore(&self, client: &Client, store: &dyn SecretStore) -> CoreResult<bool>;

    /// Persists `client`'s current session so a later [`Self::restore`] call
    /// can pick it up.
    async fn persist(&self, client: &Client, store: &dyn SecretStore) -> CoreResult<()>;

    /// Logs out and clears any locally stored session.
    ///
    /// Clears local state even if the server-side call fails: the user still
    /// expects to be logged out locally when the network is down.
    async fn logout(&self, client: &Client, store: &dyn SecretStore) -> CoreResult<()>;
}
