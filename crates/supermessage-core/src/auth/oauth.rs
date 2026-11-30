//! OAuth 2.0 sign-in (MSC3861): the second [`AuthProvider`].
//!
//! The homeserver is the authorization server. This client discovers it
//! (MSC2965, `auth_metadata`), registers itself dynamically (MSC2966), sends
//! the person to the server's authorization page with a code challenge
//! (MSC2964, authorization code + PKCE), and exchanges the code it gets back
//! on the redirect for an access token and a refresh token. Whatever the
//! server does behind its authorization page — a password form, an upstream
//! identity provider — is the server's business, and nothing here knows or
//! names it. The same code signs in to any homeserver that advertises OAuth.
//!
//! Password sign-in stays beside it ([`super::password::PasswordAuth`]); this
//! is offered only when the homeserver advertises it ([`login_options`]).
//!
//! What a host does: ask [`login_options`]; to sign in, open the URL
//! `Session::oauth_start` returns in the platform's browser session, and hand
//! the URL the browser was redirected to back to `Session::oauth_finish`.
//! Redirect URIs are per platform ([`redirect_uri`]), and the homeserver must
//! allow them for dynamic registration.
//!
//! Tokens: the client is built with refresh handling
//! (`ClientBuilder::handle_refresh_tokens`), so a request answered
//! `M_UNKNOWN_TOKEN` is refreshed and retried by the SDK. Every refresh is
//! written back to the secret store by the session callbacks
//! [`prepare`] installs, under the SDK's cross-process refresh lock: on iOS
//! the notification extension restores the same session from the same
//! keychain, and a refresh token one process already spent is, to the
//! server, a replay that removes the device. The lock makes the second
//! process reload the tokens the first wrote instead.

use std::sync::Arc;

use async_trait::async_trait;
use matrix_sdk::authentication::oauth::registration::{
    ApplicationType, ClientMetadata, Localized, OAuthGrantType,
};
use matrix_sdk::authentication::oauth::{ClientId, OAuthSession, UserSession};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::store::RoomLoadSettings;
use matrix_sdk::{AuthApi, Client, SessionChange, SessionTokens};
use serde::{Deserialize, Serialize};
use url::Url;

use super::AuthProvider;
use crate::error::{CoreError, CoreResult};
use crate::secrets::{SecretStore, KEY_OAUTH_SESSION, KEY_STORE_PASSPHRASE};

/// The client's home page, sent at registration (`client_uri`). The
/// homeserver may show it on its consent page. It is this app's own site.
pub const CLIENT_URI: &str = "https://supermessage.dev";

/// The name sent at registration (`client_name`).
pub const CLIENT_NAME: &str = "SuperMessage";

/// iOS: a private-use scheme (RFC 8252 §7.1), the app's bundle id, which
/// `ASWebAuthenticationSession` captures without the scheme being
/// registered anywhere else.
pub const IOS_REDIRECT_URI: &str = "dev.supermessage.ios:/oauth/callback";

/// Android: a private-use scheme, the application id, caught by an intent
/// filter on the activity that started the Custom Tab.
pub const ANDROID_REDIRECT_URI: &str = "dev.supermessage:/oauth/callback";

/// The native redirect URI for the platform this core was built for.
///
/// `None` on desktop, whose redirect is a loopback address with a port
/// chosen per sign-in (RFC 8252 §7.3), so the host supplies it.
pub fn redirect_uri() -> Option<&'static str> {
    if cfg!(target_os = "ios") {
        Some(IOS_REDIRECT_URI)
    } else if cfg!(target_os = "android") {
        Some(ANDROID_REDIRECT_URI)
    } else {
        None
    }
}

/// The scheme of a redirect URI, which is what a platform's web
/// authentication session waits for: `dev.supermessage.ios` for
/// [`IOS_REDIRECT_URI`].
pub fn callback_scheme(redirect_uri: &str) -> &str {
    redirect_uri.split(':').next().unwrap_or(redirect_uri)
}

/// How a homeserver lets people sign in, as the sign-in screen offers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginOptions {
    /// Always true: password sign-in is offered on every homeserver, and the
    /// homeserver says whether it accepts it.
    pub password: bool,
    /// The homeserver advertises an OAuth 2.0 authorization server this
    /// client can register with dynamically.
    pub oauth: bool,
}

/// Asks the homeserver behind `client` how it lets people sign in.
///
/// OAuth is offered only when the server publishes its authorization server
/// metadata and that metadata has a registration endpoint: this app has no
/// client id registered anywhere in advance, so without dynamic registration
/// it cannot sign in. Any failure to discover, including an unreachable
/// server, offers password alone; the password attempt then reports what is
/// actually wrong.
pub async fn login_options(client: &Client) -> LoginOptions {
    let oauth = match client.oauth().server_metadata().await {
        Ok(metadata) => metadata.registration_endpoint.is_some(),
        Err(error) => {
            tracing::debug!(%error, "no OAuth 2.0 authorization server; offering password only");
            false
        }
    };
    LoginOptions {
        password: true,
        oauth,
    }
}

/// The metadata this client registers with (MSC2966): a native application
/// using the authorization code grant to `redirect_uri`. The SDK adds the
/// refresh-token grant and `token_endpoint_auth_method = none` (a public
/// client).
///
/// A loopback redirect is registered without its port (RFC 8252 §7.3,
/// MSC2966): the server matches it whatever port the sign-in then listens
/// on, and tuwunel refuses to register one that names a port.
pub fn client_metadata(redirect_uri: &Url) -> CoreResult<Raw<ClientMetadata>> {
    let client_uri = Url::parse(CLIENT_URI).map_err(|e| CoreError::Protocol(e.to_string()))?;
    let mut registered = redirect_uri.clone();
    if is_loopback(&registered) {
        let _ = registered.set_port(None);
    }
    let mut metadata = ClientMetadata::new(
        ApplicationType::Native,
        vec![OAuthGrantType::AuthorizationCode {
            redirect_uris: vec![registered],
        }],
        Localized::new(client_uri, None),
    );
    metadata.client_name = Some(Localized::new(CLIENT_NAME.to_owned(), None));
    Raw::new(&metadata).map_err(|e| CoreError::Protocol(e.to_string()))
}

/// An `http` redirect to this device's own loopback interface.
fn is_loopback(uri: &Url) -> bool {
    uri.scheme() == "http"
        && match uri.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            Some(url::Host::Domain(name)) => name == "localhost",
            None => false,
        }
}

/// What is kept in the secret store under [`KEY_OAUTH_SESSION`]: the client
/// id this app registered with, and the user session (user id, device id,
/// access and refresh tokens). The SDK's `OAuthSession` is not serialisable
/// itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSession {
    client_id: String,
    #[serde(flatten)]
    user: UserSession,
}

impl StoredSession {
    fn from_client(client: &Client) -> CoreResult<Self> {
        let session = client
            .oauth()
            .full_session()
            .ok_or_else(|| CoreError::Auth("no active OAuth session to persist".into()))?;
        Ok(Self {
            client_id: session.client_id.as_str().to_owned(),
            user: session.user,
        })
    }

    fn load(store: &dyn SecretStore) -> CoreResult<Option<Self>> {
        let Some(json) = store.get(KEY_OAUTH_SESSION)? else {
            return Ok(None);
        };
        serde_json::from_str(&json)
            .map(Some)
            .map_err(|e| CoreError::Store(format!("corrupt stored OAuth session: {e}")))
    }

    fn save(&self, store: &dyn SecretStore) -> CoreResult<()> {
        let json = serde_json::to_string(self)
            .map_err(|e| CoreError::Store(format!("failed to serialize OAuth session: {e}")))?;
        store.set(KEY_OAUTH_SESSION, &json)
    }

    fn into_sdk(self) -> OAuthSession {
        OAuthSession {
            client_id: ClientId::new(self.client_id),
            user: self.user,
        }
    }
}

/// Whether `store` holds an OAuth session, which is what decides the
/// provider a restore goes through. A password session is under a different
/// key, so one stored before this provider existed restores as it always did.
pub fn has_stored_session(store: &dyn SecretStore) -> CoreResult<bool> {
    Ok(store.get(KEY_OAUTH_SESSION)?.is_some())
}

/// Whether `client` is signed in through OAuth.
pub fn is_oauth(client: &Client) -> bool {
    matches!(client.auth_api(), Some(AuthApi::OAuth(_)))
}

/// Readies a freshly built client for an OAuth session, before it signs in
/// or restores: takes part in the cross-process refresh lock under
/// `process`, and keeps the stored session in step with every refresh.
///
/// The save callback runs inside the refresh, with the lock held, so the
/// other process can never read tokens older than the ones the server now
/// expects. The reload callback is what the SDK calls when it finds the
/// other process refreshed first: the tokens in the store are the current
/// ones.
pub async fn prepare(
    client: &Client,
    store: Arc<dyn SecretStore>,
    process: &str,
) -> CoreResult<()> {
    client
        .oauth()
        .enable_cross_process_refresh_lock(process.to_owned())
        .await
        .map_err(|e| CoreError::Auth(e.to_string()))?;

    let reload_store = Arc::clone(&store);
    let save_store = store;
    client
        .set_session_callbacks(
            Box::new(move |_client| {
                StoredSession::load(reload_store.as_ref())?
                    .map(|stored| stored.user.tokens)
                    .ok_or_else(|| CoreError::Store("no stored OAuth session to reload".into()))
                    .map_err(CallbackError::from)
            }),
            Box::new(move |client| {
                StoredSession::from_client(&client)
                    .and_then(|stored| stored.save(save_store.as_ref()))
                    .map_err(CallbackError::from)
            }),
        )
        .map_err(|e| CoreError::Auth(e.to_string()))
}

/// What a session callback may fail with, as the SDK takes it.
type CallbackError = Box<dyn std::error::Error + Send + Sync>;

/// The tokens currently stored, for a test or a host that needs to know a
/// refresh was written.
pub fn stored_tokens(store: &dyn SecretStore) -> CoreResult<Option<SessionTokens>> {
    Ok(StoredSession::load(store)?.map(|stored| stored.user.tokens))
}

/// What a failed `finish_login` tells the person: the server refused (they
/// declined, or the code is stale or replayed) is [`CoreError::Auth`], the
/// server unreachable is [`CoreError::Network`], and a store on this device
/// that would not open is [`CoreError::Store`].
pub fn map_finish_error(err: matrix_sdk::Error) -> CoreError {
    match err {
        matrix_sdk::Error::OAuth(_) => CoreError::Auth(err.to_string()),
        matrix_sdk::Error::Http(_) => CoreError::Network(err.to_string()),
        _ => CoreError::Store(err.to_string()),
    }
}

/// The homeserver has ended an OAuth session and refreshing could not bring
/// it back. Until the person signs in again, the client, its stores and
/// whatever the host shows stay as they are; only talking to the homeserver
/// has stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reauth {
    /// Whether signing in again can take this device back
    /// ([`device_survives`]): its keys, its verification and the history it
    /// can decrypt. When false, signing in again makes a new device.
    pub keeps_device: bool,
}

/// How signing in again ended (`Session::oauth_reauth_finish_and_start`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ReauthOutcome {
    /// Signed back in on the same device. Its keys and history are as they
    /// were, and nothing else is asked.
    KeptDevice,
    /// The homeserver had removed this device, so this is a new one, with a
    /// store of its own. Earlier encrypted messages need the recovery key
    /// on it, as on any new device.
    NewDevice,
    /// The homeserver let the device sign in again but no longer had its
    /// keys: it had been removed after all, and the sign-in made an empty
    /// device under the old name. That sign-in has been revoked; one more
    /// makes a new device ([`Reauth::keeps_device`] is now false).
    DeviceRemoved,
}

/// Whether the device behind `client`'s refused session still exists on the
/// homeserver, so that signing in again can take it back.
///
/// Asked with the access token the server refused, as it stands now, and
/// without refreshing it: the refresh token has just been refused, and
/// presenting it again would only be a reuse. The answer is the
/// specification's own: `M_UNKNOWN_TOKEN` with `soft_logout: true` says the
/// device and its keys remain and may sign in again; without it, the device
/// is gone.
///
/// It is asked *after* the refused refresh because the refusal can be what
/// removed the device. tuwunel 2.1.0 answers an access token that merely
/// expired with `soft_logout: true` (`api/router/auth/dispatch.rs`), then
/// removes the device when the refresh token presented next had been spent
/// already (`reuse_revoke`) or expired under `hard_logout`
/// (`service/users/device.rs`). The 401 the SDK reports with
/// `SessionChange::UnknownToken` is the earlier one, from before that.
///
/// When it cannot tell (no network, an answer it does not recognise, the
/// token accepted again because another process signed back in), it says
/// the device survives: keeping the device is then tried, and
/// [`device_keys_on_server`] catches a device that was gone after all.
pub async fn device_survives(client: &Client) -> bool {
    let Some(token) = client.access_token() else {
        return false;
    };
    let Ok(url) = client.homeserver().join("_matrix/client/v3/account/whoami") else {
        return true;
    };
    let response = match client
        .http_client()
        .get(url)
        .bearer_auth(token)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            tracing::debug!(%error, "could not ask whether this device survives; trying to keep it");
            return true;
        }
    };
    if response.status().is_success() {
        return true;
    }
    let body = response.bytes().await.unwrap_or_default();
    let answer: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    if answer["errcode"] != "M_UNKNOWN_TOKEN" {
        return true;
    }
    answer["soft_logout"].as_bool().unwrap_or(false)
}

/// Whether the homeserver holds this device's identity keys: `Some(true)`
/// when it lists `client`'s device with the ed25519 key this store holds,
/// `Some(false)` when it does not, `None` when it could not be asked.
///
/// After signing in again on the same device id, this is what tells a device
/// that was kept from one that was removed and made again empty: a homeserver
/// makes the device a sign-in names whether or not it existed (tuwunel 2.1.0
/// `create_device`), and only one that kept it still has its keys. This
/// store's keys were uploaded once and are never uploaded again, so an empty
/// device under the old id would never be readable by anyone.
pub async fn device_keys_on_server(client: &Client) -> Option<bool> {
    use matrix_sdk::ruma::api::client::keys::get_keys;
    use matrix_sdk::ruma::{DeviceKeyAlgorithm, DeviceKeyId};

    let (Some(user_id), Some(device_id)) = (client.user_id(), client.device_id()) else {
        return Some(false);
    };
    let ours = client.encryption().ed25519_key().await?;
    let mut request = get_keys::v3::Request::new();
    request
        .device_keys
        .insert(user_id.to_owned(), vec![device_id.to_owned()]);
    let response = match client.send(request).await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%error, "could not ask the homeserver for this device's keys");
            return None;
        }
    };
    let Some(listed) = response
        .device_keys
        .get(user_id)
        .and_then(|devices| devices.get(device_id))
    else {
        return Some(false);
    };
    let Ok(keys) = listed.deserialize() else {
        return Some(false);
    };
    let key_id = DeviceKeyId::from_parts(DeviceKeyAlgorithm::Ed25519, device_id);
    Some(keys.keys.get(&key_id).is_some_and(|key| *key == ours))
}

/// Watches `client` for the homeserver ending its session, records it in
/// `reauth`, and tells the host once, as the connection's `signed_out`
/// state.
///
/// An access token the server no longer accepts is refreshed by the SDK
/// first (the client is built with `handle_refresh_tokens`). This hears only
/// what refreshing could not fix: a refresh token the server refused, or a
/// device signed out elsewhere. A refresh that failed for want of a network
/// says nothing here, because the session is still good.
///
/// Nothing is signed out or deleted: the host asks the person to sign in
/// again, and the session's stores wait for that. Whether that sign-in can
/// keep this device is asked first ([`device_survives`]).
pub fn spawn_expiry_watch(
    client: &Client,
    sink: Arc<dyn crate::event::EventSink>,
    reauth: Arc<std::sync::Mutex<Option<Reauth>>>,
) -> tokio::task::JoinHandle<()> {
    use tokio::sync::broadcast::error::RecvError;

    let mut changes = client.subscribe_to_session_changes();
    let client = client.clone();
    tokio::spawn(async move {
        loop {
            match changes.recv().await {
                Ok(SessionChange::UnknownToken(_)) => {
                    let keeps_device = device_survives(&client).await;
                    *reauth.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(Reauth { keeps_device });
                    sink.emit(crate::event::CoreEvent::Connection(
                        crate::sync::ConnectionPayload::signed_out(keeps_device),
                    ));
                    break;
                }
                Ok(SessionChange::TokensRefreshed) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    })
}

/// What a failed sign-in again tells the person. As [`map_finish_error`],
/// except that signing in as someone else is said as such: the session
/// waiting is one person's, and another's cannot take it over.
pub fn map_reauth_error(err: matrix_sdk::Error, user_id: &str) -> CoreError {
    use matrix_sdk::authentication::oauth::OAuthError;
    match &err {
        matrix_sdk::Error::OAuth(e) if matches!(**e, OAuthError::SessionMismatch) => {
            CoreError::Auth(format!("Sign in as {user_id} to continue."))
        }
        _ => map_finish_error(err),
    }
}

/// Whether `err` is a sign-in as someone other than the session waiting.
pub fn is_session_mismatch(err: &matrix_sdk::Error) -> bool {
    use matrix_sdk::authentication::oauth::OAuthError;
    matches!(err, matrix_sdk::Error::OAuth(e) if matches!(**e, OAuthError::SessionMismatch))
}

/// Signs in, restores and signs out with OAuth 2.0.
pub struct OAuthAuth;

#[async_trait]
impl AuthProvider for OAuthAuth {
    async fn restore(&self, client: &Client, store: &dyn SecretStore) -> CoreResult<bool> {
        let Some(stored) = StoredSession::load(store)? else {
            return Ok(false);
        };
        client
            .oauth()
            .restore_session(stored.into_sdk(), RoomLoadSettings::default())
            .await
            .map_err(|e| CoreError::Auth(e.to_string()))?;
        Ok(true)
    }

    async fn persist(&self, client: &Client, store: &dyn SecretStore) -> CoreResult<()> {
        StoredSession::from_client(client)?.save(store)
    }

    async fn logout(&self, client: &Client, store: &dyn SecretStore) -> CoreResult<()> {
        // Best-effort, as for password: revoking needs the server, and an
        // unreachable one must not leave the person signed in locally.
        if let Err(error) = client.oauth().logout().await {
            tracing::warn!(%error, "could not revoke the OAuth session on the server");
        }
        store.delete(KEY_OAUTH_SESSION)?;
        store.delete(KEY_STORE_PASSPHRASE)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemoryStore;
    use crate::tls;
    use matrix_sdk::test_utils::mocks::MatrixMockServer;

    #[tokio::test]
    async fn discovery_offers_oauth_when_the_server_advertises_it() {
        tls::install_ring_provider();
        let server = MatrixMockServer::new().await;
        server.oauth().mock_server_metadata().ok().mount().await;
        let client = server.client_builder().unlogged().build().await;

        let options = login_options(&client).await;

        assert_eq!(
            options,
            LoginOptions {
                password: true,
                oauth: true
            }
        );
    }

    #[tokio::test]
    async fn discovery_offers_password_alone_when_the_server_has_no_metadata() {
        tls::install_ring_provider();
        // Nothing mounted: `auth_metadata` answers 404, as on a homeserver
        // with no OAuth server configured.
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().unlogged().build().await;

        let options = login_options(&client).await;

        assert_eq!(
            options,
            LoginOptions {
                password: true,
                oauth: false
            }
        );
    }

    #[tokio::test]
    async fn discovery_offers_password_alone_without_dynamic_registration() {
        tls::install_ring_provider();
        let server = MatrixMockServer::new().await;
        server
            .oauth()
            .mock_server_metadata()
            .ok_without_registration()
            .mount()
            .await;
        let client = server.client_builder().unlogged().build().await;

        assert!(!login_options(&client).await.oauth);
    }

    #[test]
    fn the_registered_metadata_names_this_app_and_only_its_redirect() {
        let redirect = Url::parse(IOS_REDIRECT_URI).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(client_metadata(&redirect).unwrap().json().get()).unwrap();

        assert_eq!(json["application_type"], "native");
        // The URL type normalises the bare origin with a trailing slash.
        assert_eq!(json["client_uri"], format!("{CLIENT_URI}/"));
        assert_eq!(json["client_name"], CLIENT_NAME);
        assert_eq!(json["redirect_uris"], serde_json::json!([IOS_REDIRECT_URI]));
        assert_eq!(json["token_endpoint_auth_method"], "none");
        let grants = json["grant_types"].as_array().unwrap();
        assert!(grants.contains(&"authorization_code".into()));
        assert!(grants.contains(&"refresh_token".into()));
    }

    #[test]
    fn a_loopback_redirect_is_registered_without_its_port() {
        // tuwunel 2.1.0 (`src/api/oidc/registration.rs`,
        // `validate_redirect_uri`) registers native loopback `http` only with
        // no port, and its authorize endpoint (`redirect_uri_matches`) then
        // accepts any port with the same host and path. Measured too:
        // `http://127.0.0.1:47123/` is refused at registration and
        // `http://127.0.0.1/` accepted.
        let redirect = Url::parse("http://127.0.0.1:47123/").unwrap();
        let json: serde_json::Value =
            serde_json::from_str(client_metadata(&redirect).unwrap().json().get()).unwrap();
        assert_eq!(
            json["redirect_uris"],
            serde_json::json!(["http://127.0.0.1/"])
        );
        // A private-use scheme has no port to drop and is sent as it is.
        let native = Url::parse(ANDROID_REDIRECT_URI).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(client_metadata(&native).unwrap().json().get()).unwrap();
        assert_eq!(
            json["redirect_uris"],
            serde_json::json!([ANDROID_REDIRECT_URI])
        );
    }

    #[test]
    fn redirect_uris_are_private_use_schemes_under_the_client_uri() {
        // RFC 8252 §7.1 and MSC2966: a native app's private-use scheme is a
        // reversed domain name the client controls, here under `client_uri`.
        for uri in [IOS_REDIRECT_URI, ANDROID_REDIRECT_URI] {
            let parsed = Url::parse(uri).unwrap();
            assert!(parsed.scheme().starts_with("dev.supermessage"), "{uri}");
            assert!(parsed.host().is_none(), "{uri} must be hostless");
        }
        assert_eq!(callback_scheme(IOS_REDIRECT_URI), "dev.supermessage.ios");
        assert_eq!(callback_scheme(ANDROID_REDIRECT_URI), "dev.supermessage");
    }

    #[tokio::test]
    async fn an_oauth_session_round_trips_through_the_store_with_its_client_id() {
        use matrix_sdk::test_utils::client::mock_session_tokens_with_refresh;
        use matrix_sdk::test_utils::client::oauth::{mock_client_id, mock_session};

        tls::install_ring_provider();
        let server = MatrixMockServer::new().await;
        server.oauth().mock_server_metadata().ok().mount().await;
        let client = server.client_builder().unlogged().build().await;
        client
            .oauth()
            .restore_session(
                mock_session(mock_session_tokens_with_refresh()),
                RoomLoadSettings::default(),
            )
            .await
            .unwrap();
        let store = MemoryStore::default();

        OAuthAuth.persist(&client, &store).await.unwrap();
        assert!(has_stored_session(&store).unwrap());

        let fresh = server.client_builder().unlogged().build().await;
        assert!(OAuthAuth.restore(&fresh, &store).await.unwrap());

        assert!(is_oauth(&fresh));
        assert_eq!(fresh.oauth().client_id(), Some(&mock_client_id()));
        assert_eq!(fresh.session_meta(), client.session_meta());
        let tokens = fresh.session_tokens().unwrap();
        assert_eq!(
            tokens.access_token,
            mock_session_tokens_with_refresh().access_token
        );
        assert_eq!(
            tokens.refresh_token,
            mock_session_tokens_with_refresh().refresh_token
        );
    }

    #[tokio::test]
    async fn restore_reports_false_when_no_oauth_session_is_stored() {
        tls::install_ring_provider();
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().unlogged().build().await;
        let store = MemoryStore::default();
        // A password session is under its own key and is not this provider's.
        store.set(crate::secrets::KEY_SESSION, "{}").unwrap();

        assert!(!OAuthAuth.restore(&client, &store).await.unwrap());
        assert!(!has_stored_session(&store).unwrap());
    }

    #[tokio::test]
    async fn logout_clears_the_session_even_when_revocation_fails() {
        use matrix_sdk::test_utils::client::mock_session_tokens_with_refresh;
        use matrix_sdk::test_utils::client::oauth::mock_session;

        tls::install_ring_provider();
        // No metadata or revocation endpoint: the server call fails.
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().unlogged().build().await;
        client
            .oauth()
            .restore_session(
                mock_session(mock_session_tokens_with_refresh()),
                RoomLoadSettings::default(),
            )
            .await
            .unwrap();
        let store = MemoryStore::default();
        OAuthAuth.persist(&client, &store).await.unwrap();
        store.set(KEY_STORE_PASSPHRASE, "p").unwrap();

        OAuthAuth.logout(&client, &store).await.unwrap();

        assert!(store.get(KEY_OAUTH_SESSION).unwrap().is_none());
        assert!(store.get(KEY_STORE_PASSPHRASE).unwrap().is_none());
    }
}
