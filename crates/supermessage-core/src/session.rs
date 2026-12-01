//! Ownership seam for the logged-in Matrix account.
//!
//! One `matrix_sdk::Client` per account, owned here and never handed to the
//! webview. `Session` builds the client with an encrypted store (see
//! [`Session::build_client`]), drives login/restore/logout through the
//! [`AuthProvider`] trait, and hands out cheap clones of the client handle
//! to the rest of the core.
//!
//! **Session lifecycle transitions are serialized** through
//! [`Session::lifecycle`]: [`Session::login_and_start`],
//! [`Session::restore_and_start`] and [`Session::logout`] each hold that
//! mutex for their whole duration, and `restore_and_start` is a no-op when a
//! client already exists. Together those two rules are what make it
//! impossible for two `Client`s, two `SyncService`s or two room-list tasks
//! to be live at the same time — a second set would emit onto the same Tauri
//! events with its own `SeqCounter` restarting at 1, which the webview
//! cannot tell apart from a corrupted stream.

use std::path::PathBuf;
use std::sync::Arc;

use matrix_sdk::cross_process_lock::CrossProcessLockConfig;
use matrix_sdk::{
    encryption::{BackupDownloadStrategy, EncryptionSettings},
    ruma::{
        api::client::room::create_room::v3::{Request as CreateRoomRequest, RoomPreset},
        events::{room::encryption::RoomEncryptionEventContent, InitialStateEvent},
        DeviceId, EventId, OwnedUserId, RoomId, RoomOrAliasId, UserId,
    },
    Client,
};
use tokio::sync::{Mutex, RwLock};

use super::attachments;
use super::auth::oauth::{self, LoginOptions, OAuthAuth, Reauth, ReauthOutcome};
use super::auth::password::PasswordAuth;
use super::auth::AuthProvider;
use super::dto::RoomRow;
use super::error::{CoreError, CoreResult};
use super::event::{EventSink, FilePicker};
use super::live;
use super::media;
use super::recovery;
use super::room_info::{self, RoomInfoDto};
use super::rooms::{self, RoomListHandle, SpaceSelection};
use super::safety;
use super::search::{self, SearchResultDto};
use super::secrets::{
    generate_passphrase, SecretStore, KEY_HOMESERVER_URL, KEY_LIVE_ACTIVITY, KEY_OAUTH_SESSION,
    KEY_PUSHER, KEY_SESSION, KEY_STORE_DIR, KEY_STORE_PASSPHRASE,
};
use super::send_recovery;
use super::spaces::{self, SpaceSummary};
use super::sync::{self, SyncHandle};
use super::timeline::FocusedTimeline;
use super::tls;
use super::turn_watch::{self, TurnSink};
use super::turns::{TurnBook, TurnSnapshot};

/// What a call to the hub's Live Activity token endpoint does.
#[derive(Clone, Copy)]
enum TokenVerb {
    Register,
    Delete,
}

/// An OAuth sign-in waiting for the browser to come back.
struct PendingOAuth {
    client: Client,
    homeserver: String,
    state: matrix_sdk::authentication::oauth::CsrfToken,
    mode: PendingMode,
}

/// What an OAuth sign-in under way is for.
enum PendingMode {
    /// A first sign-in ([`Session::oauth_start`]): `client` is new.
    SignIn,
    /// Signing the active session in again on its own device
    /// ([`Session::oauth_reauth_start`]): `client` is the active client,
    /// stores and all.
    SameDevice,
    /// Signing in again as a new device, because the homeserver removed the
    /// old one: `client` is new, over a store of its own at `store_dir`
    /// under the data directory, which replaces the old store only once the
    /// sign-in is done. `user_id` is whose session is waiting.
    NewDevice {
        store_dir: String,
        user_id: OwnedUserId,
    },
}

/// The default store directory under the data directory, and the prefix of
/// a new device's (`store-<device id>`, see [`PendingMode::NewDevice`]).
const STORE_DIR: &str = "store";

/// Whether `name` is a store directory this session made: `store`, or
/// `store-` followed by a device id. What is read back from the secret store
/// is checked against it, so nothing there can point the stores elsewhere.
fn is_store_dir_name(name: &str) -> bool {
    name == STORE_DIR
        || name
            .strip_prefix("store-")
            .is_some_and(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// Removes a directory and everything in it, tolerating its absence.
fn remove_dir(path: &std::path::Path) -> CoreResult<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CoreError::Store(e.to_string())),
    }
}

/// Holds the active account's client, if any.
///
/// Registered as Tauri managed state so commands can reach it.
pub struct Session {
    data_dir: PathBuf,
    // Shared, not owned outright: an OAuth client's session callbacks
    // (`auth::oauth::prepare`) write every refreshed token back into it from
    // inside the SDK.
    store: Arc<dyn SecretStore>,
    password: PasswordAuth,
    oauth: OAuthAuth,
    client: RwLock<Option<Client>>,
    // An OAuth sign-in between [`Session::oauth_start`] and
    // [`Session::oauth_finish_and_start`]: the client that registered and
    // holds the PKCE verifier, waiting for the browser to come back.
    pending_oauth: Mutex<Option<PendingOAuth>>,
    // Watches an OAuth session for the homeserver ending it
    // (`auth::oauth::spawn_expiry_watch`). Written like `ignore_watch`.
    session_watch: RwLock<Option<tokio::task::JoinHandle<()>>>,
    // Set by that watch when the homeserver refused the session; cleared
    // when the person signs in again, signs out, or another session
    // replaces this one. A std mutex: it is held for a copy, never across
    // an await, and the watch writes it from its own task.
    reauth: Arc<std::sync::Mutex<Option<Reauth>>>,
    // Owns the running `SyncService` (see sync.rs's doc comment on
    // `SyncHandle` for why: a `SyncHandle` nobody stores stops sync the
    // moment it's dropped). `start_sync`/`stop_sync` are the only writers.
    sync: RwLock<Option<SyncHandle>>,
    // Owns the room-list streaming task (see rooms.rs's doc comment on
    // `RoomListHandle` for why it must be replaced-and-stopped, never just
    // dropped-by-overwrite). `start_room_list`/`stop_room_list` are the only
    // writers.
    rooms: RwLock<Option<RoomListHandle>>,
    // The focused room's timeline subscription. Also handed to Tauri as
    // managed state (see `Session::focused_timeline`), but owned here so
    // that `logout` can tear it down: the timeline task holds
    // `Arc<Timeline>` -> `Room` -> `Client`, which keeps the store's SQLite
    // files open, and `logout` deletes those files.
    focused: Arc<FocusedTimeline>,
    // Files the reader has picked or dropped but not yet sent. Also handed
    // to Tauri as managed state (see `Session::staged_attachments`), and
    // owned here for the same reason `focused` is: `logout` has to clear it.
    // A staging token is a path this process is holding on behalf of an
    // account; outliving that account it becomes a path held on behalf of
    // whoever logs in next.
    staged: Arc<attachments::StagedAttachments>,
    // Streams the ignore (block) list to the host — see
    // `safety::spawn_ignore_watch`. Owned here for the same reason `rooms` is:
    // the task holds a `Client`, so `logout` must stop it before wiping the
    // store. `start_streams`/`stop_ignore_watch` are the only writers.
    ignore_watch: RwLock<Option<tokio::task::JoinHandle<()>>>,
    // One agent turn per room, for every room (`core::turns`). Session-owned:
    // it outlives the client, so login, restore and logout clear it, and the
    // book's generation shuts out a late event from the sign-in that ended.
    turns: Arc<TurnBook>,
    // The sweeper that ends turns past their time limit
    // (`turn_watch::spawn_sweeper`). Written like `ignore_watch`.
    turn_sweep: RwLock<Option<tokio::task::JoinHandle<()>>>,
    // Keeps a room's later messages going out after one fails
    // (`send_recovery::spawn_send_watch`). Written like `ignore_watch`, and
    // stopped before the store is wiped for the same reason: it holds a
    // `Client`.
    send_watch: RwLock<Option<tokio::task::JoinHandle<()>>>,
    // Serializes whole session transitions (login, restore, logout) against
    // each other — see this module's doc comment.
    lifecycle: Mutex<()>,
    // Which process this is, as the SDK's cross-process store lock names its
    // holder — see [`Session::for_process`].
    process: String,
    // Whether [`Session::suspend`] closed the client's stores and nothing
    // has reopened them since. Read and written only under `lifecycle`.
    stores_closed: std::sync::atomic::AtomicBool,
}

/// The lock holder the app's own process uses.
pub const MAIN_PROCESS: &str = "main";

/// The lock holder the iOS Notification Service Extension uses.
pub const NSE_PROCESS: &str = "nse";

impl Session {
    pub fn new(data_dir: PathBuf, store: Box<dyn SecretStore>) -> Self {
        Self::for_process(data_dir, store, MAIN_PROCESS)
    }

    /// A session in a process that shares its stores with another.
    ///
    /// On iOS the app and its Notification Service Extension open the same
    /// SQLite stores, and both write to the crypto store — a notification is
    /// decrypted by ratcheting a session the app also holds. Unsynchronised,
    /// one process's in-memory copy goes stale under the other's write and
    /// the next decryption fails. The SDK's cross-process lock prevents that,
    /// and `process` is the name this one holds it under: [`MAIN_PROCESS`]
    /// for the app, [`NSE_PROCESS`] for the extension. Two processes must
    /// never share a name — the lock would think it already held.
    pub fn for_process(data_dir: PathBuf, store: Box<dyn SecretStore>, process: &str) -> Self {
        Self {
            data_dir,
            store: Arc::from(store),
            password: PasswordAuth,
            oauth: OAuthAuth,
            client: RwLock::new(None),
            pending_oauth: Mutex::new(None),
            session_watch: RwLock::new(None),
            reauth: Arc::new(std::sync::Mutex::new(None)),
            sync: RwLock::new(None),
            rooms: RwLock::new(None),
            focused: Arc::new(FocusedTimeline::default()),
            staged: Arc::new(attachments::StagedAttachments::default()),
            ignore_watch: RwLock::new(None),
            turns: Arc::new(TurnBook::default()),
            turn_sweep: RwLock::new(None),
            send_watch: RwLock::new(None),
            lifecycle: Mutex::new(()),
            process: process.to_string(),
            stores_closed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The name this process holds the cross-process store lock under.
    pub fn process(&self) -> &str {
        &self.process
    }

    /// The focused-room timeline this session owns, for registration as
    /// Tauri managed state alongside the session itself.
    ///
    /// `FocusedTimeline` has to be reachable from the command layer (the
    /// timeline commands operate on it directly) *and* from `logout` (which
    /// must tear it down before wiping the store on disk). Handing out an
    /// `Arc` clone of the one the session owns is what keeps those two views
    /// of it the same object — registering an independent
    /// `FocusedTimeline::default()` as managed state would leave `logout`
    /// clearing a timeline nothing else ever uses.
    pub fn focused_timeline(&self) -> Arc<FocusedTimeline> {
        Arc::clone(&self.focused)
    }

    /// The staged-attachment map this session owns, for registration as
    /// Tauri managed state alongside the session itself.
    ///
    /// Same shape, and same reason, as [`Self::focused_timeline`]: the
    /// attachment commands reach it directly, and [`Self::logout`] must be
    /// able to clear it. Registering an independent
    /// `StagedAttachments::default()` as managed state would leave logout
    /// clearing a map nothing else ever touches, which is the failure mode
    /// worth naming here because it would be *silent* — the commands would
    /// work perfectly and the staged paths would simply survive the logout.
    pub fn staged_attachments(&self) -> Arc<attachments::StagedAttachments> {
        Arc::clone(&self.staged)
    }

    /// Logs in fresh with a username and password, building a new client
    /// backed by an encrypted store and persisting the resulting session.
    pub async fn login(&self, homeserver: &str, username: &str, password: &str) -> CoreResult<()> {
        // A new sign-in starts with no room sent in: a send still in flight
        // when the last account signed out could have noted its room after
        // `logout` cleared the set.
        self.focused.clear_sent();
        self.focused.clear_hidden_events();
        // And no turn from the last one.
        self.turns.clear();
        self.set_reauth(None);
        let client = self.build_client(homeserver, false).await?;
        self.password.login(&client, username, password).await?;
        self.enable_crypto_lock(&client).await;
        self.password.persist(&client, self.store.as_ref()).await?;
        // An OAuth session left from an earlier sign-in would otherwise win
        // the next restore (see `restore`).
        self.store.delete(KEY_OAUTH_SESSION)?;
        // The persisted session carries only auth tokens and device
        // identity, never the homeserver — a later `restore` needs this to
        // rebuild an identical client without asking the user again.
        self.store.set(KEY_HOMESERVER_URL, homeserver)?;
        *self.client.write().await = Some(client);
        self.set_stores_closed(false);
        Ok(())
    }

    /// Attempts to restore a previously persisted session, rebuilding the
    /// client against the same homeserver and encrypted store used at login.
    ///
    /// Returns `Ok(false)` when there is nothing to restore — the normal
    /// first-run path, not an error.
    pub async fn restore(&self) -> CoreResult<bool> {
        // As in `login`: a restored session starts with no room sent in.
        self.focused.clear_sent();
        self.focused.clear_hidden_events();
        self.turns.clear();
        // A session the homeserver refused is refused again on its first
        // request, and the watch says so then.
        self.set_reauth(None);
        let Some(homeserver) = self.store.get(KEY_HOMESERVER_URL)? else {
            return Ok(false);
        };

        // Which provider made the stored session decides how it comes back.
        // A password session stored before OAuth existed has no OAuth key,
        // so it restores exactly as it always did.
        let is_oauth = oauth::has_stored_session(self.store.as_ref())?;
        let client = self.build_client(&homeserver, is_oauth).await?;

        let restored = if is_oauth {
            oauth::prepare(&client, Arc::clone(&self.store), &self.process).await?;
            self.oauth.restore(&client, self.store.as_ref()).await?
        } else {
            self.password.restore(&client, self.store.as_ref()).await?
        };
        if !restored {
            return Ok(false);
        }
        self.enable_crypto_lock(&client).await;

        *self.client.write().await = Some(client);
        self.set_stores_closed(false);
        Ok(true)
    }

    /// Takes part in the crypto store's cross-process lock under this
    /// process's name.
    ///
    /// The client is *built* multi-process ([`Self::build_client`]), which is
    /// what the SDK's own syncs consult. This is the other half: a client
    /// that only sends — the app answering a notification with no sync, the
    /// extension before its notification client runs — writes the crypto
    /// store too (an encrypted send ratchets the outbound session), and
    /// without the lock enabled on it those writes would not coordinate with
    /// the other process's. Needs the OLM machine, which exists only once a
    /// session is logged in or restored, hence here and not at build.
    ///
    /// Not fatal: a client without it still works in a single process, which
    /// is every platform but iOS. Logged, because on iOS it matters.
    async fn enable_crypto_lock(&self, client: &Client) {
        if let Err(e) = client
            .encryption()
            .enable_cross_process_store_lock(self.process.clone())
            .await
        {
            tracing::warn!(error = %e, process = %self.process, "the crypto store lock is not enabled");
        }
    }

    /// Logs out and drops the active client, if any. Clears local state even
    /// if the server-side call fails, so the user is never stuck "logged in"
    /// with no way back out.
    ///
    /// Also wipes the encrypted store directory (per the M0 plan: `logout`
    /// clears "session, secrets and stores"). `PasswordAuth::logout` deletes
    /// the store passphrase, so leaving the old encrypted store on disk
    /// would make it unopenable by any later `login` (which generates a
    /// fresh passphrase) — and leaving message history, room state and
    /// crypto keys decryptable-if-you-can-reach-the-keyring on disk after
    /// logout is not acceptable for a chat client regardless.
    pub async fn logout(&self) -> CoreResult<()> {
        let _lifecycle = self.lifecycle.lock().await;
        // Tear every background consumer of the client down first, and
        // *wait* for each task to actually finish, not merely ask it to.
        // Otherwise those loops keep running against a client we're about
        // to drop, and — the reason this must complete before
        // `remove_store()` below — each of them transitively holds the
        // `Client`, so each keeps the store's SQLite files open. On POSIX an
        // unlink of an open file succeeds anyway; on Windows
        // `remove_dir_all` fails, and it would fail *after*
        // `PasswordAuth::logout` has already deleted the store passphrase,
        // leaving an encrypted store no future passphrase can ever open and
        // every subsequent login failing permanently.
        //
        // Order is dependency order: the focused timeline hangs off a
        // `Room`, the room list off the sync service's `RoomListService`,
        // and the sync service off the client.
        // Before anything else, and unconditionally: a staged file is a path
        // this process is holding for an account that is about to stop
        // existing. Nothing here can fail, so it needs no rollback and can
        // safely precede the parts that can.
        self.staged.clear();
        // Likewise "sent this session": it belongs to the account signing
        // out, and must go on every path, including a logout with no client.
        self.focused.clear_sent();
        self.focused.clear_hidden_events();
        // Every room's turn belongs to the account signing out; the book is
        // session-owned, so it survives the client and must be cleared here.
        self.turns.clear();
        self.set_reauth(None);
        self.pending_oauth.lock().await.take();
        self.focused.clear_and_join().await;
        self.stop_session_watch().await;
        self.stop_ignore_watch().await;
        self.stop_turn_sweep().await;
        self.stop_send_watch().await;
        self.stop_room_list().await;
        self.stop_sync().await;
        // Clone the handle (cheap — `Client` is internally reference
        // counted) and drop the read lock before the network call below, so
        // a concurrent `client()`/`require_client()` is never blocked on it.
        let active = self.client().await;
        if let Some(active) = &active {
            // Before the token goes: removing a pusher is an authenticated
            // call. A homeserver usually drops a logged-out device's pushers
            // itself, but that is not in the spec, and one that does not
            // would push this account's messages to a phone signed out of it.
            self.remove_pusher(active).await;
            // The same for the Live Activity tokens: a hub still holding them
            // would go on pushing the fleet onto a signed-out Lock Screen.
            self.remove_live_activity_tokens(active).await;
            if oauth::is_oauth(active) {
                self.oauth.logout(active, self.store.as_ref()).await?;
            } else {
                self.password.logout(active, self.store.as_ref()).await?;
            }
        }
        // Both, whichever provider signed in: a session nobody can restore
        // any more is still a session on disk.
        self.store.delete(KEY_SESSION)?;
        self.store.delete(KEY_OAUTH_SESSION)?;
        self.store.delete(KEY_PUSHER)?;
        self.store.delete(KEY_LIVE_ACTIVITY)?;
        self.store.delete(KEY_HOMESERVER_URL)?;
        *self.client.write().await = None;
        self.set_stores_closed(false);
        // Drop our own strong reference before touching the store directory
        // on disk, so nothing here still has the SQLite files open.
        drop(active);
        self.remove_store()?;
        // After the directories, which `remove_store` finds without it.
        self.store.delete(KEY_STORE_DIR)?;
        Ok(())
    }

    /// Logs in and starts this session's streams, as one serialized
    /// transition — the whole of what the `login` command does.
    ///
    /// Holds [`Session::lifecycle`] throughout so it cannot interleave with
    /// a concurrent restore or logout; see this module's doc comment.
    pub async fn login_and_start(
        &self,
        homeserver: &str,
        username: &str,
        password: &str,
        sink: Arc<dyn EventSink>,
    ) -> CoreResult<()> {
        let _lifecycle = self.lifecycle.lock().await;
        self.login(homeserver, username, password).await?;
        self.start_or_roll_back(sink).await
    }

    // --- OAuth 2.0 sign-in ----------------------------------------------
    //
    // Two calls with the browser between them. `oauth_start` builds the
    // client, registers it with the homeserver and returns the authorization
    // URL; the host opens it in the platform's browser session and hands the
    // URL the browser was redirected to to `oauth_finish_and_start`. Nothing
    // here names an identity provider: the homeserver is the authorization
    // server, and whatever it puts behind its page is its own.

    /// How `homeserver` lets people sign in: password always, OAuth when it
    /// advertises an authorization server this app can register with.
    ///
    /// Asked with a client of its own that has no store, so asking touches
    /// nothing on disk.
    pub async fn login_options(&self, homeserver: &str) -> CoreResult<LoginOptions> {
        tls::install_ring_provider();
        let client = Client::builder()
            .homeserver_url(homeserver)
            .build()
            .await
            .map_err(|e| CoreError::Network(e.to_string()))?;
        Ok(oauth::login_options(&client).await)
    }

    /// Starts an OAuth sign-in to `homeserver`, returning the URL to open.
    ///
    /// `redirect_uri` is where the authorization server sends the browser
    /// back: the platform's own (`auth::oauth::redirect_uri`) or a loopback
    /// address on desktop. The client registers with it each time, so a
    /// loopback port that changes between attempts is fine. An earlier
    /// attempt that never finished is dropped.
    pub async fn oauth_start(&self, homeserver: &str, redirect_uri: &str) -> CoreResult<String> {
        let _lifecycle = self.lifecycle.lock().await;
        self.drop_pending_oauth().await;
        let redirect =
            url::Url::parse(redirect_uri).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let client = self.build_client(homeserver, true).await?;
        oauth::prepare(&client, Arc::clone(&self.store), &self.process).await?;
        let registration = oauth::client_metadata(&redirect)?;
        let data = client
            .oauth()
            .login(redirect, None, Some(registration.into()), None)
            .build()
            .await
            .map_err(|e| CoreError::Network(e.to_string()))?;
        *self.pending_oauth.lock().await = Some(PendingOAuth {
            client,
            homeserver: homeserver.to_owned(),
            state: data.state,
            mode: PendingMode::SignIn,
        });
        Ok(data.url.to_string())
    }

    /// Finishes the OAuth sign-in [`Self::oauth_start`] began, with the URL
    /// the browser was redirected to, and persists the session with its
    /// client id.
    ///
    /// Fails with [`CoreError::NotReady`] when no sign-in is under way, and
    /// with [`CoreError::Auth`] when the server refused (the person declined,
    /// or the code is stale); the attempt is over either way.
    pub async fn oauth_finish(&self, callback_url: &str) -> CoreResult<()> {
        let pending = self
            .pending_oauth
            .lock()
            .await
            .take()
            .ok_or(CoreError::NotReady)?;
        if !matches!(pending.mode, PendingMode::SignIn) {
            // A sign-in again finishes through `oauth_reauth_finish_and_start`.
            Self::discard_pending(&self.data_dir, pending).await;
            return Err(CoreError::NotReady);
        }
        let url = url::Url::parse(callback_url).map_err(|e| CoreError::Protocol(e.to_string()))?;
        if let Err(e) = pending
            .client
            .oauth()
            .finish_login(matrix_sdk::utils::UrlOrQuery::Url(url))
            .await
        {
            pending.client.oauth().abort_login(&pending.state).await;
            return Err(oauth::map_finish_error(e));
        }
        let client = pending.client;
        // As in `login`: a new sign-in starts with nothing from the last one.
        self.focused.clear_sent();
        self.focused.clear_hidden_events();
        self.turns.clear();
        self.set_reauth(None);
        self.enable_crypto_lock(&client).await;
        self.oauth.persist(&client, self.store.as_ref()).await?;
        // A password session left from an earlier sign-in is not this one.
        self.store.delete(KEY_SESSION)?;
        self.store.set(KEY_HOMESERVER_URL, &pending.homeserver)?;
        *self.client.write().await = Some(client);
        self.set_stores_closed(false);
        Ok(())
    }

    /// [`Self::oauth_finish`], then starts this session's streams, as one
    /// serialized transition — the OAuth counterpart of
    /// [`Self::login_and_start`].
    pub async fn oauth_finish_and_start(
        &self,
        callback_url: &str,
        sink: Arc<dyn EventSink>,
    ) -> CoreResult<()> {
        let _lifecycle = self.lifecycle.lock().await;
        self.oauth_finish(callback_url).await?;
        self.start_or_roll_back(sink).await
    }

    /// Abandons an OAuth sign-in under way: the person closed the browser.
    /// A no-op when there is none. A sign-in again that was abandoned leaves
    /// the session waiting for one, as it was.
    pub async fn oauth_abort(&self) {
        self.drop_pending_oauth().await;
    }

    /// Drops the OAuth sign-in under way, if any ([`Self::discard_pending`]).
    async fn drop_pending_oauth(&self) {
        let pending = self.pending_oauth.lock().await.take();
        if let Some(pending) = pending {
            Self::discard_pending(&self.data_dir, pending).await;
        }
    }

    /// Forgets an OAuth sign-in that will not finish. A new device's client
    /// goes with the store it was given, which nothing else uses. The
    /// active client a same-device sign-in again holds is only told to
    /// forget the attempt.
    async fn discard_pending(data_dir: &std::path::Path, pending: PendingOAuth) {
        pending.client.oauth().abort_login(&pending.state).await;
        if let PendingMode::NewDevice { store_dir, .. } = pending.mode {
            drop(pending.client);
            if let Err(error) = remove_dir(&data_dir.join(&store_dir)) {
                tracing::warn!(%error, "could not remove an abandoned new device's store");
            }
        }
    }

    // --- Signing in again -------------------------------------------------
    //
    // The homeserver can refuse an OAuth session's refresh: the refresh
    // token expired after the server's idle limit, was revoked, was presented
    // twice and the device removed for it, or an administrator signed the
    // session out. The expiry watch hears it (`auth::oauth::spawn_expiry_watch`),
    // records a [`Reauth`] and tells the host, which asks the person to sign
    // in again instead of signing them out. Nothing local is deleted.
    //
    // Signing in again goes back through the homeserver's page with the
    // client id this app registered, as the SDK documents for a refused
    // refresh (`matrix_sdk::authentication::oauth`, "Unknown token error").
    // When the server still holds the device, the sign-in names it (the
    // MSC2967 device scope) and finishes on the active client: the same
    // device, store, keys and history. When it does not, the sign-in makes a
    // new device into a store of its own, which replaces the old one only
    // when it is done. A password session never gets here: it has no
    // refresh token and no watch, and behaves as it always did.

    /// Whether the homeserver has refused this session and is waiting for
    /// the person to sign in again.
    pub fn reauth(&self) -> Option<Reauth> {
        *self.reauth.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_reauth(&self, value: Option<Reauth>) {
        *self.reauth.lock().unwrap_or_else(|e| e.into_inner()) = value;
    }

    /// Starts signing this OAuth session in again, returning the
    /// homeserver's page to open; the browser comes back to `redirect_uri`
    /// as for a first sign-in ([`Self::oauth_start`]).
    ///
    /// Keeps the device when the homeserver still has it ([`Reauth`]), and
    /// otherwise prepares a new one. Registers nothing: the client id this
    /// app registered when it first signed in is used again. Fails with
    /// [`CoreError::NotReady`] when there is no session, and with
    /// [`CoreError::Auth`] when the session is a password one.
    pub async fn oauth_reauth_start(&self, redirect_uri: &str) -> CoreResult<String> {
        let _lifecycle = self.lifecycle.lock().await;
        self.drop_pending_oauth().await;
        self.reopen_stores().await?;
        let active = self.client().await.ok_or(CoreError::NotReady)?;
        if !oauth::is_oauth(&active) {
            return Err(CoreError::Auth(
                "this session was not signed in through the homeserver's page".into(),
            ));
        }
        let redirect =
            url::Url::parse(redirect_uri).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let homeserver = self
            .store
            .get(KEY_HOMESERVER_URL)?
            .ok_or(CoreError::NotReady)?;
        let keeps_device = self.reauth().is_none_or(|reauth| reauth.keeps_device);

        let (client, device_id, mode) = if keeps_device {
            let device_id = active.device_id().ok_or(CoreError::NotReady)?.to_owned();
            (active, device_id, PendingMode::SameDevice)
        } else {
            let client_id = active
                .oauth()
                .client_id()
                .cloned()
                .ok_or(CoreError::NotReady)?;
            let user_id = active.user_id().ok_or(CoreError::NotReady)?.to_owned();
            let device_id = DeviceId::new();
            let store_dir = format!("{STORE_DIR}-{device_id}");
            let path = self.data_dir.join(&store_dir);
            remove_dir(&path)?;
            let fresh = self.build_client_at(&homeserver, true, path).await?;
            oauth::prepare(&fresh, Arc::clone(&self.store), &self.process).await?;
            fresh.oauth().restore_registered_client(client_id);
            (
                fresh,
                device_id,
                PendingMode::NewDevice { store_dir, user_id },
            )
        };

        let data = match client
            .oauth()
            .login(redirect, Some(device_id), None, None)
            .build()
            .await
        {
            Ok(data) => data,
            Err(e) => {
                if let PendingMode::NewDevice { store_dir, .. } = mode {
                    drop(client);
                    let _ = remove_dir(&self.data_dir.join(store_dir));
                }
                return Err(CoreError::Network(e.to_string()));
            }
        };
        *self.pending_oauth.lock().await = Some(PendingOAuth {
            client,
            homeserver,
            state: data.state,
            mode,
        });
        Ok(data.url.to_string())
    }

    /// Finishes signing in again with the URL the browser was redirected
    /// to, then starts this session's streams again.
    ///
    /// [`ReauthOutcome::KeptDevice`]: the same device, nothing else changed.
    /// [`ReauthOutcome::NewDevice`]: the homeserver had removed the device;
    /// this is a new one, and the old store is gone. [`ReauthOutcome::DeviceRemoved`]:
    /// the device turned out to have been removed after all; the person is
    /// asked once more, for a new device.
    ///
    /// Fails as [`Self::oauth_finish`] does, and with [`CoreError::Auth`]
    /// when someone other than the session's owner signed in. On every
    /// failure the session keeps waiting, its stores untouched.
    pub async fn oauth_reauth_finish_and_start(
        &self,
        callback_url: &str,
        sink: Arc<dyn EventSink>,
    ) -> CoreResult<ReauthOutcome> {
        let _lifecycle = self.lifecycle.lock().await;
        let outcome = self.oauth_reauth_finish(callback_url).await?;
        if outcome != ReauthOutcome::DeviceRemoved {
            self.start_or_roll_back(sink).await?;
        }
        Ok(outcome)
    }

    /// [`Self::oauth_reauth_finish_and_start`] without starting the streams.
    pub async fn oauth_reauth_finish(&self, callback_url: &str) -> CoreResult<ReauthOutcome> {
        let pending = self
            .pending_oauth
            .lock()
            .await
            .take()
            .ok_or(CoreError::NotReady)?;
        let url = match url::Url::parse(callback_url) {
            Ok(url) => url,
            Err(e) => {
                Self::discard_pending(&self.data_dir, pending).await;
                return Err(CoreError::Protocol(e.to_string()));
            }
        };
        match pending.mode {
            PendingMode::SignIn => {
                Self::discard_pending(&self.data_dir, pending).await;
                Err(CoreError::NotReady)
            }
            PendingMode::SameDevice => {
                self.finish_on_same_device(pending.client, pending.state, url)
                    .await
            }
            PendingMode::NewDevice {
                ref store_dir,
                ref user_id,
            } => {
                let (store_dir, user_id) = (store_dir.clone(), user_id.clone());
                self.finish_on_new_device(pending, store_dir, &user_id, url)
                    .await
            }
        }
    }

    async fn finish_on_same_device(
        &self,
        client: Client,
        state: matrix_sdk::authentication::oauth::CsrfToken,
        url: url::Url,
    ) -> CoreResult<ReauthOutcome> {
        let user_id = client
            .user_id()
            .map(|id| id.to_string())
            .unwrap_or_default();
        // The SDK accepts the new tokens only for this session's user and
        // device (`OAuth::load_session`), so the stores stay this device's.
        if let Err(e) = client
            .oauth()
            .finish_login(matrix_sdk::utils::UrlOrQuery::Url(url))
            .await
        {
            client.oauth().abort_login(&state).await;
            if oauth::is_session_mismatch(&e) {
                // Someone else signed in, and the SDK has put their tokens
                // on this client before refusing them. Revoked, and the
                // client rebuilt from the stored session, so nothing is
                // sent as them even if revoking fails.
                if let Err(error) = client.oauth().logout().await {
                    tracing::warn!(%error, "could not revoke another account's sign-in");
                }
                drop(client);
                let waiting = self.reauth().unwrap_or(Reauth { keeps_device: true });
                self.reload_waiting_client(waiting).await?;
            }
            return Err(oauth::map_reauth_error(e, &user_id));
        }

        // The homeserver makes the device the sign-in named whether or not
        // it still had it. Only one that kept it has its keys.
        if oauth::device_keys_on_server(&client).await == Some(false) {
            tracing::warn!(
                "the homeserver no longer has this device's keys; a new device is needed"
            );
            // Revoking removes the empty device the sign-in just made. Its
            // tokens are never kept: the client is rebuilt from the stored
            // session, so this store's keys are never used under them.
            if let Err(error) = client.oauth().logout().await {
                tracing::warn!(%error, "could not revoke the sign-in to a removed device");
            }
            drop(client);
            self.reload_waiting_client(Reauth {
                keeps_device: false,
            })
            .await?;
            return Ok(ReauthOutcome::DeviceRemoved);
        }

        self.oauth.persist(&client, self.store.as_ref()).await?;
        self.set_reauth(None);
        Ok(ReauthOutcome::KeptDevice)
    }

    async fn finish_on_new_device(
        &self,
        pending: PendingOAuth,
        store_dir: String,
        user_id: &UserId,
        url: url::Url,
    ) -> CoreResult<ReauthOutcome> {
        let fresh = pending.client.clone();
        if let Err(e) = fresh
            .oauth()
            .finish_login(matrix_sdk::utils::UrlOrQuery::Url(url))
            .await
        {
            drop(fresh);
            Self::discard_pending(&self.data_dir, pending).await;
            return Err(oauth::map_finish_error(e));
        }
        if fresh.user_id() != Some(user_id) {
            // A fresh client accepts anyone; this sign-in is for one person.
            if let Err(error) = fresh.oauth().logout().await {
                tracing::warn!(%error, "could not revoke another account's sign-in");
            }
            drop(fresh);
            Self::discard_pending(&self.data_dir, pending).await;
            return Err(CoreError::Auth(format!(
                "Sign in as {user_id} to continue."
            )));
        }
        drop(pending);

        // The new device replaces the old one: everything that holds the old
        // client stops, as at sign-out, and its store goes.
        let old_store = self.store_path();
        self.stop_session_consumers().await;
        let old = self.client.write().await.take();
        drop(old);
        self.focused.clear_sent();
        self.focused.clear_hidden_events();
        self.turns.clear();
        self.enable_crypto_lock(&fresh).await;
        self.oauth.persist(&fresh, self.store.as_ref()).await?;
        self.store.set(KEY_STORE_DIR, &store_dir)?;
        // The old device's pusher went with it on the server.
        self.store.delete(KEY_PUSHER)?;
        *self.client.write().await = Some(fresh);
        self.set_stores_closed(false);
        if let Err(error) = remove_dir(&old_store) {
            // Swept at sign-out (`remove_store`).
            tracing::warn!(%error, "could not remove the removed device's store");
        }
        self.set_reauth(None);
        Ok(ReauthOutcome::NewDevice)
    }

    /// Whether the sign-in under way makes a new device, for a test.
    #[cfg(test)]
    fn pending_mode_is_new_device(&self) -> bool {
        self.pending_oauth
            .try_lock()
            .ok()
            .and_then(|pending| {
                pending
                    .as_ref()
                    .map(|p| matches!(p.mode, PendingMode::NewDevice { .. }))
            })
            .unwrap_or(false)
    }

    /// Rebuilds the active client from the stored session after a sign-in
    /// again whose tokens cannot be kept, and keeps the session waiting as
    /// `reauth`. The stored session is the refused one, so the client is
    /// back to asking for a sign-in; the store is the same, untouched.
    async fn reload_waiting_client(&self, reauth: Reauth) -> CoreResult<()> {
        self.stop_session_consumers().await;
        let old = self.client.write().await.take();
        drop(old);
        self.restore().await?;
        self.set_reauth(Some(reauth));
        Ok(())
    }

    /// Stops everything that holds the active client — the focused
    /// timeline, every watch, the room list and sync — and waits for each,
    /// so the client can be dropped and its store files closed. Dependency
    /// order, as in [`Self::logout`].
    async fn stop_session_consumers(&self) {
        self.focused.clear_and_join().await;
        self.stop_session_watch().await;
        self.stop_ignore_watch().await;
        self.stop_turn_sweep().await;
        self.stop_send_watch().await;
        self.stop_room_list().await;
        self.stop_sync().await;
    }

    /// Starts the streams, and on failure leaves *nothing* installed rather
    /// than a client with no streams behind it.
    ///
    /// A half-started session is worse than no session: the client would
    /// still satisfy [`Self::is_active`], so a later `restore_and_start`
    /// short-circuits on it and the user sits in a logged-in UI with a dead
    /// sync and an empty room list, with no way back except signing out. The
    /// persisted session in the keyring is deliberately left alone — the
    /// next `restore_and_start` then gets a clean full attempt instead of
    /// minting another device with a fresh login.
    async fn start_or_roll_back(&self, sink: Arc<dyn EventSink>) -> CoreResult<()> {
        if let Err(err) = self.start_streams(sink).await {
            self.stop_session_watch().await;
            self.stop_ignore_watch().await;
            self.stop_turn_sweep().await;
            self.stop_send_watch().await;
            self.stop_room_list().await;
            self.stop_sync().await;
            *self.client.write().await = None;
            return Err(err);
        }
        Ok(())
    }

    /// Restores a persisted session and starts its streams, as one
    /// serialized transition — the whole of what the `restore_session`
    /// command does. Returns `false` when there was nothing to restore.
    ///
    /// **Idempotent by design.** When a client is already active this
    /// returns `Ok(true)` without touching anything. The webview cannot be
    /// relied on to never ask twice — `/login` navigates to `/` on success,
    /// and `/`'s own mount restores — and a second restore would be far
    /// worse than a wasted round trip: it builds a *second* `Client` against
    /// the same store and device id, and a second `SyncService` and
    /// room-list task whose `SeqCounter` restarts at 1 while the first one's
    /// task is still emitting. The webview arms its tracker for the new
    /// stream, gets an old-stream envelope at a much higher seq, reads it as
    /// a gap, resyncs off the *old* handle, and then discards the entire new
    /// stream as duplicates — a room list frozen at login for the rest of
    /// the session. Guarding here rather than at the call site fixes that
    /// for every caller, present and future.
    pub async fn restore_and_start(&self, sink: Arc<dyn EventSink>) -> CoreResult<bool> {
        let _lifecycle = self.lifecycle.lock().await;
        // Streams read and write the stores from their first moment: a
        // client [`Self::suspend`] closed is opened again first.
        self.reopen_stores().await?;
        // Deliberately "already *running*", not merely "a client exists".
        // A client with no streams behind it is exactly the state a failed
        // start leaves behind, and short-circuiting on it would strand the
        // user in a logged-in UI with dead sync forever. `start_or_roll_back`
        // makes that state unreachable from here; this makes the guard say
        // what it actually means either way.
        if self.is_running().await {
            return Ok(true);
        }
        // A client with no streams can also be one [`Self::restore_quietly`]
        // installed to answer a notification before any screen existed. Its
        // streams are started rather than a second client built: two
        // `Client`s over one store and device is exactly what this guard is
        // for. (A *failed* start never leaves one here — `start_or_roll_back`
        // removes it.)
        if !self.is_active().await && !self.restore().await? {
            return Ok(false);
        }
        self.start_or_roll_back(sink).await?;
        Ok(true)
    }

    // --- Answering without a room open ---------------------------------
    //
    // A notification's Allow / Reject / Approve arrives with no room on
    // screen, and often with no app on screen at all — iOS launches the
    // process in the background just to deliver the tap. Everything the
    // `FocusedTimeline` writes needs that room to be the focused one, so
    // these go to the room directly, need no sync, and return only once the
    // homeserver has accepted the event: the caller's "sent" means sent.

    /// Restores a persisted session **without starting sync or the room
    /// list** — enough to send, and nothing that keeps running.
    ///
    /// For a process woken only to deliver a notification action, which has a
    /// few seconds of budget and no screen. Serialized through
    /// [`Self::lifecycle`] like every other transition, and a no-op returning
    /// `true` when a client already exists, so it can never build a second
    /// `Client` beside a live one. A later [`Self::restore_and_start`] (the
    /// app coming to the foreground) starts streams on the client this
    /// installed rather than replacing it.
    ///
    /// `false` when nothing is stored, as for [`Self::restore`].
    pub async fn restore_quietly(&self) -> CoreResult<bool> {
        let _lifecycle = self.lifecycle.lock().await;
        if self.is_active().await {
            // What follows a quiet restore uses the stores — an answer
            // ratchets the crypto store — so a suspended client reopens.
            self.reopen_stores().await?;
            return Ok(true);
        }
        self.restore().await
    }

    /// Answers an AgentPod permission request in `room_id` with `option_id`,
    /// whether or not that room is open, and returns once the homeserver has
    /// the event.
    ///
    /// The content is [`crate::timeline::permission_answer_content`] — the
    /// same plain message the composer would send for that text.
    pub async fn send_permission_answer(&self, room_id: &str, option_id: &str) -> CoreResult<()> {
        let room = self.room_to_answer_in(room_id).await?;
        room.send(crate::timeline::permission_answer_content(option_id))
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(())
    }

    /// Answers a harness permission.v2 (`crate::permission_v2`) in `room_id`,
    /// whether or not that room is open, and returns once the homeserver has
    /// the event — from the card, which needs no focused timeline for a
    /// permission, as [`Self::send_permission_answer`] does not.
    ///
    /// `permission` is the card's `CustomEventDecision::permission_v2`, handed
    /// back unchanged. The `dev.agentpod.permission.answer.v2` is built and
    /// checked by `crate::permission_v2::answer_request` before anything
    /// else: an option the request did not offer, or an allowing option on a
    /// preview the card could not show in full, is refused here.
    pub async fn send_permission_answer_v2(
        &self,
        room_id: &str,
        permission: &crate::permission_v2::PermissionV2Decision,
        option_id: &str,
        in_reply_to: &str,
    ) -> CoreResult<()> {
        let content = crate::permission_v2::answer_request(permission, option_id, in_reply_to)?;
        let room = self.room_to_answer_in(room_id).await?;
        room.send_raw("m.room.message", content)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(())
    }

    /// Rejects a harness permission.v2 in `room_id` from a notification
    /// (`NotificationAnswer::PermissionRejectV2`), whether or not that room is
    /// open, and returns once the homeserver has the event.
    ///
    /// `answers` is what the notification carried: the request's one
    /// reject-once option and the subject binding. Byte-for-byte what
    /// [`Self::send_permission_answer_v2`] sends for that option from the
    /// card — both build it through `crate::permission_v2`'s one content
    /// builder — and checked before anything else. Never an allow.
    pub async fn send_permission_reject_v2_to(
        &self,
        room_id: &str,
        answers: &crate::notification::PermissionAnswersV2,
        in_reply_to: &str,
    ) -> CoreResult<()> {
        let content = crate::permission_v2::reject_request(answers, in_reply_to)?;
        let room = self.room_to_answer_in(room_id).await?;
        room.send_raw("m.room.message", content)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(())
    }

    /// Answers a card waiting on a person (`crate::attention_v2`) in
    /// `room_id`, whether or not that room is open, and returns once the
    /// homeserver has the event.
    ///
    /// `attention` is the card's `CustomEventDecision::attention_v2`, handed
    /// back unchanged; `text` is a resume's instruction. The
    /// `dev.superpipeline.attention.answer.v2` is built and checked by
    /// `crate::attention_v2::answer_request` before anything else: an option
    /// the card did not offer, or a resume with no instruction or one over
    /// its limit, is refused here. The board, card and wait are copied from
    /// the card.
    pub async fn send_attention_answer_v2(
        &self,
        room_id: &str,
        attention: &crate::attention_v2::AttentionV2Decision,
        option_id: &str,
        text: Option<&str>,
        in_reply_to: &str,
    ) -> CoreResult<()> {
        let content = crate::attention_v2::answer_request(attention, option_id, text, in_reply_to)?;
        let room = self.room_to_answer_in(room_id).await?;
        room.send_raw("m.room.message", content)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(())
    }

    /// Answers a superpipeline gate in `room_id`, whether or not that room is
    /// open, and returns once the homeserver has the event.
    ///
    /// Byte-for-byte the decision [`FocusedTimeline::send_gate_decision`]
    /// sends from the card — both build it with
    /// [`crate::timeline::gate_decision_request`] — and validated the same
    /// way, before anything else: an unknown option is the caller's bug and
    /// says so rather than surfacing as a missing room.
    pub async fn send_gate_decision_to(
        &self,
        room_id: &str,
        gate_id: &str,
        option_id: &str,
        comment: Option<&str>,
        in_reply_to: &str,
        prompt: &str,
    ) -> CoreResult<()> {
        let content = crate::timeline::gate_decision_request(
            gate_id,
            option_id,
            comment,
            in_reply_to,
            prompt,
        )?;
        let room = self.room_to_answer_in(room_id).await?;
        room.send_raw("m.room.message", content)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(())
    }

    /// Answers a gate.v2 in `room_id`, whether or not that room is open — a
    /// notification's action (`crate::notification_policy`, which rebuilds
    /// `gate` from what the notification carried). Byte-for-byte what
    /// [`FocusedTimeline::send_gate_decision_v2`] sends: both build it with
    /// `crate::gate_v2::decision_request`, validated before anything else.
    pub async fn send_gate_decision_v2_to(
        &self,
        room_id: &str,
        gate: &crate::gate_v2::GateV2Decision,
        option_id: &str,
        comment: Option<&str>,
        in_reply_to: &str,
    ) -> CoreResult<()> {
        // A notification never chooses a version (charter 2026-11-09 §7), so
        // an approval of a variant gate is refused here.
        let content =
            crate::gate_v2::decision_request(gate, option_id, None, comment, in_reply_to)?;
        let room = self.room_to_answer_in(room_id).await?;
        room.send_raw("m.room.message", content)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(())
    }

    /// What the notification for `event_id` in `room_id` should say — the
    /// question a push asks, with no room open and usually no app running.
    ///
    /// For the iOS Notification Service Extension, which is handed a push
    /// carrying only those two ids (`event_id_only`: nothing a person wrote
    /// passes through the gateway or Apple). The event is fetched and, in an
    /// encrypted room, decrypted here, by the SDK's `NotificationClient` in
    /// its multi-process mode: a short sliding sync of its own, on its own
    /// connection, so it never disturbs the app's, and an encryption sync
    /// under the cross-process lock when the key has not arrived yet.
    ///
    /// What it says is decided by `crate::notification` from the row the
    /// timeline would have drawn, so a remote notification and a local one
    /// cannot word the same event differently.
    ///
    /// An error means the event could not be had at all; the caller shows
    /// the push's own generic text. A blocked sender, or an event the
    /// account's push rules would not notify for, comes back as a
    /// notification marked `suppress` rather than as an error.
    pub async fn notification_for(
        &self,
        room_id: &str,
        event_id: &str,
    ) -> CoreResult<crate::notification::NotificationDto> {
        use crate::notification::{
            notification_for_event, FetchedEvent, NotificationDto, NotificationSuppression,
        };
        use matrix_sdk_ui::notification_client::{
            NotificationClient, NotificationProcessSetup, NotificationStatus,
        };

        let client = self.require_client().await?;
        let own_user = client.user_id().ok_or(CoreError::NotReady)?.to_owned();
        let parsed_room = RoomId::parse(room_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let parsed_event =
            EventId::parse(event_id).map_err(|e| CoreError::Protocol(e.to_string()))?;

        let notifications =
            NotificationClient::new(client, NotificationProcessSetup::MultipleProcesses)
                .await
                .map_err(|e| CoreError::Network(e.to_string()))?;
        let status = notifications
            .get_notification(&parsed_room, &parsed_event)
            .await
            .map_err(|e| CoreError::Network(e.to_string()))?;
        Ok(match status {
            NotificationStatus::Event(item) => notification_for_event(
                &FetchedEvent::from_item(&item, room_id, event_id),
                &own_user,
            ),
            NotificationStatus::EventFilteredOut => NotificationDto::suppressed(
                room_id,
                event_id,
                NotificationSuppression::Filtered,
                None,
                crate::notification::QUIET_FILTERED_BODY.to_string(),
            ),
            NotificationStatus::EventRedacted => NotificationDto::suppressed(
                room_id,
                event_id,
                NotificationSuppression::Redaction,
                None,
                crate::notification::QUIET_REMOVED_BODY.to_string(),
            ),
            NotificationStatus::EventNotFound => {
                return Err(CoreError::Protocol("the event was not found".into()))
            }
        })
    }

    /// Stops syncing without tearing anything down, for an app going into
    /// the background.
    ///
    /// On iOS the app's encryption sync holds the cross-process lock across
    /// each long poll, so an app that keeps syncing after it leaves the screen
    /// makes the Notification Service Extension wait for the lock — longer
    /// than the thirty seconds it is given. Once pushes arrive, the extension
    /// is what shows a message while the app is away, and the app has no
    /// reason to be syncing. [`Self::resume_sync`] starts it again; the room
    /// list and the focused timeline are left running and simply receive
    /// nothing until then.
    ///
    /// A no-op with no sync running.
    pub async fn pause_sync(&self) {
        if let Some(handle) = self.sync.read().await.as_ref() {
            handle.pause().await;
        }
    }

    /// Starts a sync [`Self::pause_sync`] or [`Self::suspend`] stopped. A
    /// no-op with none.
    ///
    /// Sync writes the stores from its first response, so stores
    /// [`Self::suspend`] closed are reopened first — the order is this
    /// function's, not the host's to remember. Should they not reopen, sync
    /// stays stopped rather than running against closed stores.
    pub async fn resume_sync(&self) {
        let _lifecycle = self.lifecycle.lock().await;
        if let Err(e) = self.reopen_stores().await {
            tracing::warn!(error = %e, "the stores did not reopen; sync stays paused");
            return;
        }
        if let Some(handle) = self.sync.read().await.as_ref() {
            handle.resume().await;
        }
    }

    // --- Suspension --------------------------------------------------------
    //
    // iOS kills an app it suspends while that app holds a file lock in a
    // shared container (`0xdead10cc`), and this account's SQLite stores live
    // in the App Group the Notification Service Extension shares. A write
    // under way — a sync response being stored, a key being saved — holds
    // SQLite's locks until it commits. So before the app may be suspended,
    // nothing may be writing, and nothing may be able to start writing:
    // sync stops, and the stores are closed (matrix-sdk 0.18's
    // `Client::pause`, which waits for in-flight operations, checkpoints the
    // WAL and drops every connection). Everything that needs the stores
    // again reopens them first: [`Self::resume`], [`Self::resume_sync`],
    // [`Self::restore_quietly`] and [`Self::restore_and_start`].

    /// Stops sync and closes this account's stores, so that nothing in this
    /// process holds, or can take, a lock on them — for an app about to be
    /// suspended.
    ///
    /// In this order, which is `Client::pause`'s documented contract: sync
    /// first, so no response arrives to be stored into a store that is
    /// closing; then the stores, which waits for any write already under way
    /// to commit. Idempotent, and a no-op with no client. The room list and
    /// the focused timeline are left in place, as [`Self::pause_sync`]
    /// leaves them; while the stores are closed their reads fail rather than
    /// lock, and they resume with sync.
    pub async fn suspend(&self) -> CoreResult<()> {
        let _lifecycle = self.lifecycle.lock().await;
        self.pause_sync().await;
        let Some(client) = self.client().await else {
            return Ok(());
        };
        if self.stores_closed() {
            return Ok(());
        }
        client
            .pause()
            .await
            .map_err(|e| CoreError::Store(e.to_string()))?;
        self.set_stores_closed(true);
        Ok(())
    }

    /// Reopens the stores [`Self::suspend`] closed. Does not start sync:
    /// that is [`Self::resume_sync`], which reopens them itself. Idempotent.
    pub async fn resume(&self) -> CoreResult<()> {
        let _lifecycle = self.lifecycle.lock().await;
        self.reopen_stores().await
    }

    /// Whether [`Self::suspend`] has closed the stores and nothing has
    /// reopened them.
    pub fn stores_closed(&self) -> bool {
        self.stores_closed.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn set_stores_closed(&self, closed: bool) {
        self.stores_closed
            .store(closed, std::sync::atomic::Ordering::SeqCst);
    }

    /// The stores, open again if [`Self::suspend`] closed them. The caller
    /// holds [`Self::lifecycle`].
    async fn reopen_stores(&self) -> CoreResult<()> {
        if !self.stores_closed() {
            return Ok(());
        }
        if let Some(client) = self.client().await {
            client
                .resume()
                .await
                .map_err(|e| CoreError::Store(e.to_string()))?;
        }
        self.set_stores_closed(false);
        Ok(())
    }

    /// The joined room an answer goes to, read from the local store — no
    /// sync needed, which is the point.
    async fn room_to_answer_in(&self, room_id: &str) -> CoreResult<matrix_sdk::Room> {
        let client = self.require_client().await?;
        let parsed = RoomId::parse(room_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        client
            .get_room(&parsed)
            .ok_or_else(|| CoreError::Protocol("unknown room".into()))
    }

    /// Starts sync for the currently logged-in client and stores the
    /// resulting handle, stopping any sync already running first.
    ///
    /// Fails with [`CoreError::NotReady`] when nothing is logged in yet.
    ///
    /// **Stop-before-start, not start-then-stop.** `SyncHandle::stop` awaits
    /// `SyncService::stop()`, whose supervisor sets `State::Idle` before
    /// returning — so the outgoing handle's watcher wakes with `Idle` and
    /// emits `"offline"` on the way down. Starting the new service first
    /// would let that `"offline"` land *after* the new service has already
    /// emitted `"live"`, and since nothing re-emits until the next state
    /// transition the banner would then read "Offline" indefinitely while
    /// sync was in fact running. Tearing the old one down first puts those
    /// two emissions back in the order they describe.
    pub async fn start_sync(&self, sink: Arc<dyn EventSink>) -> CoreResult<()> {
        let client = self.require_client().await?;
        self.stop_sync().await;
        let reauth = Arc::clone(&self.reauth);
        let refused: sync::Refused = Arc::new(move || {
            reauth
                .lock()
                .map(|reauth| reauth.is_some())
                .unwrap_or(false)
        });
        let handle = sync::start(&client, sink, refused).await?;
        *self.sync.write().await = Some(handle);
        Ok(())
    }

    /// The connection health right now, for a webview that missed the
    /// transition.
    ///
    /// Nothing re-emits [`sync::CONNECTION_EVENT`] between transitions, and a
    /// healthy session transitions to `Running` once and then stops — so a
    /// webview created after that (right-click → Reload, or an HMR module
    /// swap) has nothing to listen for and would show "Offline" over a live
    /// connection until something went wrong. Asking is the only way to
    /// learn it.
    ///
    /// No session, no sync handle, and `offline` is simply true.
    pub async fn connection_state(&self) -> sync::ConnectionPayload {
        // A refused session outranks whatever sync last said about it.
        if let Some(reauth) = self.reauth() {
            return sync::ConnectionPayload::signed_out(reauth.keeps_device);
        }
        match self.sync.read().await.as_ref() {
            Some(handle) => handle.connection(),
            None => sync::ConnectionPayload::offline(),
        }
    }

    /// Stops sync and drops the handle, if any is running. A safe no-op when
    /// nothing was started.
    pub async fn stop_sync(&self) {
        if let Some(handle) = self.sync.write().await.take() {
            handle.stop().await;
        }
    }

    /// Starts streaming the room list for the currently running sync and
    /// stores the resulting handle, stopping any room-list stream already
    /// running first.
    ///
    /// Fails with [`CoreError::NotReady`] when sync hasn't been started yet
    /// (`start_sync` must run first — the room list is projected from its
    /// `RoomListService`).
    ///
    /// **Stop-before-start, not start-then-stop.** `spawn_room_list` awaits
    /// `all_rooms()`, which can take a while; building the new handle first
    /// leaves the old task emitting envelopes — with its own independent,
    /// much higher `seq` — throughout that window, onto the very event the
    /// webview has just re-armed its tracker for. The webview reads that as
    /// a gap and resyncs off the still-installed old handle, after which the
    /// new stream's `seq: 1, 2, 3, ...` all look like duplicates and are
    /// discarded forever. Stopping first means at most one room-list task
    /// can ever be emitting.
    pub async fn start_room_list(&self, sink: Arc<dyn EventSink>) -> CoreResult<()> {
        self.stop_room_list().await;
        let handle = {
            let sync = self.sync.read().await;
            let sync_handle = sync.as_ref().ok_or(CoreError::NotReady)?;
            rooms::spawn_room_list(sync_handle, sink).await?
        };
        *self.rooms.write().await = Some(handle);
        Ok(())
    }

    /// Stops room-list streaming and drops the handle, if any is running,
    /// waiting for the streaming task to actually finish before returning.
    /// A safe no-op when nothing was started.
    pub async fn stop_room_list(&self) {
        let handle = self.rooms.write().await.take();
        if let Some(mut handle) = handle {
            handle.stop_and_join().await;
        }
    }

    /// Starts sync, then room-list streaming, as one step callers can treat
    /// as atomic: if room-list streaming fails to start, sync is stopped
    /// again before the error is returned, rather than leaving an
    /// authenticated session with a sync loop running that nothing is
    /// driving cleanup for.
    ///
    /// `stop_sync` can't itself fail (it only awaits/aborts already-running
    /// tasks — see its signature), so this rollback never has a second error
    /// to weigh against the first: whatever `start_room_list` failed with is
    /// always what's returned.
    ///
    /// Used by the `login`/`restore_session` commands, which would otherwise
    /// need this same start-then-rollback sequencing themselves.
    pub async fn start_streams(&self, sink: Arc<dyn EventSink>) -> CoreResult<()> {
        // Tear the previous session's streams down in dependency order (the
        // room list is projected from the sync service's `RoomListService`,
        // not the other way around) before building anything new.
        // `start_sync`/`start_room_list` each stop their own predecessor
        // too, so these are usually no-ops — but doing it here as well is
        // what gets the *ordering between the two* right.
        self.stop_room_list().await;
        self.stop_sync().await;
        // An OAuth session can end on the server: a refresh token that is
        // refused, a device signed out elsewhere. The host hears it as the
        // connection's `signed_out` state and asks the person to sign in
        // again. Watched before sync starts, whose first request is often
        // the one refused. A password session is left as it always was.
        self.stop_session_watch().await;
        if let Some(client) = self.client().await.filter(oauth::is_oauth) {
            *self.session_watch.write().await = Some(oauth::spawn_expiry_watch(
                &client,
                Arc::clone(&sink),
                Arc::clone(&self.reauth),
            ));
        }
        self.start_sync(Arc::clone(&sink)).await?;
        if let Err(err) = self.start_room_list(Arc::clone(&sink)).await {
            self.stop_sync().await;
            return Err(err);
        }

        // The live view of a turn in progress (`core::live`). Registered on the
        // client, so it needs no teardown of its own: `logout` builds a new
        // client and this goes with the old one. Deliberately not fallible —
        // a session without a live view is a session that works, just without
        // watching an agent think.
        if let Ok(client) = self.require_client().await {
            live::listen(&client, Arc::clone(&sink), Arc::clone(&self.turns));
            self.stop_turn_sweep().await;
            *self.turn_sweep.write().await = Some(turn_watch::spawn_sweeper(
                Arc::clone(&self.turns),
                Arc::clone(&sink),
            ));
            // A refused message must not hold back the room's later ones,
            // and a failed one must be retried — including whatever an
            // earlier session left parked in the store. Infallible like the
            // others: without it messages still send until one fails.
            self.stop_send_watch().await;
            *self.send_watch.write().await = Some(send_recovery::spawn_send_watch(client.clone()));
            // The block list, once now and on every change. Infallible for the
            // same reason as the live view: a session that cannot stream it
            // still works, and the host can ask `blocked_users` directly.
            self.stop_ignore_watch().await;
            *self.ignore_watch.write().await = Some(safety::spawn_ignore_watch(client, sink));
        }
        Ok(())
    }

    /// Stops the ignore-list stream and waits for its task to finish, so the
    /// `Client` it holds is released. A safe no-op when none is running.
    async fn stop_ignore_watch(&self) {
        if let Some(task) = self.ignore_watch.write().await.take() {
            task.abort();
            let _ = task.await;
        }
    }

    /// Stops the OAuth expiry watch. A safe no-op when none is running.
    async fn stop_session_watch(&self) {
        if let Some(task) = self.session_watch.write().await.take() {
            task.abort();
            let _ = task.await;
        }
    }

    /// Stops the turn sweeper. A safe no-op when none is running.
    async fn stop_turn_sweep(&self) {
        if let Some(task) = self.turn_sweep.write().await.take() {
            task.abort();
            let _ = task.await;
        }
    }

    /// Stops the send-queue watcher and waits for its task to finish, so the
    /// `Client` it holds is released. A safe no-op when none is running.
    async fn stop_send_watch(&self) {
        if let Some(task) = self.send_watch.write().await.take() {
            task.abort();
            let _ = task.await;
        }
    }

    /// The room's agent turn, whole, for a host opening the room: `None` when
    /// the room has had none this sign-in (or it has been forgotten).
    pub fn turn(&self, room_id: &str) -> Option<TurnSnapshot> {
        self.turns.snapshot(room_id)
    }

    /// A snapshot of the room list — the sequence number of the last diff
    /// folded in, and the resulting list — read out of the currently running
    /// room-list stream's own state. See `RoomListHandle::snapshot`'s doc
    /// comment for why this can't be served from a second subscription.
    ///
    /// Fails with [`CoreError::NotReady`] when room-list streaming hasn't
    /// been started yet (i.e. before [`Self::start_room_list`] has run).
    pub async fn rooms_snapshot(&self) -> CoreResult<(u64, Vec<RoomRow>)> {
        let rooms = self.rooms.read().await;
        let handle = rooms.as_ref().ok_or(CoreError::NotReady)?;
        handle.snapshot()
    }

    /// The account's joined spaces, each with the count of joined rooms its
    /// subtree flattens to — the spaces rail's whole data set.
    ///
    /// **A one-shot fetch, not a third diff-streamed channel** (spaces-rail
    /// design §5). Spaces change far less than the room list; the frontend
    /// re-fetches on session start and after a resync. Promoting this to a
    /// stream later is a contained change, and starting there would be
    /// machinery bought before it is needed.
    ///
    /// **Deliberately not serialized through [`Self::lifecycle`]**, for the
    /// reason [`Self::room_avatar`]'s doc comment gives: this is a one-shot
    /// read that clones the client, walks the local state store and returns,
    /// leaving nothing running. Losing a race with `logout` fails the call
    /// rather than leaking a handle across the teardown.
    ///
    /// Fails with [`CoreError::NotReady`] when nothing is logged in.
    pub async fn spaces_list(&self) -> CoreResult<Vec<SpaceSummary>> {
        let client = self.require_client().await?;
        Ok(spaces::build_space_index(&client).await?.summaries())
    }

    /// Scopes the roster to `space_id`'s flattened subtree, or restores every
    /// room when it is `None`.
    ///
    /// **Nothing about the focused room or its timeline is touched** (design
    /// §7). Filtering the roster is a change to a navigation surface; the
    /// room pane keeps showing whatever the reader is reading, even if the
    /// switch filters it out of the list. A space switch that re-subscribed
    /// the timeline would restart *that* channel's sequence counter behind a
    /// `DiffTracker` armed for the old one, which is the same silent
    /// corruption the room-list channel guards against — so this deliberately
    /// has no path to `subscribe_timeline`.
    ///
    /// **Refuses rather than no-ops when there is no session.**
    /// `NotReady` — the same answer every other command gives — because a
    /// selection with nothing to select from is a frontend bug, and silently
    /// swallowing it would let the rail believe the roster is scoped when no
    /// roster exists. The frontend re-fetches `spaces_list` on session start
    /// anyway, so there is no legitimate caller in that state.
    ///
    /// **A space that has vanished fails with [`CoreError::UnknownSpace`]**
    /// rather than falling back to "All rooms" — see
    /// `core::spaces::SpaceIndex::rooms_in` for why the silent fall back is
    /// the worse of the two.
    ///
    /// **Selection does not survive logout, by construction.** It lives in
    /// the room-list stream task, which `logout` stops
    /// ([`Self::stop_room_list`]); the next session's task starts at
    /// [`SpaceSelection::All`]. Nothing here persists it, and nothing should:
    /// a restored session's spaces may not be the previous account's at all.
    pub async fn select_space(&self, space_id: Option<&str>) -> CoreResult<()> {
        let client = self.require_client().await?;

        let selection = match space_id {
            None => SpaceSelection::All,
            Some(space_id) => {
                let parsed =
                    RoomId::parse(space_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
                let room_ids = spaces::build_space_index(&client)
                    .await?
                    .rooms_in(&parsed)?;
                SpaceSelection::Space { room_ids }
            }
        };

        // Resolved *before* the handle is borrowed, so the subtree walk never
        // holds the room-list lock, and so a `NotReady`/`UnknownSpace`
        // refusal leaves the running filter untouched.
        let rooms = self.rooms.read().await;
        rooms
            .as_ref()
            .ok_or(CoreError::NotReady)?
            .select_space(selection)
    }

    /// Clones the active client handle. `Client` is internally reference
    /// counted, so this is cheap and callers must not store it long-term.
    pub async fn client(&self) -> Option<Client> {
        self.client.read().await.clone()
    }

    /// Whether a client is logged in at all, regardless of whether its
    /// streams are up.
    pub async fn is_active(&self) -> bool {
        self.client.read().await.is_some()
    }

    /// Whether a client is logged in **and** both of its streams are
    /// running — the state a usable session is actually in.
    ///
    /// This is the predicate [`Self::restore_and_start`]'s idempotence guard
    /// is built on; see that method for what a second, unguarded restore
    /// costs. It deliberately checks the streams too and not just the
    /// client: the two come apart, because the client is installed before
    /// its streams start, so [`Self::is_active`] alone would also be true of
    /// a session whose start failed half way — precisely the state the guard
    /// must not mistake for a healthy one.
    pub async fn is_running(&self) -> bool {
        self.is_active().await
            && self.sync.read().await.is_some()
            && self.rooms.read().await.is_some()
    }

    /// Subscribes the focused timeline to `room_id`, serialized against the
    /// session transitions.
    ///
    /// Holds [`Session::lifecycle`] for the same reason `logout` does, and
    /// specifically against `logout`: without it, a subscribe landing in the
    /// window between `logout`'s teardown and its `remove_store()` would
    /// install a fresh timeline task holding `Arc<Timeline>` -> `Room` ->
    /// `Client`, keeping the store's SQLite files open across the very
    /// deletion the teardown exists to make safe. Harmless on POSIX, but on
    /// Windows `remove_dir_all` then fails *after* the passphrase has been
    /// dropped, leaving a store nothing can ever open again.
    ///
    /// Also the enforcement point for "a staged attachment is discarded on
    /// room switch" (attachments design §3): a token minted while room A was
    /// focused can never be redeemed once B is focused — both
    /// `FocusedTimeline`'s guard and the token's own room binding refuse it —
    /// so keeping it would pin a path nothing can ever use. The discard runs
    /// *after* the subscribe succeeds, so a failed room switch leaves the
    /// reader's staged file exactly where it was.
    pub async fn subscribe_timeline(
        &self,
        room_id: &str,
        sink: Arc<dyn EventSink>,
    ) -> CoreResult<()> {
        let _lifecycle = self.lifecycle.lock().await;
        let client = self.require_client().await?;
        let sink = TurnSink::wrap(sink, room_id, Arc::clone(&self.turns));
        self.focused.subscribe(&client, room_id, sink).await?;
        self.staged.retain_room(room_id);
        Ok(())
    }

    /// Like [`Self::client`], but fails with [`CoreError::NotReady`] when
    /// logged out, so the UI can distinguish "not logged in yet" from a real
    /// failure.
    pub async fn require_client(&self) -> CoreResult<Client> {
        self.client().await.ok_or(CoreError::NotReady)
    }

    /// Resolves `room_id`'s avatar and fetches it as a thumbnail, encoded as
    /// a `data:` URI the webview can render directly.
    ///
    /// Resolution (`rooms::resolve_room_avatar_mxc`) consults, in order, the
    /// room's own avatar, a sole hero's avatar, and — the fallback that
    /// actually fires against this deployment, since Synapse omits heroes
    /// for named rooms — the other member's avatar in a two-person room.
    /// That step needs the room's member list, which is why this takes a
    /// room id and does the resolution itself rather than the webview
    /// passing an mxc URI it already has (`RoomSummary.avatarUrl` reflects
    /// only what `core::rooms::project_room`'s synchronous projection can
    /// determine — see `core::rooms`'s doc comments on why the async,
    /// member-based fallback can't live there). See `core::media`'s doc
    /// comment for why a `data:` URI rather than an `http(s)://` URL.
    ///
    /// **Deliberately not serialized through [`Self::lifecycle`]**, unlike
    /// [`Self::subscribe_timeline`]. What that guard protects against is a
    /// *long-lived task* getting installed into `FocusedTimeline` inside
    /// logout's teardown window — one that would keep holding
    /// `Arc<Timeline>` -> `Room` -> `Client` (and so the store's open SQLite
    /// files) indefinitely, past the point `logout` deletes them. A
    /// `room_avatar` call is a one-shot read: it clones the `Client` handle,
    /// awaits resolution plus a single fetch, and drops the clone as soon as
    /// this function returns — the same shape as
    /// `FocusedTimeline::paginate_back` and `send_text`, neither of which
    /// holds this lock either. Losing a race with a concurrent `logout` here
    /// just fails the call (`NotReady` if `logout` already cleared the
    /// client, or a network/store error if it wins mid-fetch) rather than
    /// leaking a live handle across the deletion — nothing is left running
    /// afterwards for the lock to have protected. (The race is bounded, not
    /// absent — matching the existing `paginate_back`/`send_text`
    /// precedent, not a new hazard.)
    pub async fn room_avatar(&self, room_id: &str) -> CoreResult<Option<String>> {
        let client = self.require_client().await?;
        let parsed_room_id =
            RoomId::parse(room_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let room = client
            .get_room(&parsed_room_id)
            .ok_or_else(|| CoreError::Protocol("unknown room".into()))?;

        let Some(mxc_uri) = rooms::resolve_room_avatar_mxc(&room).await? else {
            return Ok(None);
        };

        media::avatar_thumbnail(&client, &mxc_uri).await
    }

    /// The agent behind an agent's room and its avatar, for the fleet Live
    /// Activity's cache: the sole other member of a two-person room
    /// ([`rooms::agent_avatar_source`]), its file name
    /// ([`crate::widget::avatar_file_name`]) and the picture's bytes. `None`
    /// when the room has no one agent in it.
    ///
    /// Keyed by the member's user id, not by the room's own avatar: the hub
    /// names each agent on the card by user id (spec 2026-09-30, A1), and
    /// the Guild's pictures are on the agents' profiles.
    pub async fn agent_avatar(
        &self,
        room_id: &str,
    ) -> CoreResult<Option<crate::widget::AgentAvatar>> {
        let client = self.require_client().await?;
        let parsed_room_id =
            RoomId::parse(room_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let room = client
            .get_room(&parsed_room_id)
            .ok_or_else(|| CoreError::Protocol("unknown room".into()))?;
        let Some((user_id, mxc)) = rooms::agent_avatar_source(&room).await? else {
            return Ok(None);
        };
        let image = match mxc {
            Some(mxc) => media::avatar_thumbnail_bytes(&client, &mxc).await?,
            None => None,
        };
        Ok(Some(crate::widget::AgentAvatar {
            file_name: crate::widget::avatar_file_name(&user_id),
            user_id,
            image,
        }))
    }

    /// Fetches a room's avatar at its **original** size, for a reader who has
    /// opened the picture rather than a row showing it.
    ///
    /// Same resolution as [`Self::room_avatar`] — the room's own avatar, a
    /// hero's, or a member's — and a different fetch. See
    /// [`media::avatar_full`] for why the thumbnail cache is not the place
    /// for this.
    pub async fn room_avatar_full(&self, room_id: &str) -> CoreResult<Option<String>> {
        let client = self.require_client().await?;
        let parsed_room_id =
            RoomId::parse(room_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let room = client
            .get_room(&parsed_room_id)
            .ok_or_else(|| CoreError::Protocol("unknown room".into()))?;

        let Some(mxc_uri) = rooms::resolve_room_avatar_mxc(&room).await? else {
            return Ok(None);
        };

        media::avatar_full(&client, &mxc_uri).await
    }

    /// Fetches `event_id`'s media as a thumbnail, encoded as a `data:` URI
    /// the webview can render directly — the same shape as
    /// [`Self::room_avatar`], but for a message's `m.image`/`m.file`/
    /// `m.audio`/`m.video` content instead of a room's avatar.
    ///
    /// `event_id` is looked up against the *focused* timeline
    /// (`FocusedTimeline::media_source`), not against a room the webview
    /// names separately — the same "only one timeline is ever subscribed"
    /// model every other timeline command already relies on. Returns
    /// `Ok(None)`, never an error, for "no such event in the focused
    /// timeline", "found it, but it isn't media", and "fetched it, but the
    /// bytes don't sniff to a renderable image format" alike — the webview's
    /// `mediaCache` treats all three as "nothing to show", falling back to
    /// the informative placeholder row (see `$lib/stores/mediaCache.svelte.ts`).
    ///
    /// **Deliberately not serialized through [`Self::lifecycle`]**, for
    /// exactly the reason [`Self::room_avatar`]'s doc comment gives for
    /// itself: this is a one-shot read (clone the client, resolve the
    /// source, fetch, return) with nothing left running afterward for the
    /// lock to have protected. Losing a race with a concurrent `logout`
    /// here just fails the call rather than leaking a live handle across
    /// the teardown.
    /// Fetches an event's media in full and saves it wherever the reader
    /// chooses, returning that path — or `None` when they cancelled, or the
    /// event carries no media.
    ///
    /// The save dialog is opened from the **Rust** side, like the attachment
    /// picker (`core::attachments`) and for the same reason: a path chosen in
    /// the webview would be a path the webview controls. Here the webview
    /// names an event; everything about where the bytes land is decided out
    /// here, and the sender's filename is stripped to its last component
    /// before it is ever suggested (`core::timeline::media_filename`).
    ///
    /// Awaits a oneshot rather than blocking: the dialog stays up for as long
    /// as somebody browses their home directory, and a blocked worker thread
    /// would be held for all of it.
    /// Searches for `term` — in `room_id` when one is given, and in every
    /// room this account can see otherwise.
    ///
    /// Server-side (`POST /_matrix/client/v3/search`) — see `core::search` for
    /// why that rather than a local index, and for the one condition it rests
    /// on: these rooms are unencrypted, so the homeserver can index them.
    pub async fn search_messages(
        &self,
        term: &str,
        room_id: Option<&str>,
    ) -> CoreResult<Vec<SearchResultDto>> {
        let client = self.require_client().await?;
        search::search_messages(&client, term, room_id).await
    }

    pub async fn media_download(
        &self,
        picker: &Arc<dyn FilePicker>,
        event_id: &str,
    ) -> CoreResult<Option<String>> {
        let client = self.require_client().await?;
        let parsed_event_id =
            EventId::parse(event_id).map_err(|e| CoreError::Protocol(e.to_string()))?;

        let Some((source, filename, _)) = self.focused.media_descriptor(&parsed_event_id).await?
        else {
            return Ok(None);
        };

        // Fetched before the dialog, so a reader who has chosen a path is not
        // then made to wait on a 40MB download with no explanation — and so a
        // failed fetch never leaves a zero-byte file behind.
        let bytes = media::message_media_file(&client, source).await?;

        // Where to put it is the host's question, not the core's: a save
        // panel on macOS, an export sheet on iOS, a fixed path in a test.
        let Some(path) = picker.save_file(&filename).await else {
            return Ok(None);
        };

        tokio::fs::write(&path, &bytes)
            .await
            .map_err(|e| CoreError::Protocol(format!("could not write {}: {e}", path.display())))?;

        Ok(Some(path.display().to_string()))
    }

    /// A media message's whole file, fetched, decrypted and put in `dir`, for
    /// a host that opens, previews or shares files by path: QuickLook on
    /// iOS, a content URI on Android. `Ok(None)` when `event_id` is not a
    /// media message in the focused room.
    ///
    /// `dir` is the host's to choose and to clear (a cache folder the system
    /// may purge, emptied at sign-out): these are decrypted copies of what may
    /// be encrypted messages. A file already there is not fetched again; see
    /// [`media::store_media_file`].
    pub async fn media_file(
        &self,
        event_id: &str,
        dir: &std::path::Path,
    ) -> CoreResult<Option<media::MediaFile>> {
        let client = self.require_client().await?;
        let parsed_event_id =
            EventId::parse(event_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let Some((source, filename, mimetype)) =
            self.focused.media_descriptor(&parsed_event_id).await?
        else {
            return Ok(None);
        };
        let path = media::store_media_file(dir, event_id, &filename, || {
            media::message_media_file(&client, source)
        })
        .await?;
        let size = tokio::fs::metadata(&path)
            .await
            .map(|meta| meta.len())
            .unwrap_or_default();
        Ok(Some(media::MediaFile {
            path: path.display().to_string(),
            filename,
            mimetype,
            size,
        }))
    }

    /// An `m.audio`'s file, fetched (and decrypted, in an encrypted room, by
    /// the SDK's media API from the keys on the event's own source) and made
    /// playable for this host. `Ok(None)` when `event_id` is not an audio
    /// message in the focused room.
    ///
    /// `opus_in_caf` is the host saying its player reads Opus only from CAF
    /// (AVFoundation; a WebKit without Ogg). See `core::audio::playable_audio`.
    /// The SDK's media store caches the download, so a second play of the
    /// same note costs a remux of a few kilobytes and no network.
    pub async fn audio_playable(
        &self,
        event_id: &str,
        opus_in_caf: bool,
    ) -> CoreResult<Option<crate::audio::PlayableAudio>> {
        let client = self.require_client().await?;
        let parsed_event_id =
            EventId::parse(event_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let Some((source, declared)) = self.focused.audio_source(&parsed_event_id).await? else {
            return Ok(None);
        };
        let bytes = media::message_media_file(&client, source).await?;
        // The remux walks every packet; off the runtime's worker threads.
        let playable = tokio::task::spawn_blocking(move || {
            crate::audio::playable_audio(bytes, declared.as_deref(), opus_in_caf)
        })
        .await
        .map_err(|e| CoreError::Protocol(format!("could not prepare that audio: {e}")))??;
        Ok(Some(playable))
    }

    pub async fn media_fetch(&self, event_id: &str) -> CoreResult<Option<String>> {
        let client = self.require_client().await?;
        let parsed_event_id =
            EventId::parse(event_id).map_err(|e| CoreError::Protocol(e.to_string()))?;

        let Some(source) = self.focused.media_source(&parsed_event_id).await? else {
            return Ok(None);
        };

        media::message_media_thumbnail(&client, source).await
    }

    /// Builds `room_id`'s [`RoomInfoDto`] — name, topic, canonical alias,
    /// alt aliases, room id and joined member list — for the room-info
    /// panel.
    ///
    /// **Not focus-checked**, unlike the timeline commands in
    /// `core::commands`. That guard exists because a *write* that resolved
    /// against "whatever room is current" could send to the wrong room after
    /// a switch the caller lost a race against. This is a read, and it names
    /// the room it wants: `get_room` answers about that room or about no
    /// room, so there is no room it could act on by mistake.
    ///
    /// It used to take the guard anyway, on the argument that a stale panel
    /// would show one room's members under another room's header. That is a
    /// host-side bug about which room the panel *asks* about, and refusing
    /// the answer does not fix it — it converts it into "Couldn't load".
    /// Which is what shipped: an iPad showed `NotReady` for a room that was
    /// open on screen, and `RoomChanged` after a switch with the panel up.
    /// The panel keeping up with the room is the host's job, and the host
    /// now does it.
    ///
    /// Fails with [`CoreError::Protocol`] when `room_id` does not parse or
    /// names a room this account is not in.
    pub async fn room_info(&self, room_id: &str) -> CoreResult<RoomInfoDto> {
        let client = self.require_client().await?;

        let parsed_room_id =
            RoomId::parse(room_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let room = client
            .get_room(&parsed_room_id)
            .ok_or_else(|| CoreError::Protocol("unknown room".into()))?;

        room_info::build_room_info(&room).await
    }

    /// How loudly `room_id` may interrupt.
    ///
    /// [`NotificationMode::Default`] *unsets* this room's own rule rather
    /// than writing the account default into it, which is what makes the
    /// setting reversible: a room set to Default follows the account
    /// afterwards, instead of being frozen at whatever the default happened
    /// to be on the day it was chosen.
    pub async fn set_room_notification_mode(
        &self,
        room_id: &str,
        mode: crate::room_info::NotificationMode,
    ) -> CoreResult<()> {
        use crate::room_info::NotificationMode;
        use matrix_sdk::notification_settings::RoomNotificationMode;

        let client = self.require_client().await?;
        let parsed_room_id =
            RoomId::parse(room_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let settings = client.notification_settings().await;

        let result = match mode {
            NotificationMode::Default => {
                settings
                    .delete_user_defined_room_rules(&parsed_room_id)
                    .await
            }
            NotificationMode::AllMessages => {
                settings
                    .set_room_notification_mode(&parsed_room_id, RoomNotificationMode::AllMessages)
                    .await
            }
            NotificationMode::MentionsOnly => {
                settings
                    .set_room_notification_mode(
                        &parsed_room_id,
                        RoomNotificationMode::MentionsAndKeywordsOnly,
                    )
                    .await
            }
            NotificationMode::Muted => {
                settings
                    .set_room_notification_mode(&parsed_room_id, RoomNotificationMode::Mute)
                    .await
            }
        };
        result.map_err(|e| CoreError::Protocol(e.to_string()))
    }

    /// Pin or unpin `room_id` — Matrix's `m.favourite` room tag.
    ///
    /// A tag rather than anything local, so a room pinned here is pinned in
    /// Element too. See [`crate::room_info::RoomInfoDto::pinned`].
    /// Ask the homeserver to push this account's notifications to a gateway,
    /// for this device. See `core::push`.
    pub async fn register_pusher(
        &self,
        registration: &crate::push::PushRegistration,
    ) -> CoreResult<()> {
        let client = self.require_client().await?;
        // A new device token replaces the old one rather than joining it:
        // APNs refuses a stale token, and the homeserver would keep trying it.
        if let Some(previous) = self.stored_pusher()? {
            if previous != crate::push::pusher_ids(registration) {
                self.remove_pusher(&client).await;
            }
        }
        client
            .pusher()
            .set(crate::push::pusher_for(registration), false)
            .await
            .map_err(|e| CoreError::Network(e.to_string()))?;
        self.store.set(
            KEY_PUSHER,
            &crate::push::encode_ids(&crate::push::pusher_ids(registration)),
        )?;
        // Every launch that registers a pusher (the host does so once it is
        // signed in, whether by login or restore) also makes sure the
        // homeserver will not push what is not news. Best effort and bounded:
        // a pusher without the rules still works — the extension's quiet line
        // covers what they would have stopped.
        match tokio::time::timeout(
            std::time::Duration::from_secs(10),
            self.ensure_quiet_push_rules(),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::warn!(error = %e, "could not install the quiet push rules"),
            Err(_) => tracing::warn!("installing the quiet push rules timed out"),
        }
        Ok(())
    }

    /// Makes sure this account's push rules keep quiet events — reactions,
    /// edits, AgentPod turn cards, the legacy permission/gate companions —
    /// from being pushed at all. See `core::push::quiet_push_rules`.
    ///
    /// Idempotent: reads the account's rules from the homeserver (not the
    /// possibly unsynced local copy) and sends only the ones missing or out
    /// of date, so a second call sends nothing. Touches only rules under
    /// `dev.supermessage.quiet.`, and leaves one of those alone if somebody
    /// disabled it. Returns how many were written.
    ///
    /// Covers **unencrypted** events only: the homeserver cannot read an
    /// encrypted event's type.
    pub async fn ensure_quiet_push_rules(&self) -> CoreResult<usize> {
        use matrix_sdk::ruma::api::client::push::{get_pushrules_all, set_pushrule};
        use matrix_sdk::ruma::push::NewPushRule;

        let client = self.require_client().await?;
        let current = client
            .send(get_pushrules_all::v3::Request::new())
            .await
            .map_err(|e| CoreError::Network(e.to_string()))?
            .global;
        let missing = crate::push::quiet_rules_to_install(&current);
        for rule in &missing {
            client
                .send(set_pushrule::v3::Request::new(NewPushRule::Override(
                    rule.clone(),
                )))
                .await
                .map_err(|e| CoreError::Network(e.to_string()))?;
        }
        Ok(missing.len())
    }

    /// Stop pushing this account's notifications to this device.
    ///
    /// What [`Self::logout`] does first, exposed for a host that wants push
    /// off without signing out. A no-op when nothing was registered.
    pub async fn unregister_pusher(&self) -> CoreResult<()> {
        let client = self.require_client().await?;
        self.remove_pusher(&client).await;
        self.store.delete(KEY_PUSHER)
    }

    /// Send a Live Activity token ActivityKit issued to the hub at
    /// `gateway_url`'s origin (`crate::live_activity`), authenticated as this
    /// session. An error when the hub did not take it — the host retries.
    pub async fn register_live_activity_token(
        &self,
        gateway_url: &str,
        token: &crate::live_activity::LiveActivityToken,
    ) -> CoreResult<()> {
        let client = self.require_client().await?;
        let endpoint = crate::live_activity::endpoint_for(gateway_url)
            .ok_or_else(|| CoreError::Protocol("no https push gateway".into()))?;
        let device_id = client
            .device_id()
            .ok_or_else(|| CoreError::Protocol("no device id".into()))?
            .to_string();
        let body = crate::live_activity::register_body(token, &device_id).ok_or_else(|| {
            CoreError::Protocol(
                "not a token the hub accepts (an update token needs its activity)".into(),
            )
        })?;
        self.live_activity_call(&client, TokenVerb::Register, &endpoint, &body)
            .await?;
        let stored = self.stored_live_activity_tokens().added(
            &endpoint,
            token.kind,
            token.activity_id.as_deref(),
        );
        self.store.set(KEY_LIVE_ACTIVITY, &stored.encode())
    }

    /// Ask the hub to forget this device's token of `kind` — for an update
    /// token, the one for `activity_id` — because the activity ended.
    pub async fn unregister_live_activity_token(
        &self,
        gateway_url: &str,
        kind: crate::live_activity::LiveActivityTokenKind,
        activity_id: Option<String>,
    ) -> CoreResult<()> {
        let client = self.require_client().await?;
        let endpoint = crate::live_activity::endpoint_for(gateway_url)
            .ok_or_else(|| CoreError::Protocol("no https push gateway".into()))?;
        let device_id = client
            .device_id()
            .ok_or_else(|| CoreError::Protocol("no device id".into()))?
            .to_string();
        let body = crate::live_activity::delete_body(kind, &device_id, activity_id.as_deref())
            .ok_or_else(|| CoreError::Protocol("not an id the hub accepts".into()))?;
        self.live_activity_call(&client, TokenVerb::Delete, &endpoint, &body)
            .await?;
        let stored = self
            .stored_live_activity_tokens()
            .removed(kind, activity_id.as_deref());
        self.store.set(KEY_LIVE_ACTIVITY, &stored.encode())
    }

    fn stored_live_activity_tokens(&self) -> crate::live_activity::StoredTokens {
        let json = self.store.get(KEY_LIVE_ACTIVITY).ok().flatten();
        crate::live_activity::StoredTokens::decode(json.as_deref())
    }

    /// One authenticated call to the hub's token endpoint, bounded.
    async fn live_activity_call(
        &self,
        client: &Client,
        verb: TokenVerb,
        endpoint: &str,
        body: &serde_json::Value,
    ) -> CoreResult<()> {
        let access_token = client
            .access_token()
            .ok_or_else(|| CoreError::Protocol("no access token".into()))?;
        let http = client.http_client();
        let request = match verb {
            TokenVerb::Register => http.post(endpoint),
            TokenVerb::Delete => http.delete(endpoint),
        };
        let request = request
            .bearer_auth(access_token)
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .timeout(std::time::Duration::from_secs(15));
        let response = request
            .send()
            .await
            .map_err(|e| CoreError::Network(e.to_string()))?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(CoreError::Network(format!("the hub answered {status}")))
        }
    }

    /// Delete every Live Activity token this device registered. Best effort
    /// and bounded, like [`Self::remove_pusher`]: signing out must not hang
    /// on the hub, and a token left behind is refused by APNs once the app
    /// is gone and then deleted by the hub.
    async fn remove_live_activity_tokens(&self, client: &Client) {
        let stored = self.stored_live_activity_tokens();
        let Some(device_id) = client.device_id().map(|d| d.to_string()) else {
            return;
        };
        let removals = async {
            for entry in &stored.entries {
                let Some(body) = crate::live_activity::delete_body(
                    entry.kind,
                    &device_id,
                    entry.activity_id.as_deref(),
                ) else {
                    continue;
                };
                if let Err(e) = self
                    .live_activity_call(client, TokenVerb::Delete, &stored.endpoint, &body)
                    .await
                {
                    tracing::warn!(error = %e, "could not delete a Live Activity token");
                }
            }
        };
        if tokio::time::timeout(std::time::Duration::from_secs(5), removals)
            .await
            .is_err()
        {
            tracing::warn!("deleting this device's Live Activity tokens timed out");
        }
    }

    /// The pusher this device last registered, if any.
    fn stored_pusher(&self) -> CoreResult<Option<crate::push::StoredPusher>> {
        Ok(self
            .store
            .get(KEY_PUSHER)?
            .and_then(|json| crate::push::decode_ids(&json)))
    }

    /// Ask the homeserver to forget the stored pusher. Best effort and
    /// bounded: signing out must not hang on it, and a pusher left behind
    /// costs the gateway a rejected token, not the reader anything.
    async fn remove_pusher(&self, client: &Client) {
        let Ok(Some(stored)) = self.stored_pusher() else {
            return;
        };
        let pushers = client.pusher();
        let removal = pushers.delete(stored.into_ids());
        match tokio::time::timeout(std::time::Duration::from_secs(5), removal).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!(error = %e, "could not remove this device's pusher"),
            Err(_) => tracing::warn!("removing this device's pusher timed out"),
        }
    }

    /// Marks `room_id` read without it being open: the roster's swipe.
    ///
    /// When `room_id` is the focused room this is `FocusedTimeline::mark_read`;
    /// otherwise a receipt goes to that room's latest event (see
    /// `rooms::mark_room_read`). Returns whether a receipt was sent.
    pub async fn mark_room_read(&self, room_id: &str) -> CoreResult<bool> {
        let client = self.require_client().await?;
        if self.focused.focused_room_id().as_deref() == Some(room_id) {
            return self.focused.mark_read(room_id).await;
        }
        rooms::mark_room_read(&client, room_id).await
    }

    pub async fn set_room_pinned(&self, room_id: &str, pinned: bool) -> CoreResult<()> {
        let client = self.require_client().await?;
        let parsed_room_id =
            RoomId::parse(room_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let room = client
            .get_room(&parsed_room_id)
            .ok_or_else(|| CoreError::Protocol("unknown room".into()))?;
        room.set_is_favourite(pinned, None)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    /// Whether this account has sent in `room_id` since signing in — the
    /// acknowledgement's `sent_this_session` input.
    pub fn has_sent(&self, room_id: &str) -> bool {
        self.focused.has_sent(room_id)
    }

    /// The events the reader hid on this device (reported or hidden messages).
    /// The host keeps the ids and pushes the full set at sign-in and whenever
    /// it changes; the focused timeline then groups as if those rows were
    /// absent and marks them `hidden`.
    pub fn set_hidden_events(&self, event_ids: Vec<String>) {
        self.focused.set_hidden_events(event_ids);
    }

    /// Who is in `room_id`, for the composer and the typing line.
    ///
    /// The core fetches the people and the member ids itself (ruling 6), so a
    /// host asks one question. A room whose detail cannot be read falls back
    /// to everyone known, with no counterpart (see [`room_cast::cast_from`]).
    /// The header name and whether the room is an agent's come from its roster
    /// row, by [`crate::roster::describes_agent`]; no row means neither.
    pub async fn room_cast(&self, room_id: &str) -> CoreResult<crate::room_cast::RoomCast> {
        let everyone = self.known_people().await?;
        let members: Option<Vec<String>> = self
            .room_info(room_id)
            .await
            .ok()
            .map(|info| info.members.into_iter().map(|m| m.user_id).collect());
        let row = self
            .rooms_snapshot()
            .await
            .ok()
            .and_then(|(_, rows)| rows.into_iter().find(|r| r.room.id == room_id));
        let header_name = row.as_ref().map(|r| r.identity.name.clone());
        let is_agent_room = row.as_ref().is_some_and(crate::roster::describes_agent);
        Ok(crate::room_cast::cast_from(
            room_id,
            &everyone,
            members.as_deref(),
            header_name.as_deref(),
            is_agent_room,
        ))
    }

    /// Everyone this account shares a room with.
    ///
    /// There is no address book in Matrix, and this is the nearest honest
    /// answer to "who can I talk to" — see `core::people` for why the
    /// new-conversation screen needed one.
    ///
    /// Reads the local cache only (`members_no_sync`). A directory that
    /// blocks on a member fetch per room is a directory that appears seconds
    /// after the screen it belongs to, and every id here has already been
    /// seen in a timeline this account has read.
    pub async fn known_people(&self) -> CoreResult<Vec<crate::people::PersonDto>> {
        let client = self.require_client().await?;
        let me = client
            .user_id()
            .map(|id| id.to_string())
            .unwrap_or_default();

        let mut seen: std::collections::HashMap<String, crate::people::PersonDto> =
            std::collections::HashMap::new();
        for room in client.joined_rooms() {
            let Ok(members) = room
                .members_no_sync(matrix_sdk::RoomMemberships::JOIN)
                .await
            else {
                continue;
            };
            for member in members {
                let user_id = member.user_id().to_string();
                if user_id == me {
                    continue;
                }
                // First sighting wins. A member's display name can differ
                // per room, and re-projecting on every sighting would make
                // the directory's order depend on which room synced last.
                seen.entry(user_id.clone()).or_insert_with(|| {
                    let avatar = member.avatar_url().map(|url| url.to_string());
                    crate::people::project_person_parts(
                        &user_id,
                        member.display_name(),
                        avatar.as_deref(),
                    )
                });
            }
        }

        Ok(crate::people::arrange(seen.into_values().collect()))
    }

    /// The room this account already shares with `user_id` alone, if there is
    /// one.
    ///
    /// Checked before creating: starting a second conversation with an agent
    /// every time the reader taps its name leaves a roster full of rooms with
    /// the same name and the history in whichever one they used last.
    ///
    /// Joined membership only, and exactly two of them — a room with a third
    /// participant is a group, not this conversation, even if it happens to
    /// contain the right person.
    pub async fn direct_room_with(&self, user_id: &str) -> CoreResult<Option<String>> {
        let client = self.require_client().await?;
        let me = client
            .user_id()
            .map(|id| id.to_string())
            .unwrap_or_default();

        for room in client.joined_rooms() {
            let Ok(members) = room
                .members_no_sync(matrix_sdk::RoomMemberships::JOIN)
                .await
            else {
                continue;
            };
            if members.len() != 2 {
                continue;
            }
            let ids: Vec<String> = members.iter().map(|m| m.user_id().to_string()).collect();
            if ids.contains(&me) && ids.iter().any(|id| id == user_id) {
                return Ok(Some(room.room_id().to_string()));
            }
        }
        Ok(None)
    }

    /// Who this app is signed in as, and where.
    ///
    /// Exists because nothing showed it. A console that can act on someone's
    /// behalf should be able to say whose behalf that is, and the screen that
    /// answers it is also the only sensible home for signing out.
    pub async fn account(&self) -> CoreResult<crate::dto::AccountDto> {
        let client = self.require_client().await?;
        Ok(crate::dto::AccountDto {
            user_id: client
                .user_id()
                .map(|id| id.to_string())
                .unwrap_or_default(),
            homeserver: client.homeserver().to_string(),
        })
    }

    /// The Accounts origin this account links to (`account_link::accounts_origin`),
    /// or `None` when there is none and the host shows no link row.
    pub async fn account_link_origin(
        &self,
        accounts_url: Option<&str>,
    ) -> CoreResult<Option<String>> {
        let client = self.require_client().await?;
        let user = client
            .user_id()
            .map(|id| id.to_string())
            .unwrap_or_default();
        Ok(crate::account_link::accounts_origin(&user, accounts_url))
    }

    /// Whether this account's Accounts already has it linked
    /// (`account_link::is_linked`). `false` when there is no Accounts to ask,
    /// without asking the homeserver for anything, and on any failure.
    pub async fn account_linked(&self, accounts_url: Option<&str>) -> CoreResult<bool> {
        let client = self.require_client().await?;
        let user = client
            .user_id()
            .map(|id| id.to_string())
            .unwrap_or_default();
        let Some(origin) = crate::account_link::accounts_origin(&user, accounts_url) else {
            return Ok(false);
        };
        Ok(crate::account_link::is_linked(&client, &origin).await)
    }

    /// Mints an OpenID token for this account and returns the Accounts page
    /// that takes it, the token in the fragment. The token goes nowhere else.
    pub async fn account_link_url(&self, accounts_url: Option<&str>) -> CoreResult<String> {
        let client = self.require_client().await?;
        let user = client
            .user_id()
            .map(|id| id.to_string())
            .unwrap_or_default();
        let origin =
            crate::account_link::accounts_origin(&user, accounts_url).ok_or_else(|| {
                CoreError::Refused("This account has no Super Jackfruit account to link to.".into())
            })?;
        let token = crate::account_link::request_link_token(&client).await?;
        Ok(crate::account_link::link_url(&origin, &token))
    }

    /// Who invited this account to `room_id`, named the way everything else
    /// names people.
    ///
    /// Asked per room, on demand, rather than carried on every roster row:
    /// `Room::inviter` is an async lookup and the roster projects
    /// synchronously over every room on every diff. Only one invitation is
    /// ever on screen, so the one that is can afford to ask.
    ///
    /// `None` is a normal outcome — a room that is not an invitation, or one
    /// whose inviter the homeserver has not told us about yet.
    pub async fn room_inviter(&self, room_id: &str) -> CoreResult<Option<String>> {
        let client = self.require_client().await?;
        let parsed = RoomId::parse(room_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let Some(room) = client.get_room(&parsed) else {
            return Ok(None);
        };
        // `invite_details` errors for a room that is not an invitation, which
        // is a normal thing to ask about and not worth reporting as a failure.
        let Ok(invite) = room.invite_details().await else {
            return Ok(None);
        };
        // The display name when the homeserver has told us one, the user id
        // otherwise — a name we cannot resolve is still better than silence.
        let raw = invite
            .inviter
            .as_ref()
            .and_then(|member| member.display_name().map(str::to_string))
            .unwrap_or_else(|| invite.inviter_id.to_string());
        Ok(Some(crate::display_name::sender_label(&raw)))
    }

    /// Accepts an invitation to `room_id`.
    ///
    /// Issue #1: every bridged agent room arrives as an invitation, and
    /// until this existed there was no way to act on one — the client built
    /// for rooms whose other occupants are agents could not enter a single
    /// one of them.
    ///
    /// Deliberately not guarded on the room's current state: `Room::join`
    /// against an already-joined room is a no-op the homeserver answers
    /// happily, and a double-click on Accept is not an error worth
    /// reporting. What it must not do is silently succeed when the
    /// homeserver refuses — a failed join is returned, so the invitation
    /// stays on screen rather than the row quietly turning into a room the
    /// account is not in.
    /// Creates a room and returns its id.
    ///
    /// `invite` is a list of user ids to invite at creation rather than
    /// afterwards, because that is the only place the DM flag can be set — the
    /// same reason AgentPod's bridge creates its agent rooms that way.
    ///
    /// `is_direct` decides which half of a client's list this lands in. A room
    /// with one other person in it is a DM, and a client that files it as a
    /// group room is one where thirty agent conversations bury the three group
    /// rooms that matter.
    pub async fn create_room(
        &self,
        name: &str,
        invite: &[String],
        is_direct: bool,
    ) -> CoreResult<String> {
        let client = self.require_client().await?;

        let mut request = CreateRoomRequest::new();
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            request.name = Some(trimmed.to_string());
        }
        request.is_direct = is_direct;
        request.preset = Some(if is_direct {
            RoomPreset::TrustedPrivateChat
        } else {
            RoomPreset::PrivateChat
        });
        request.invite = invite
            .iter()
            .filter_map(|id| UserId::parse(id).ok())
            .collect();

        // Encrypted from birth, or not at all.
        //
        // Matrix has no un-encrypt: `m.room.encryption` can be set once and
        // never removed, so it goes in the creation request or the room stays
        // in the clear forever. Retro-fitting it onto an existing room is the
        // one thing this must never do.
        //
        // **Except when an agent is invited.** An agent reads its room through
        // the AgentPod bridge, and only bridge-mode agents can do that today —
        // the fourteen harness-mode agents run their own Matrix client with
        // encryption switched off, and a room encrypted around one of those is
        // a room it cannot read, silently and permanently. supermessage cannot
        // tell the two apart from here, so it declines to encrypt any room it
        // is inviting an agent into. Agent DMs are created by the bridge
        // itself, not here, so this costs nothing today and stops a mistake
        // that could not be undone. Remove it once harness agents have E2EE.
        if encrypt_from_birth(invite) {
            request.initial_state = vec![InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any()];
        }

        let room = client
            .create_room(request)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;

        Ok(room.room_id().to_string())
    }

    /// Joins a room by id **or alias** — `#agentpod_missions:id.agentpod.dev`
    /// is the shape an operator is actually given.
    ///
    /// Separate from [`Self::join_room`], which accepts an invitation to a room
    /// the client already knows about: this one reaches a room it has never
    /// seen, which is a different request to the homeserver and a different
    /// failure when it is refused.
    pub async fn join_room_by_alias(&self, alias_or_id: &str) -> CoreResult<String> {
        let client = self.require_client().await?;
        let target = RoomOrAliasId::parse(alias_or_id.trim())
            .map_err(|e| CoreError::Protocol(e.to_string()))?;

        let room = client
            .join_room_by_id_or_alias(&target, &[])
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;

        Ok(room.room_id().to_string())
    }

    /// Invites `user_id` to `room_id`.
    pub async fn invite_user(&self, room_id: &str, user_id: &str) -> CoreResult<()> {
        let client = self.require_client().await?;
        let parsed_room_id =
            RoomId::parse(room_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let parsed_user_id =
            UserId::parse(user_id.trim()).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let room = client
            .get_room(&parsed_room_id)
            .ok_or_else(|| CoreError::Protocol("unknown room".into()))?;

        room.invite_user_by_id(&parsed_user_id)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    pub async fn join_room(&self, room_id: &str) -> CoreResult<()> {
        let client = self.require_client().await?;
        let parsed_room_id =
            RoomId::parse(room_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let room = client
            .get_room(&parsed_room_id)
            .ok_or_else(|| CoreError::Protocol("unknown room".into()))?;

        room.join()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    /// Declines an invitation to `room_id`, or leaves a room already joined.
    ///
    /// One call for both, because Matrix has one: declining an invitation
    /// *is* `POST /leave`. The webview distinguishes them in its wording
    /// (`Decline` on an invitation) rather than in the protocol.
    ///
    /// The room does not disappear from the roster as a result — the room
    /// list is filtered with `new_filter_non_left`, so the SDK drops it on
    /// the next sync, which is the diff the roster is already built to fold
    /// in.
    pub async fn leave_room(&self, room_id: &str) -> CoreResult<()> {
        // Forgotten even if the leave fails: a retry or a rejoin starts the
        // room's "sent this session" afresh, and nothing here can fail.
        self.focused.forget_sent(room_id);
        let client = self.require_client().await?;
        let parsed_room_id =
            RoomId::parse(room_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let room = client
            .get_room(&parsed_room_id)
            .ok_or_else(|| CoreError::Protocol("unknown room".into()))?;

        room.leave()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    // ── Block and report (issue #60) ────────────────────────────────────────
    //
    // Thin: every rule lives in `core::safety`. Kept together so the whole
    // safety surface reads as one block here and in the FFI.

    /// Blocks `user_id` — adds them to `m.ignored_user_list`. Their messages
    /// stop reaching this account in every room, on every device. An agent
    /// can be blocked like anyone else; it keeps running.
    ///
    /// The homeserver echoes the new list back on the next sync, which is
    /// when [`crate::event::CoreEvent::IgnoredUsers`] fires and every
    /// timeline is cleared and refilled without them.
    pub async fn ignore_user(&self, user_id: &str) -> CoreResult<()> {
        let client = self.require_client().await?;
        safety::ignore_user(&client, user_id).await
    }

    /// Unblocks `user_id`. A no-op when they were not blocked.
    pub async fn unignore_user(&self, user_id: &str) -> CoreResult<()> {
        let client = self.require_client().await?;
        safety::unignore_user(&client, user_id).await
    }

    /// Everyone this account has blocked, named — for the account screen's
    /// "Blocked users" list. See [`safety::blocked_users`].
    pub async fn blocked_users(&self) -> CoreResult<Vec<crate::room_info::RoomMemberDto>> {
        let client = self.require_client().await?;
        safety::blocked_users(&client).await
    }

    /// Reports one message to the homeserver's administrator. `reason` may
    /// be empty; see [`safety::REPORT_REASON_MAX_CHARS`] for its limit.
    pub async fn report_event(
        &self,
        room_id: &str,
        event_id: &str,
        reason: &str,
    ) -> CoreResult<()> {
        let client = self.require_client().await?;
        safety::report_event(&client, room_id, event_id, reason).await
    }

    /// Reports a room — joined or only invited to.
    pub async fn report_room(&self, room_id: &str, reason: &str) -> CoreResult<()> {
        let client = self.require_client().await?;
        safety::report_room(&client, room_id, reason).await
    }

    /// Reports a person or an agent.
    pub async fn report_user(&self, user_id: &str, reason: &str) -> CoreResult<()> {
        let client = self.require_client().await?;
        safety::report_user(&client, user_id, reason).await
    }

    /// Fetches a room member's avatar as a `data:` URI, given the raw
    /// `mxc://` URI already carried on their `RoomInfoDto` member entry (see
    /// [`Self::room_info`]).
    ///
    /// A thin wrapper over [`media::avatar_thumbnail`] — the exact same
    /// authenticated-media fetch [`Self::room_avatar`] already uses for a
    /// room's own avatar, called directly on the mxc URI the room-info panel
    /// already has, rather than a second fetch path. Unlike
    /// [`Self::room_avatar`], there is no resolution step to do first: a
    /// member's avatar mxc URI (when they have one) is already the right
    /// answer, with no hero/two-person fallback chain to walk — that
    /// chain exists only because a *room's* avatar can be implicit, not a
    /// member's.
    ///
    /// **Not room-scoped or focus-checked**, deliberately: like
    /// [`Self::room_avatar`]/[`Self::media_fetch`], this fetches a resource
    /// named explicitly by the caller (an mxc URI, not "whichever room is
    /// current"), so there is no ambient "ran against the wrong room"
    /// failure mode for a room switch to trigger — unlike [`Self::room_info`]
    /// above, which shows an entire room's identity under a header and so
    /// does take that guard.
    pub async fn member_avatar(&self, mxc_uri: &str) -> CoreResult<Option<String>> {
        let client = self.require_client().await?;
        media::avatar_thumbnail(&client, mxc_uri).await
    }

    /// Builds a `Client` against `homeserver`, backed by the encrypted store
    /// at [`Self::store_path`]. Used identically by [`Self::login`] and
    /// [`Self::restore`] so the two can never diverge on where the store
    /// lives.
    ///
    /// "Encrypted" here means what matrix-sdk-sqlite 0.18 actually does: a
    /// plain SQLite file whose keys and values are individually
    /// AEAD-encrypted with `matrix_sdk_store_encryption::StoreCipher`,
    /// derived from the passphrase below. It is **not** SQLCipher — the file
    /// itself is an ordinary readable SQLite database; what it contains is
    /// ciphertext. The passphrase is held in the OS keyring, so the security
    /// property (state, message history and crypto keys are encrypted at
    /// rest) is the one §2 of the design spec asked for.
    ///
    /// `oauth` builds it to refresh its own tokens: an OAuth access token is
    /// short-lived by design, and a request answered `M_UNKNOWN_TOKEN` is
    /// refreshed and retried. A password client is built as it always was.
    async fn build_client(&self, homeserver: &str, oauth: bool) -> CoreResult<Client> {
        self.build_client_at(homeserver, oauth, self.store_path())
            .await
    }

    /// [`Self::build_client`] over the store at `store`: a new device's,
    /// while the old device's store is still the active one.
    async fn build_client_at(
        &self,
        homeserver: &str,
        oauth: bool,
        store: PathBuf,
    ) -> CoreResult<Client> {
        // Before any TLS is constructed — see core::tls.
        tls::install_ring_provider();
        let passphrase = load_or_create_passphrase(self.store.as_ref())?;
        let builder = Client::builder();
        let builder = if oauth {
            builder.handle_refresh_tokens()
        } else {
            builder
        };
        builder
            .homeserver_url(homeserver)
            .sqlite_store(store, Some(&passphrase))
            // Multi-process, under this process's own name — see
            // [`Self::for_process`]. It is also what makes the `SyncService`
            // safe beside the extension: its encryption sync takes this lock
            // around every iteration (`matrix-sdk-ui` 0.18,
            // `EncryptionSyncService::next_sync_with_lock`), so the two never
            // write the crypto store at once.
            .cross_process_store_config(CrossProcessLockConfig::multi_process(self.process.clone()))
            // Encryption is set up at login rather than asked for later.
            //
            // `auto_enable_cross_signing` is what makes this account's devices
            // *verifiable* — without it every login publishes a device nobody
            // can check, which is the state this app was in: eighteen devices
            // on one account, none of them signed. It needs an auth the SDK can
            // replay, and this app logs in with a password, so it qualifies.
            //
            // `auto_enable_backups` puts the room keys in server-side backup,
            // encrypted under a recovery key. Without it, a phone that is lost
            // takes every conversation on it, and `AfterDecryptionFailure`
            // means a key is fetched exactly when something cannot be read
            // rather than downloading the whole backup on sight.
            .with_encryption_settings(EncryptionSettings {
                auto_enable_cross_signing: true,
                auto_enable_backups: true,
                backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
            })
            .build()
            .await
            .map_err(|e| CoreError::Network(e.to_string()))
    }

    /// How recovery stands for this account.
    pub async fn recovery_state(&self) -> CoreResult<String> {
        let client = self.require_client().await?;
        Ok(recovery::state_of(&client).to_string())
    }

    /// Turn recovery on, returning the key to show the user once.
    pub async fn enable_recovery(&self) -> CoreResult<String> {
        let client = self.require_client().await?;
        recovery::enable(&client).await
    }

    /// Use a recovery key on this device.
    pub async fn recover_with_key(&self, recovery_key: &str) -> CoreResult<()> {
        let client = self.require_client().await?;
        recovery::recover(&client, recovery_key).await
    }

    /// Set recovery up at sign-in if this account has none.
    ///
    /// Returns the key to show once, or `None` when there was nothing to do.
    pub async fn ensure_recovery(&self) -> CoreResult<Option<String>> {
        let client = self.require_client().await?;
        recovery::ensure(&client).await
    }

    /// Throw the old identity away and start again, returning the new key.
    ///
    /// Destructive; see `recovery::reset`.
    pub async fn reset_recovery(&self, password: &str) -> CoreResult<String> {
        let client = self.require_client().await?;
        recovery::reset(&client, password).await
    }

    /// Where the encrypted store lives on disk: `store` under the data
    /// directory, unless an OAuth session signed in again as a new device
    /// and its store is the one beside it ([`KEY_STORE_DIR`]).
    fn store_path(&self) -> PathBuf {
        let name = self
            .store
            .get(KEY_STORE_DIR)
            .ok()
            .flatten()
            .filter(|name| is_store_dir_name(name))
            .unwrap_or_else(|| STORE_DIR.to_owned());
        self.data_dir.join(name)
    }

    /// Removes every encrypted store directory from disk: the active one and
    /// any a new device left beside it. Tolerant of none existing, so
    /// logging out when nothing was ever written stays a safe no-op.
    fn remove_store(&self) -> CoreResult<()> {
        remove_dir(&self.store_path())?;
        let Ok(entries) = std::fs::read_dir(&self.data_dir) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            if entry.file_name().to_str().is_some_and(is_store_dir_name) {
                remove_dir(&entry.path())?;
            }
        }
        Ok(())
    }
}

/// Returns the passphrase for the SDK's encrypted stores, generating and
/// persisting one on first use.
///
/// Must return the *same* passphrase across calls: generating a fresh one on
/// each launch would orphan the existing encrypted store and silently lose
/// all local state.
fn load_or_create_passphrase(store: &dyn SecretStore) -> CoreResult<String> {
    if let Some(existing) = store.get(KEY_STORE_PASSPHRASE)? {
        return Ok(existing);
    }

    let passphrase = generate_passphrase();
    store.set(KEY_STORE_PASSPHRASE, &passphrase)?;
    Ok(passphrase)
}

/// Whether a room being created now should be encrypted from birth.
///
/// Encrypted unless an agent is being invited. An agent reads its room through
/// the AgentPod bridge, and only bridge-mode agents can do that today: the
/// harness-mode ones run their own Matrix client with encryption switched off,
/// and a room encrypted around one of those is a room it cannot read, silently
/// and permanently. Nothing here can tell the two apart, and `m.room.encryption`
/// cannot be undone, so the safe half of the guess is the only one available.
///
/// Costs nothing today: agent DMs are created by the bridge, not by this app.
/// Delete this rule once harness agents have E2EE.
pub(crate) fn encrypt_from_birth(invite: &[String]) -> bool {
    !invite.iter().any(|id| id.starts_with("@agent_"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemoryStore;

    #[test]
    fn a_room_with_no_agent_in_it_is_encrypted_from_birth() {
        assert!(encrypt_from_birth(&[]));
        assert!(encrypt_from_birth(&["@rakesh:id.agentpod.dev".to_string()]));
    }

    #[test]
    fn a_room_that_invites_an_agent_is_left_in_the_clear() {
        // Not a preference — a room encrypted around a harness-mode agent is
        // one that agent can never read, and `m.room.encryption` has no undo.
        assert!(!encrypt_from_birth(&[
            "@agent_ganesha:id.agentpod.dev".to_string()
        ]));
        assert!(!encrypt_from_birth(&[
            "@rakesh:id.agentpod.dev".to_string(),
            "@agent_59099bf1:id.agentpod.dev".to_string(),
        ]));
    }

    #[test]
    fn a_user_merely_named_like_an_agent_elsewhere_does_not_disarm_it() {
        // The prefix is anchored: `@agent_` starts the localpart or it does not
        // count. A homeserver called `agent_pod.example` is not an agent.
        assert!(encrypt_from_birth(&[
            "@rakesh:agent_pod.example".to_string()
        ]));
        assert!(encrypt_from_birth(&[
            "@not_agent_x:id.agentpod.dev".to_string()
        ]));
    }

    #[tokio::test]
    async fn require_client_reports_not_ready_before_login() {
        let session = Session::new(
            std::env::temp_dir().join("sm-test"),
            Box::new(MemoryStore::default()),
        );
        let err = session.require_client().await.unwrap_err();
        assert_eq!(err.kind(), "notReady");
    }

    #[tokio::test]
    async fn the_store_passphrase_is_generated_once_and_reused() {
        let store = MemoryStore::default();
        let first = super::load_or_create_passphrase(&store).unwrap();
        let second = super::load_or_create_passphrase(&store).unwrap();
        assert_eq!(
            first, second,
            "a new passphrase would orphan the existing encrypted store"
        );
    }

    #[tokio::test]
    async fn restore_reports_false_when_nothing_was_ever_logged_in() {
        let session = Session::new(
            std::env::temp_dir().join("sm-test-never-logged-in"),
            Box::new(MemoryStore::default()),
        );
        assert!(!session.restore().await.unwrap());
    }

    #[tokio::test]
    async fn logout_without_a_prior_login_is_a_safe_no_op() {
        let session = Session::new(
            std::env::temp_dir().join("sm-test-logout-noop"),
            Box::new(MemoryStore::default()),
        );
        session.logout().await.unwrap();
        assert!(session.client().await.is_none());
    }

    // --- OAuth 2.0 ------------------------------------------------------

    /// A secret store a test can read after handing it to a `Session`.
    #[derive(Clone, Default)]
    struct SharedStore(Arc<MemoryStore>);

    impl SecretStore for SharedStore {
        fn get(&self, key: &str) -> CoreResult<Option<String>> {
            self.0.get(key)
        }
        fn set(&self, key: &str, value: &str) -> CoreResult<()> {
            self.0.set(key, value)
        }
        fn delete(&self, key: &str) -> CoreResult<()> {
            self.0.delete(key)
        }
    }

    #[derive(Default)]
    struct RecordingSink(std::sync::Mutex<Vec<crate::event::CoreEvent>>);

    impl EventSink for RecordingSink {
        fn emit(&self, event: crate::event::CoreEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    fn temp_data_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("sm-{name}-{}", rand::random::<u64>()))
    }

    /// A session whose store already holds an OAuth session with refreshable
    /// tokens (`mock_prev_session_tokens_with_refresh`), as an earlier run
    /// would have left it.
    async fn session_with_stored_oauth(
        server: &matrix_sdk::test_utils::mocks::MatrixMockServer,
        name: &str,
    ) -> (Session, SharedStore) {
        use matrix_sdk::test_utils::client::mock_prev_session_tokens_with_refresh;
        use matrix_sdk::test_utils::client::oauth::mock_session;

        let store = SharedStore::default();
        let seed = server.client_builder().unlogged().build().await;
        seed.oauth()
            .restore_session(
                mock_session(mock_prev_session_tokens_with_refresh()),
                matrix_sdk::store::RoomLoadSettings::default(),
            )
            .await
            .unwrap();
        OAuthAuth.persist(&seed, &store).await.unwrap();
        store.set(KEY_HOMESERVER_URL, &server.uri()).unwrap();
        let session = Session::new(temp_data_dir(name), Box::new(store.clone()));
        (session, store)
    }

    #[tokio::test]
    async fn login_options_follow_what_the_homeserver_advertises() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;

        tls::install_ring_provider();
        let with = MatrixMockServer::new().await;
        with.mock_versions().ok().mount().await;
        with.oauth().mock_server_metadata().ok().mount().await;
        let without = MatrixMockServer::new().await;
        without.mock_versions().ok().mount().await;
        let session = Session::new(temp_data_dir("options"), Box::new(MemoryStore::default()));

        let both = session.login_options(&with.uri()).await.unwrap();
        let password_only = session.login_options(&without.uri()).await.unwrap();

        assert!(both.password && both.oauth);
        assert!(password_only.password && !password_only.oauth);
    }

    #[tokio::test]
    async fn an_oauth_sign_in_persists_the_session_with_its_client_id_and_restores_it() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;

        tls::install_ring_provider();
        let server = MatrixMockServer::new().await;
        server.mock_versions().ok().mount().await;
        server.oauth().mock_server_metadata().ok().mount().await;
        server
            .oauth()
            .mock_registration()
            .ok()
            .expect(1)
            .mount()
            .await;
        server.oauth().mock_token().ok().expect(1).mount().await;
        server.mock_who_am_i().ok().mount().await;
        let store = SharedStore::default();
        // A password session from an earlier sign-in must not outlive this one.
        store.set(KEY_SESSION, "{}").unwrap();
        let session = Session::new(temp_data_dir("oauth-sign-in"), Box::new(store.clone()));
        let redirect = "http://127.0.0.1:4567/";

        let url = session.oauth_start(&server.uri(), redirect).await.unwrap();

        // Authorization code with PKCE, back to the redirect it registered.
        let url = url::Url::parse(&url).unwrap();
        let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["response_type"], "code");
        assert_eq!(query["client_id"], "test_client_id");
        assert_eq!(query["redirect_uri"], redirect);
        assert_eq!(query["code_challenge_method"], "S256");
        assert!(!query["code_challenge"].is_empty());

        session
            .oauth_finish(&format!(
                "{redirect}?code=the-code&state={}",
                query["state"]
            ))
            .await
            .unwrap();

        let stored: serde_json::Value =
            serde_json::from_str(&store.get(KEY_OAUTH_SESSION).unwrap().unwrap()).unwrap();
        assert_eq!(stored["client_id"], "test_client_id");
        assert_eq!(stored["user_id"], "@joe:example.org");
        assert_eq!(stored["access_token"], "1234");
        assert_eq!(stored["refresh_token"], "ZYXWV");
        assert_eq!(store.get(KEY_HOMESERVER_URL).unwrap(), Some(server.uri()));
        assert_eq!(store.get(KEY_SESSION).unwrap(), None);

        // The next launch restores through OAuth, client id and all.
        assert!(session.restore().await.unwrap());
        let client = session.client().await.unwrap();
        assert!(oauth::is_oauth(&client));
        assert_eq!(
            client.oauth().client_id().unwrap().as_str(),
            "test_client_id"
        );
        assert_eq!(client.user_id().unwrap().as_str(), "@joe:example.org");

        session.logout().await.unwrap();
        assert_eq!(store.get(KEY_OAUTH_SESSION).unwrap(), None);
    }

    #[tokio::test]
    async fn a_refused_authorization_ends_the_attempt_with_an_auth_error() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;

        tls::install_ring_provider();
        let server = MatrixMockServer::new().await;
        server.mock_versions().ok().mount().await;
        server.oauth().mock_server_metadata().ok().mount().await;
        server.oauth().mock_registration().ok().mount().await;
        let store = SharedStore::default();
        let session = Session::new(temp_data_dir("oauth-denied"), Box::new(store.clone()));
        let redirect = "http://127.0.0.1:4567/";
        let url = session.oauth_start(&server.uri(), redirect).await.unwrap();
        let state = url::Url::parse(&url)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();

        let err = session
            .oauth_finish(&format!("{redirect}?error=access_denied&state={state}"))
            .await
            .unwrap_err();

        assert_eq!(err.kind(), "auth");
        assert!(session.client().await.is_none());
        assert_eq!(store.get(KEY_OAUTH_SESSION).unwrap(), None);
        // The attempt is over: finishing again has nothing to finish.
        let again = session
            .oauth_finish(&format!("{redirect}?code=c&state={state}"))
            .await
            .unwrap_err();
        assert_eq!(again.kind(), "notReady");
    }

    #[tokio::test]
    async fn an_expired_oauth_token_is_refreshed_and_the_new_tokens_are_stored() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;

        tls::install_ring_provider();
        let server = MatrixMockServer::new().await;
        server.mock_versions().ok().mount().await;
        server.oauth().mock_server_metadata().ok().mount().await;
        // The stored access token is no longer accepted...
        server
            .mock_who_am_i()
            .expect_access_token("prev-access-token")
            .error_unknown_token(false)
            .expect(1)
            .mount()
            .await;
        // ...the refresh token is, once, and the request is retried with the
        // new access token.
        server.oauth().mock_token().ok().expect(1).mount().await;
        server.mock_who_am_i().ok().expect(1).mount().await;
        let (session, store) = session_with_stored_oauth(&server, "oauth-refresh").await;
        assert!(session.restore().await.unwrap());

        session.client().await.unwrap().whoami().await.unwrap();

        let tokens = oauth::stored_tokens(&store).unwrap().unwrap();
        assert_eq!(tokens.access_token, "1234");
        assert_eq!(tokens.refresh_token.as_deref(), Some("ZYXWV"));
    }

    #[tokio::test]
    async fn a_refused_refresh_tells_the_host_the_session_is_signed_out() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;

        tls::install_ring_provider();
        let server = MatrixMockServer::new().await;
        server.mock_versions().ok().mount().await;
        server.oauth().mock_server_metadata().ok().mount().await;
        server
            .mock_who_am_i()
            .expect_access_token("prev-access-token")
            .error_unknown_token(true)
            .mount()
            .await;
        server
            .oauth()
            .mock_token()
            .invalid_grant()
            .expect(1)
            .mount()
            .await;
        let (session, store) = session_with_stored_oauth(&server, "oauth-401").await;
        assert!(session.restore().await.unwrap());

        let payload = refuse_and_watch(&session).await;

        assert_eq!(payload.state, "signed_out");
        // The server still has the device: signing in again keeps it.
        assert_eq!(payload.message.as_deref(), Some("keeps_device"));
        assert_eq!(session.reauth(), Some(Reauth { keeps_device: true }));
        assert_eq!(
            session.connection_state().await.message.as_deref(),
            Some("keeps_device")
        );
        // Nothing was signed out: the session, its store and its client wait
        // for the person to sign in again.
        assert!(session.client().await.is_some());
        assert!(oauth::has_stored_session(&store).unwrap());
    }

    /// Lets the active client's next request be refused past refreshing, and
    /// returns what the expiry watch told the host.
    async fn refuse_and_watch(session: &Session) -> crate::sync::ConnectionPayload {
        let client = session.client().await.unwrap();
        let sink = Arc::new(RecordingSink::default());
        let watch = oauth::spawn_expiry_watch(&client, sink.clone(), Arc::clone(&session.reauth));

        assert!(client.whoami().await.is_err());
        tokio::time::timeout(std::time::Duration::from_secs(5), watch)
            .await
            .expect("the watch must hear the refused refresh")
            .unwrap();

        let events = sink.0.lock().unwrap();
        let [crate::event::CoreEvent::Connection(payload)] = events.as_slice() else {
            panic!("expected one connection event, got {events:?}");
        };
        payload.clone()
    }

    #[tokio::test]
    async fn a_device_the_refused_refresh_removed_is_asked_for_as_a_new_one() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;

        tls::install_ring_provider();
        let server = MatrixMockServer::new().await;
        server.mock_versions().ok().mount().await;
        server.oauth().mock_server_metadata().ok().mount().await;
        // The request that started it: the access token had only expired...
        server
            .mock_who_am_i()
            .expect_access_token("prev-access-token")
            .error_unknown_token(true)
            .up_to_n_times(1)
            .mount()
            .await;
        // ...but the refresh token presented next had been spent already, and
        // the server removed the device for it (tuwunel's `reuse_revoke`).
        // Asked afresh, the token is now unknown, with no soft logout.
        server
            .mock_who_am_i()
            .expect_access_token("prev-access-token")
            .error_unknown_token(false)
            .mount()
            .await;
        server
            .oauth()
            .mock_token()
            .invalid_grant()
            .expect(1)
            .mount()
            .await;
        let (session, _store) = session_with_stored_oauth(&server, "oauth-removed").await;
        assert!(session.restore().await.unwrap());

        let payload = refuse_and_watch(&session).await;

        assert_eq!(payload.state, "signed_out");
        assert_eq!(payload.message.as_deref(), Some("new_device"));
        assert_eq!(
            session.reauth(),
            Some(Reauth {
                keeps_device: false
            })
        );
    }

    /// `whoami` as the stored session's user (`mock_session_meta`), which
    /// is what the SDK checks a sign-in again against.
    fn whoami_as(user_id: &str) -> wiremock::ResponseTemplate {
        wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "user_id": user_id,
            "device_id": "DEVICEID",
        }))
    }

    /// `keys/query` listing the stored session's device with `ed25519`, or
    /// listing nothing.
    fn own_keys(ed25519: Option<&str>) -> wiremock::ResponseTemplate {
        let devices = match ed25519 {
            Some(key) => serde_json::json!({ "DEVICEID": {
                "user_id": "@example:localhost",
                "device_id": "DEVICEID",
                "algorithms": ["m.olm.v1.curve25519-aes-sha2", "m.megolm.v1.aes-sha2"],
                "keys": { "ed25519:DEVICEID": key, "curve25519:DEVICEID": "c" },
                "signatures": {},
            }}),
            None => serde_json::json!({}),
        };
        wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "device_keys": { "@example:localhost": devices },
            "failures": {},
        }))
    }

    /// The query of the URL `oauth_reauth_start` returned.
    fn query_of(url: &str) -> std::collections::HashMap<String, String> {
        url::Url::parse(url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    /// The device the authorization URL's MSC2967 scope names.
    fn scoped_device(query: &std::collections::HashMap<String, String>) -> String {
        query["scope"]
            .split(' ')
            .find_map(|scope| scope.split_once(":device:").map(|(_, id)| id.to_owned()))
            .expect("the sign-in must name a device")
    }

    /// A server for signing in again: the first sign-in's metadata, no
    /// registration (the stored client id is used again), `exchanges` code
    /// exchanges.
    async fn reauth_server(exchanges: u64) -> matrix_sdk::test_utils::mocks::MatrixMockServer {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;

        tls::install_ring_provider();
        let server = MatrixMockServer::new().await;
        server.mock_versions().ok().mount().await;
        server.oauth().mock_server_metadata().ok().mount().await;
        server
            .oauth()
            .mock_registration()
            .ok()
            .expect(0)
            .mount()
            .await;
        server
            .oauth()
            .mock_token()
            .ok()
            .expect(exchanges)
            .mount()
            .await;
        server
    }

    const REDIRECT: &str = "http://127.0.0.1:4567/";

    #[tokio::test]
    async fn signing_in_again_keeps_the_device_its_keys_and_the_registered_client() {
        let server = reauth_server(1).await;
        server
            .mock_who_am_i()
            .respond_with(whoami_as("@example:localhost"))
            .mount()
            .await;
        let (session, store) = session_with_stored_oauth(&server, "reauth-same").await;
        assert!(session.restore().await.unwrap());
        let before = session.client().await.unwrap();
        let key = before.encryption().ed25519_key().await.unwrap();
        server
            .mock_query_keys()
            .respond_with(own_keys(Some(&key)))
            .mount()
            .await;
        session.set_reauth(Some(Reauth { keeps_device: true }));

        let url = session.oauth_reauth_start(REDIRECT).await.unwrap();

        let query = query_of(&url);
        assert_eq!(query["client_id"], "test_client_id");
        assert_eq!(query["redirect_uri"], REDIRECT);
        assert_eq!(
            scoped_device(&query),
            "DEVICEID",
            "the same device is asked for"
        );
        assert!(!session.pending_mode_is_new_device());

        let outcome = session
            .oauth_reauth_finish(&format!("{REDIRECT}?code=c&state={}", query["state"]))
            .await
            .unwrap();

        assert_eq!(outcome, ReauthOutcome::KeptDevice);
        assert_eq!(session.reauth(), None);
        let after = session.client().await.unwrap();
        assert_eq!(after.device_id().unwrap().as_str(), "DEVICEID");
        // The same crypto store: the same identity, so history it decrypted
        // stays decryptable and nobody has to verify it again.
        assert_eq!(after.encryption().ed25519_key().await, Some(key));
        let stored: serde_json::Value =
            serde_json::from_str(&store.get(KEY_OAUTH_SESSION).unwrap().unwrap()).unwrap();
        assert_eq!(stored["client_id"], "test_client_id");
        assert_eq!(stored["device_id"], "DEVICEID");
        assert_eq!(stored["access_token"], "1234");
        assert_eq!(stored["refresh_token"], "ZYXWV");
        assert_eq!(store.get(KEY_STORE_DIR).unwrap(), None);
    }

    #[tokio::test]
    async fn a_device_found_empty_after_signing_in_again_is_dropped_and_asked_for_anew() {
        let server = reauth_server(1).await;
        server
            .mock_who_am_i()
            .respond_with(whoami_as("@example:localhost"))
            .mount()
            .await;
        // The server made the device again, without the keys it had.
        server
            .mock_query_keys()
            .respond_with(own_keys(None))
            .mount()
            .await;
        let (session, store) = session_with_stored_oauth(&server, "reauth-empty").await;
        assert!(session.restore().await.unwrap());
        session.set_reauth(Some(Reauth { keeps_device: true }));
        let url = session.oauth_reauth_start(REDIRECT).await.unwrap();
        let state = query_of(&url)["state"].clone();

        let outcome = session
            .oauth_reauth_finish(&format!("{REDIRECT}?code=c&state={state}"))
            .await
            .unwrap();

        assert_eq!(outcome, ReauthOutcome::DeviceRemoved);
        assert_eq!(
            session.reauth(),
            Some(Reauth {
                keeps_device: false
            })
        );
        // The empty device's tokens were never kept, nor left on the client.
        // (Revoking them is best effort, and needs an https server.)
        let tokens = oauth::stored_tokens(&store).unwrap().unwrap();
        assert_eq!(tokens.access_token, "prev-access-token");
        let client = session.client().await.unwrap();
        assert_eq!(client.access_token().as_deref(), Some("prev-access-token"));
        assert_eq!(client.device_id().unwrap().as_str(), "DEVICEID");
        // The next attempt makes a new device.
        session.oauth_reauth_start(REDIRECT).await.unwrap();
        assert!(session.pending_mode_is_new_device());
    }

    #[tokio::test]
    async fn someone_else_signing_in_again_is_refused_and_their_tokens_dropped() {
        let server = reauth_server(1).await;
        server
            .mock_who_am_i()
            .respond_with(whoami_as("@mallory:localhost"))
            .mount()
            .await;
        let (session, store) = session_with_stored_oauth(&server, "reauth-other").await;
        assert!(session.restore().await.unwrap());
        session.set_reauth(Some(Reauth { keeps_device: true }));
        let url = session.oauth_reauth_start(REDIRECT).await.unwrap();
        let state = query_of(&url)["state"].clone();

        let err = session
            .oauth_reauth_finish(&format!("{REDIRECT}?code=c&state={state}"))
            .await
            .unwrap_err();

        assert_eq!(err.kind(), "auth");
        assert!(err.to_string().contains("@example:localhost"), "{err}");
        assert_eq!(
            session.reauth(),
            Some(Reauth { keeps_device: true }),
            "still waiting for its owner"
        );
        let tokens = oauth::stored_tokens(&store).unwrap().unwrap();
        assert_eq!(tokens.access_token, "prev-access-token");
        // The SDK put the other account's tokens on the client before it
        // refused them; nothing may be sent with them.
        let client = session.client().await.unwrap();
        assert_eq!(client.access_token().as_deref(), Some("prev-access-token"));
        assert_eq!(client.user_id().unwrap().as_str(), "@example:localhost");
    }

    #[tokio::test]
    async fn signing_in_again_without_the_device_makes_a_new_one_beside_the_old_store() {
        let server = reauth_server(1).await;
        server
            .mock_who_am_i()
            .respond_with(whoami_as("@example:localhost"))
            .mount()
            .await;
        let (session, store) = session_with_stored_oauth(&server, "reauth-new").await;
        assert!(session.restore().await.unwrap());
        let old_store = session.data_dir.join(STORE_DIR);
        assert!(old_store.exists());
        session.set_reauth(Some(Reauth {
            keeps_device: false,
        }));

        let url = session.oauth_reauth_start(REDIRECT).await.unwrap();

        let query = query_of(&url);
        assert_eq!(
            query["client_id"], "test_client_id",
            "registered once, used again"
        );
        let device = scoped_device(&query);
        assert_ne!(device, "DEVICEID", "a new device is asked for");
        let new_store = session.data_dir.join(format!("store-{device}"));
        assert!(new_store.exists(), "the new device gets a store of its own");
        // Until the sign-in is done, the old session is untouched.
        assert_eq!(
            session
                .client()
                .await
                .unwrap()
                .device_id()
                .unwrap()
                .as_str(),
            "DEVICEID"
        );

        let outcome = session
            .oauth_reauth_finish(&format!("{REDIRECT}?code=c&state={}", query["state"]))
            .await
            .unwrap();

        assert_eq!(outcome, ReauthOutcome::NewDevice);
        assert_eq!(session.reauth(), None);
        let client = session.client().await.unwrap();
        assert_eq!(client.device_id().unwrap().as_str(), device);
        assert_eq!(client.user_id().unwrap().as_str(), "@example:localhost");
        assert_eq!(
            client.oauth().client_id().unwrap().as_str(),
            "test_client_id"
        );
        assert_eq!(
            store.get(KEY_STORE_DIR).unwrap(),
            Some(format!("store-{device}"))
        );
        assert_eq!(session.store_path(), new_store);
        assert!(!old_store.exists(), "the removed device's store goes");
        let stored: serde_json::Value =
            serde_json::from_str(&store.get(KEY_OAUTH_SESSION).unwrap().unwrap()).unwrap();
        assert_eq!(stored["device_id"], device.as_str());

        // The next launch opens the new device's store.
        drop(client);
        let relaunched = Session::new(session.data_dir.clone(), Box::new(store.clone()));
        assert_eq!(relaunched.store_path(), new_store);
        // And signing out removes every store.
        session.logout().await.unwrap();
        assert!(!new_store.exists());
        assert_eq!(store.get(KEY_STORE_DIR).unwrap(), None);
    }

    #[tokio::test]
    async fn abandoning_a_new_device_removes_its_store_and_keeps_the_session_waiting() {
        let server = reauth_server(0).await;
        let (session, _store) = session_with_stored_oauth(&server, "reauth-abandon").await;
        assert!(session.restore().await.unwrap());
        session.set_reauth(Some(Reauth {
            keeps_device: false,
        }));
        let url = session.oauth_reauth_start(REDIRECT).await.unwrap();
        let new_store = session
            .data_dir
            .join(format!("store-{}", scoped_device(&query_of(&url))));
        assert!(new_store.exists());

        session.oauth_abort().await;

        assert!(!new_store.exists());
        assert!(session.data_dir.join(STORE_DIR).exists());
        assert_eq!(
            session
                .client()
                .await
                .unwrap()
                .device_id()
                .unwrap()
                .as_str(),
            "DEVICEID"
        );
        assert_eq!(
            session.reauth(),
            Some(Reauth {
                keeps_device: false
            })
        );
    }

    #[tokio::test]
    async fn a_password_session_cannot_be_signed_in_again_through_oauth() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        tls::install_ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/_matrix/client/versions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "versions": ["r0.6.0"],
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/_matrix/client/r0/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "abc123",
                "device_id": "GHTYAJCE",
                "user_id": "@alice:localhost",
            })))
            .mount(&server)
            .await;
        let session = Session::new(
            temp_data_dir("password-reauth"),
            Box::new(MemoryStore::default()),
        );
        session
            .login(&server.uri(), "alice", "hunter2")
            .await
            .unwrap();

        let err = session.oauth_reauth_start(REDIRECT).await.unwrap_err();

        assert_eq!(err.kind(), "auth");
    }

    #[test]
    fn only_a_store_directory_this_session_names_is_opened() {
        assert!(is_store_dir_name("store"));
        assert!(is_store_dir_name("store-ABCDEFGHIJ"));
        for name in ["store-", "store-../x", "../store", "store-a/b", "other", ""] {
            assert!(!is_store_dir_name(name), "{name}");
        }
        let store = SharedStore::default();
        store.set(KEY_STORE_DIR, "../elsewhere").unwrap();
        let session = Session::new(PathBuf::from("/data"), Box::new(store));
        assert_eq!(session.store_path(), PathBuf::from("/data/store"));
    }

    #[tokio::test]
    async fn a_password_sign_in_replaces_a_stored_oauth_session() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        tls::install_ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/_matrix/client/versions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "versions": ["r0.6.0"],
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/_matrix/client/r0/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "abc123",
                "device_id": "GHTYAJCE",
                "user_id": "@alice:localhost",
            })))
            .mount(&server)
            .await;
        let store = SharedStore::default();
        store.set(KEY_OAUTH_SESSION, "{}").unwrap();
        let session = Session::new(
            temp_data_dir("password-over-oauth"),
            Box::new(store.clone()),
        );

        session
            .login(&server.uri(), "alice", "hunter2")
            .await
            .unwrap();

        assert_eq!(store.get(KEY_OAUTH_SESSION).unwrap(), None);
        assert!(store.get(KEY_SESSION).unwrap().is_some());
        assert!(session.restore().await.unwrap());
        assert!(!oauth::is_oauth(&session.client().await.unwrap()));
    }

    #[tokio::test]
    async fn login_then_restore_reuse_the_same_encrypted_store() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        tls::install_ring_provider();
        let server = MockServer::start().await;

        // The client negotiates the API version before it can pick a login
        // path (r0 vs v3); without this mock the request never gets sent.
        Mock::given(method("GET"))
            .and(path("/_matrix/client/versions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "versions": ["r0.6.0"],
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/_matrix/client/r0/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "abc123",
                "device_id": "GHTYAJCE",
                "user_id": "@alice:localhost",
            })))
            .mount(&server)
            .await;

        let data_dir =
            std::env::temp_dir().join(format!("sm-session-test-{}", rand::random::<u64>()));
        let session = Session::new(data_dir.clone(), Box::new(MemoryStore::default()));

        session
            .login(&server.uri(), "alice", "hunter2")
            .await
            .unwrap();

        // The predicate `restore_and_start`'s idempotence guard reads. A
        // login leaves the session active, so the redundant
        // `restore_session` the webview fires on `/`'s mount right after
        // `/login` navigates there short-circuits instead of building a
        // second `Client` and a second set of streams — see
        // `Session::restore_and_start`.
        assert!(
            session.is_active().await,
            "a completed login must leave the session active"
        );

        // `login` installs the client but starts no streams, which is
        // exactly the shape a *failed* `start_streams` would leave behind.
        // The idempotence guard must not read that as a healthy session:
        // if it did, the redundant `restore_session` would short-circuit and
        // the user would sit in a logged-in UI with dead sync and an empty
        // room list, recoverable only by signing out.
        assert!(
            !session.is_running().await,
            "a client with no streams behind it must not count as running"
        );

        // A genuine app-relaunch would build a brand new `Session` reading
        // the same persisted secrets; `restore` always builds a brand new
        // `Client` regardless of instance, so calling it here on the same
        // `Session` exercises exactly the same code path.
        let restored = session.restore().await.unwrap();
        assert!(
            restored,
            "restore must succeed using the homeserver persisted at login"
        );
        assert_eq!(
            session
                .client()
                .await
                .unwrap()
                .user_id()
                .map(|id| id.to_string()),
            Some("@alice:localhost".to_string()),
        );

        // The load-bearing assertion: exactly one store directory exists.
        // If `login` and `restore` ever computed different store paths this
        // would find two, catching the regression the shared `build_client`
        // helper is meant to prevent.
        let entries: Vec<_> = std::fs::read_dir(&data_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            entries,
            vec![std::ffi::OsString::from("store")],
            "login and restore must build the encrypted store at the same path"
        );

        // `logout`'s server-side call 404s against this mock (no endpoint
        // registered for it), which must not stop local state from clearing.
        session.logout().await.unwrap();
        assert!(
            session.client().await.is_none(),
            "logout must drop the active client even when the server call fails"
        );
        assert!(
            !session.is_active().await,
            "logout must leave the session inactive, so the next restore actually restores"
        );

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn the_session_can_say_who_it_is_signed_in_as() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // Nothing in the app showed this, and `signOut` was unreachable
        // because there was no screen to put it on.
        tls::install_ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/_matrix/client/versions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "versions": ["r0.6.0"],
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/_matrix/client/r0/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "abc123",
                "device_id": "GHTYAJCE",
                "user_id": "@alice:localhost",
            })))
            .mount(&server)
            .await;

        let data_dir = std::env::temp_dir().join(format!("sm-account-{}", rand::random::<u64>()));
        let session = Session::new(data_dir.clone(), Box::new(MemoryStore::default()));
        session
            .login(&server.uri(), "alice", "hunter2")
            .await
            .unwrap();

        let account = session.account().await.unwrap();
        assert_eq!(account.user_id, "@alice:localhost");
        assert!(
            account
                .homeserver
                .contains(&server.address().port().to_string()),
            "the homeserver should be the one signed in to, got {}",
            account.homeserver
        );

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn asking_who_we_are_before_signing_in_is_not_ready() {
        let session = Session::new(
            std::env::temp_dir().join("sm-account-none"),
            Box::new(MemoryStore::default()),
        );
        assert!(matches!(session.account().await, Err(CoreError::NotReady)));
    }

    /// Mutation seen failing: `room_cast` not asking `known_people` (an empty
    /// list instead) fails the `NotReady` match.
    #[tokio::test]
    async fn room_cast_without_a_session_is_not_ready() {
        let session = Session::new(
            std::env::temp_dir().join("sm-cast-none"),
            Box::new(MemoryStore::default()),
        );
        assert!(matches!(
            session.room_cast("!r:x").await,
            Err(CoreError::NotReady)
        ));
    }

    /// Review Focus 3.
    ///
    /// Mutation seen failing: removing `self.turns.clear()` from `logout`
    /// leaves the snapshot `Some`.
    #[tokio::test]
    async fn logout_forgets_every_turn() {
        let session = Session::new(
            std::env::temp_dir().join("sm-turns-logout"),
            Box::new(MemoryStore::default()),
        );
        seed_turn(&session);
        assert!(session.turn("!r:x").is_some());
        let _ = session.logout().await;
        assert_eq!(session.turn("!r:x"), None);
    }

    /// Mutation seen failing (run): removing `self.stop_send_watch().await`
    /// from `logout` fails this at `session.send_watch.read().await.is_none()`.
    #[tokio::test]
    async fn logout_stops_the_send_watch() {
        let session = Session::new(
            std::env::temp_dir().join("sm-send-watch-logout"),
            Box::new(MemoryStore::default()),
        );
        // Stands in for the watcher `start_streams` would have started.
        let task = tokio::spawn(std::future::pending::<()>());
        let watch = task.abort_handle();
        *session.send_watch.write().await = Some(task);
        let _ = session.logout().await;
        assert!(session.send_watch.read().await.is_none());
        assert!(watch.is_finished(), "logout left the send watch running");
    }

    /// Mutation seen failing (run): removing `self.stop_turn_sweep().await` from
    /// `logout` fails this at `session.turn_sweep.read().await.is_none()`.
    #[tokio::test]
    async fn logout_stops_the_turn_sweeper() {
        let session = Session::new(
            std::env::temp_dir().join("sm-turns-logout-sweep"),
            Box::new(MemoryStore::default()),
        );
        // Stands in for the sweeper `start_streams` would have started.
        let task = tokio::spawn(std::future::pending::<()>());
        let watch = task.abort_handle();
        *session.turn_sweep.write().await = Some(task);
        assert!(!watch.is_finished());
        let _ = session.logout().await;
        assert!(session.turn_sweep.read().await.is_none());
        assert!(watch.is_finished(), "logout left the sweeper running");
    }

    /// Mutation seen failing: removing `self.turns.clear()` from `login`
    /// leaves the snapshot `Some` (the login itself fails: no server).
    #[tokio::test]
    async fn a_fresh_login_starts_with_no_turns() {
        let session = Session::new(
            std::env::temp_dir().join("sm-turns-login"),
            Box::new(MemoryStore::default()),
        );
        seed_turn(&session);
        let _ = session.login("http://127.0.0.1:1", "u", "p").await;
        assert_eq!(session.turn("!r:x"), None);
    }

    /// Mutation seen failing: removing `self.turns.clear()` from `restore`
    /// leaves the snapshot `Some` (nothing is stored, so it returns false).
    #[tokio::test]
    async fn a_restore_starts_with_no_turns() {
        let session = Session::new(
            std::env::temp_dir().join("sm-turns-restore"),
            Box::new(MemoryStore::default()),
        );
        seed_turn(&session);
        let _ = session.restore().await;
        assert_eq!(session.turn("!r:x"), None);
    }

    /// The residual race: a handler of the old sign-in's client, running after
    /// the account signed out and in again, must not feed the new book.
    ///
    /// Mutation seen failing: removing the generation bump in `TurnBook::clear`
    /// lets the late input land and the snapshot is `Some`.
    #[tokio::test]
    async fn a_late_event_from_the_old_sign_in_cannot_feed_the_new_one() {
        let session = Session::new(
            std::env::temp_dir().join("sm-turns-race"),
            Box::new(MemoryStore::default()),
        );
        // What `start_streams` hands `live::listen` for the first sign-in.
        let old_generation = session.turns.generation();
        let _ = session.logout().await;
        let _ = session.login("http://127.0.0.1:1", "u", "p").await;
        let late = session.turns.apply_in(
            old_generation,
            "!r:x",
            crate::turns::TurnInput::Answer {
                seq: 9,
                done: false,
                at_ms: 1,
            },
        );
        assert!(!late.accepted);
        assert_eq!(session.turn("!r:x"), None);
    }

    fn seed_turn(session: &Session) {
        session.turns.apply(
            "!r:x",
            crate::turns::TurnInput::Answer {
                seq: 1,
                done: false,
                at_ms: 1,
            },
        );
    }

    /// Mutation seen failing: removing the `clear_sent()` call in `logout`
    /// leaves `has_sent` true.
    #[tokio::test]
    async fn signing_out_forgets_every_room_sent_in() {
        let session = Session::new(
            std::env::temp_dir().join("sm-sent-logout"),
            Box::new(MemoryStore::default()),
        );
        session.focused_timeline().note_sent("!r:x");
        assert!(session.has_sent("!r:x"));
        let _ = session.logout().await;
        assert!(!session.has_sent("!r:x"));
    }

    /// Mutation seen failing: removing the `clear_sent()` call at the top of
    /// `login` leaves `has_sent` true (the login itself fails: no server).
    #[tokio::test]
    async fn a_fresh_login_starts_with_no_room_sent_in() {
        let session = Session::new(
            std::env::temp_dir().join("sm-sent-login"),
            Box::new(MemoryStore::default()),
        );
        session.focused_timeline().note_sent("!r:x");
        let _ = session.login("http://127.0.0.1:1", "u", "p").await;
        assert!(!session.has_sent("!r:x"));
    }

    /// Mutation seen failing: removing the `clear_hidden_events()` call in
    /// `logout` leaves the id hidden for the next account.
    #[tokio::test]
    async fn signing_out_forgets_the_hidden_events() {
        let session = Session::new(
            std::env::temp_dir().join("sm-hidden-logout"),
            Box::new(MemoryStore::default()),
        );
        session.set_hidden_events(vec!["$e".into()]);
        assert!(session.focused_timeline().is_hidden("$e"));
        let _ = session.logout().await;
        assert!(!session.focused_timeline().is_hidden("$e"));
    }

    /// Mutation seen failing: removing the call at the top of `login`.
    #[tokio::test]
    async fn a_fresh_login_starts_with_nothing_hidden() {
        let session = Session::new(
            std::env::temp_dir().join("sm-hidden-login"),
            Box::new(MemoryStore::default()),
        );
        session.set_hidden_events(vec!["$e".into()]);
        let _ = session.login("http://127.0.0.1:1", "u", "p").await;
        assert!(!session.focused_timeline().is_hidden("$e"));
    }

    /// Mutation seen failing: removing the call at the top of `restore`.
    #[tokio::test]
    async fn a_restore_starts_with_nothing_hidden() {
        let session = Session::new(
            std::env::temp_dir().join("sm-hidden-restore"),
            Box::new(MemoryStore::default()),
        );
        session.set_hidden_events(vec!["$e".into()]);
        let _ = session.restore().await;
        assert!(!session.focused_timeline().is_hidden("$e"));
    }

    /// Mutation seen failing: removing the `forget_sent` call in `leave_room`
    /// leaves `has_sent` true (the leave itself fails with `NotReady` here).
    #[tokio::test]
    async fn leaving_a_room_forgets_that_it_was_sent_in() {
        let session = Session::new(
            std::env::temp_dir().join("sm-sent-leave"),
            Box::new(MemoryStore::default()),
        );
        session.focused_timeline().note_sent("!r:x");
        session.focused_timeline().note_sent("!keep:x");
        assert!(session.leave_room("!r:x").await.is_err());
        assert!(!session.has_sent("!r:x"));
        assert!(session.has_sent("!keep:x"));
    }

    /// Marking a room read needs an account; signed out it refuses and says
    /// why, rather than looking like a room that was already read.
    ///
    /// Mutation seen failing (run): returning `Ok(false)` at the top of
    /// `mark_room_read`, before `require_client`, fails this test with
    /// `no account, no receipt: false`.
    #[tokio::test]
    async fn marking_a_room_read_without_a_session_is_not_ready() {
        let session = Session::new(
            std::env::temp_dir().join("sm-mark-read-signed-out"),
            Box::new(MemoryStore::default()),
        );
        let err = session
            .mark_room_read("!r:x")
            .await
            .expect_err("no account, no receipt");
        assert!(matches!(err, CoreError::NotReady), "{err:?}");
    }

    #[tokio::test]
    async fn room_info_does_not_depend_on_which_room_is_on_screen() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // Reported from an iPad: opening the room-info panel showed
        // "Couldn't load — NotReady", and after switching rooms with it open,
        // "RoomChanged(requested: ..., focused: ...)".
        //
        // Both were the same fault. `room_info` asked `verify_focus` whether
        // the room being *asked about* is the room being *looked at*, but
        // `build_room_info` never touches the focused timeline — it reads
        // members, topic and aliases off the `Room` that `get_room` returns.
        // The check bought nothing and coupled a read-only query to the
        // timeline's state, so any disagreement between the panel and the
        // detail pane became a failure to load.
        //
        // The room below is not synced, so a *correct* implementation cannot
        // answer — but it must fail because the room is unknown, having got
        // as far as looking it up, rather than because nothing is focused.
        tls::install_ring_provider();
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/_matrix/client/versions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "versions": ["r0.6.0"],
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/_matrix/client/r0/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "abc123",
                "device_id": "GHTYAJCE",
                "user_id": "@alice:localhost",
            })))
            .mount(&server)
            .await;

        let data_dir =
            std::env::temp_dir().join(format!("sm-roominfo-focus-{}", rand::random::<u64>()));
        let session = Session::new(data_dir.clone(), Box::new(MemoryStore::default()));
        session
            .login(&server.uri(), "alice", "hunter2")
            .await
            .unwrap();

        // Nothing has ever been focused: no room is open, which is precisely
        // the state the iPad panel hit.
        let err = session
            .room_info("!nowhere:localhost")
            .await
            .expect_err("an unsynced room cannot be described");

        assert!(
            !matches!(err, CoreError::NotReady),
            "room_info refused on focus rather than looking the room up: {err:?}"
        );
        assert!(
            !matches!(err, CoreError::RoomChanged { .. }),
            "room_info still compares the asked-about room to the focused one: {err:?}"
        );

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn login_after_logout_succeeds_at_the_same_data_dir() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        tls::install_ring_provider();
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/_matrix/client/versions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "versions": ["r0.6.0"],
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/_matrix/client/r0/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "abc123",
                "device_id": "GHTYAJCE",
                "user_id": "@alice:localhost",
            })))
            .mount(&server)
            .await;

        let data_dir =
            std::env::temp_dir().join(format!("sm-session-relogin-test-{}", rand::random::<u64>()));
        let session = Session::new(data_dir.clone(), Box::new(MemoryStore::default()));

        session
            .login(&server.uri(), "alice", "hunter2")
            .await
            .unwrap();

        session.logout().await.unwrap();

        // `PasswordAuth::logout` deletes `KEY_STORE_PASSPHRASE`, so a second
        // `login` generates a *fresh* passphrase. If `logout` left the old
        // encrypted store directory in place, opening it with the new
        // passphrase fails with a `StoreCipher` `aead::Error` — `logout` must
        // wipe the store directory too, so the second login starts clean.
        session
            .login(&server.uri(), "alice", "hunter2")
            .await
            .unwrap_or_else(|e| panic!("second login after logout must succeed, got: {e:?}"));

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    // --- Answering without a room open ---------------------------------

    #[tokio::test]
    async fn a_quiet_restore_with_nothing_stored_is_false_not_an_error() {
        let session = Session::new(
            std::env::temp_dir().join("sm-answer-quiet-none"),
            Box::new(MemoryStore::default()),
        );
        assert!(!session.restore_quietly().await.unwrap());
        assert!(!session.is_active().await);
    }

    #[tokio::test]
    async fn an_answer_before_any_session_is_not_ready() {
        let session = Session::new(
            std::env::temp_dir().join("sm-answer-no-session"),
            Box::new(MemoryStore::default()),
        );
        let err = session
            .send_permission_answer("!r:localhost", "Allow once")
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::NotReady), "got {err:?}");
    }

    #[tokio::test]
    async fn a_gate_answer_is_validated_before_it_needs_a_session() {
        // The same guard order as the card's path: a bad option id is the
        // caller's bug, and must say so rather than read as "signed out".
        let session = Session::new(
            std::env::temp_dir().join("sm-answer-gate-guard"),
            Box::new(MemoryStore::default()),
        );
        let err = session
            .send_gate_decision_to("!r:localhost", "gate_1", "ship_it", None, "$g", "…")
            .await
            .unwrap_err();
        assert!(
            matches!(&err, CoreError::Protocol(m) if m.contains("ship_it")),
            "got {err:?}"
        );
    }

    /// A signed-in session over a mock homeserver that knows one joined,
    /// unencrypted room — `!r:localhost` — and accepts sends into it.
    ///
    /// No room is ever focused and no sync service is started: the room
    /// reaches the store through one `sync_once`, which is what a process
    /// woken for a notification action has on disk from its last run.
    async fn session_with_a_known_room(
        label: &str,
    ) -> (Session, wiremock::MockServer, std::path::PathBuf) {
        use matrix_sdk::config::SyncSettings;
        use wiremock::matchers::{method, path, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        tls::install_ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/_matrix/client/versions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "versions": ["r0.6.0"],
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/_matrix/client/r0/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "abc123",
                "device_id": "GHTYAJCE",
                "user_id": "@alice:localhost",
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_matrix/client/r0/sync"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "next_batch": "s1",
                "rooms": { "join": { "!r:localhost": {
                    "timeline": { "events": [], "limited": false },
                    "state": { "events": [] },
                } } },
            })))
            .mount(&server)
            .await;
        // Not encrypted: the SDK asks before its first send into a room whose
        // encryption state it has not seen.
        Mock::given(method("GET"))
            .and(path_regex(r"/rooms/.*/state/m\.room\.encryption"))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "errcode": "M_NOT_FOUND",
                "error": "no encryption",
            })))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path_regex(r"/rooms/.*/send/m\.room\.message/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "event_id": "$sent" })),
            )
            .mount(&server)
            .await;

        let data_dir =
            std::env::temp_dir().join(format!("sm-answer-{label}-{}", rand::random::<u64>()));
        let session = Session::new(data_dir.clone(), Box::new(MemoryStore::default()));
        session
            .login(&server.uri(), "alice", "hunter2")
            .await
            .unwrap();
        session
            .client()
            .await
            .unwrap()
            .sync_once(SyncSettings::default())
            .await
            .unwrap();
        (session, server, data_dir)
    }

    /// The bodies of every message the mock homeserver was sent, in order.
    async fn sent_messages(server: &wiremock::MockServer) -> Vec<serde_json::Value> {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|r| {
                r.method.as_str() == "PUT" && r.url.path().contains("/send/m.room.message/")
            })
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn a_permission_answer_lands_with_no_room_open() {
        let (session, server, data_dir) = session_with_a_known_room("permission").await;

        session
            .send_permission_answer("!r:localhost", "Allow once")
            .await
            .unwrap_or_else(|e| panic!("the answer must land with no room focused: {e:?}"));

        let sent = sent_messages(&server).await;
        assert_eq!(sent.len(), 1, "exactly one event, got {sent:?}");
        // The composer's bytes for the same text — what `send_text`, and so
        // the old notification path, put in the room.
        let composer =
            serde_json::to_value(crate::timeline::mentioning_message("Allow once", &[])).unwrap();
        assert_eq!(sent[0], composer);
        assert_eq!(
            sent[0],
            serde_json::json!({ "msgtype": "m.text", "body": "Allow once" }),
            "the hub's matcher reads the option's name as a plain message"
        );
        assert!(
            !session.is_running().await,
            "answering must not start sync behind the reader's back"
        );

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    // --- Suspension (0xdead10cc) -------------------------------------------

    /// The stores' `-shm` files. One exists exactly while some connection
    /// has its WAL database open — it is where SQLite keeps the WAL index
    /// and its locks, and the last connection to close deletes it — so none
    /// left means no connection, and no lock, is held.
    ///
    /// Polled briefly: `Client::pause` returns once the read pool reports no
    /// connections, and the last one may still be inside `sqlite3_close` on
    /// its blocking thread (a `-wal` briefly outliving its `-shm` was seen
    /// once in two runs). The wait is milliseconds; a connection still open
    /// after it is a real failure.
    async fn open_shm_files(data_dir: &std::path::Path) -> Vec<String> {
        let list = || {
            let mut found = Vec::new();
            for entry in std::fs::read_dir(data_dir.join("store")).unwrap() {
                let name = entry.unwrap().file_name().to_string_lossy().into_owned();
                if name.ends_with("-shm") {
                    found.push(name);
                }
            }
            found.sort();
            found
        };
        for _ in 0..40 {
            if list().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        list()
    }

    fn open_shm_files_now(data_dir: &std::path::Path) -> Vec<String> {
        std::fs::read_dir(data_dir.join("store"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with("-shm"))
            .collect()
    }

    /// A read that goes to the state store's SQLite rather than memory.
    async fn read_state_store(session: &Session) -> Result<(), String> {
        use matrix_sdk::store::StateStoreDataKey;
        let client = session.client().await.unwrap();
        client
            .state_store()
            .get_kv_data(StateStoreDataKey::SyncToken)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    #[tokio::test]
    async fn suspending_closes_every_store_connection() {
        let (session, _server, data_dir) = session_with_a_known_room("suspend").await;
        assert!(
            !open_shm_files_now(&data_dir).is_empty(),
            "a signed-in session has its WAL stores open"
        );
        assert!(read_state_store(&session).await.is_ok());

        session.suspend().await.unwrap();

        assert!(session.stores_closed());
        assert_eq!(
            open_shm_files(&data_dir).await,
            Vec::<String>::new(),
            "no store connection may survive a suspension"
        );
        assert!(
            read_state_store(&session).await.is_err(),
            "a closed store refuses a read rather than opening a connection"
        );
        // Idempotent: a second suspension, as a second backgrounding sends.
        session.suspend().await.unwrap();

        session.resume().await.unwrap();
        assert!(!session.stores_closed());
        assert!(
            read_state_store(&session).await.is_ok(),
            "resuming opens the stores again"
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn an_answer_after_a_suspension_reopens_the_stores_first() {
        let (session, server, data_dir) = session_with_a_known_room("suspend-answer").await;
        session.suspend().await.unwrap();

        // A notification's action in a suspended app: quiet restore, send.
        assert!(session.restore_quietly().await.unwrap());
        assert!(
            !session.stores_closed(),
            "the quiet restore reopens what the suspension closed"
        );
        session
            .send_permission_answer("!r:localhost", "Allow once")
            .await
            .unwrap_or_else(|e| panic!("the answer must land after a suspension: {e:?}"));
        assert_eq!(sent_messages(&server).await.len(), 1);
        assert!(!session.is_running().await, "and sync is not started by it");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn resuming_sync_reopens_the_stores_first() {
        let (session, _server, data_dir) = session_with_a_known_room("suspend-sync").await;
        session.suspend().await.unwrap();
        session.resume_sync().await;
        assert!(!session.stores_closed());
        assert!(read_state_store(&session).await.is_ok());
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn starting_the_streams_after_a_suspension_reopens_the_stores_first() {
        // A background launch restored quietly and was suspended; the reader
        // opens the app and the host starts the streams on that client.
        let (session, _server, data_dir) = session_with_a_known_room("suspend-start").await;
        session.suspend().await.unwrap();

        let started = session
            .restore_and_start(Arc::new(crate::event::NullSink))
            .await;

        assert!(
            !session.stores_closed(),
            "the streams must not start against closed stores ({started:?})"
        );
        assert!(read_state_store(&session).await.is_ok());
        session.stop_ignore_watch().await;
        session.stop_room_list().await;
        session.stop_sync().await;
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn suspending_with_nobody_signed_in_is_a_no_op() {
        let data_dir =
            std::env::temp_dir().join(format!("sm-suspend-none-{}", rand::random::<u64>()));
        let session = Session::new(data_dir.clone(), Box::new(MemoryStore::default()));
        session.suspend().await.unwrap();
        assert!(!session.stores_closed());
        session.resume().await.unwrap();
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn a_gate_decision_lands_with_no_room_open_and_matches_the_cards() {
        let (session, server, data_dir) = session_with_a_known_room("gate").await;

        session
            .send_gate_decision_to(
                "!r:localhost",
                "gate_4e8b",
                "request_changes",
                Some("Add a test first."),
                "$gateEvent",
                "Ship it?",
            )
            .await
            .unwrap_or_else(|e| panic!("the decision must land with no room focused: {e:?}"));

        let sent = sent_messages(&server).await;
        assert_eq!(sent.len(), 1, "exactly one event, got {sent:?}");
        assert_eq!(
            sent[0],
            serde_json::json!({
                "msgtype": "m.text",
                "body": "Requested changes — Ship it?",
                "schema_version": 1,
                "suite_event_type": "dev.superpipeline.gate.decision.v1",
                "gate_id": "gate_4e8b",
                "option_id": "request_changes",
                "comment": "Add a test first.",
                "m.relates_to": { "rel_type": "m.reference", "event_id": "$gateEvent" },
            }),
            "the wire shape AgentPod's fixture pins, byte for byte"
        );
        // And what the card's path builds for the same answer.
        assert_eq!(
            sent[0],
            crate::timeline::gate_decision_request(
                "gate_4e8b",
                "request_changes",
                Some("Add a test first."),
                "$gateEvent",
                "Ship it?",
            )
            .unwrap()
        );

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn an_answer_to_a_room_this_account_is_not_in_fails_rather_than_guessing() {
        let (session, server, data_dir) = session_with_a_known_room("unknown").await;
        let err = session
            .send_permission_answer("!elsewhere:localhost", "Allow once")
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Protocol(_)), "got {err:?}");
        assert!(sent_messages(&server).await.is_empty());
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn a_quiet_restore_keeps_the_client_it_finds() {
        let (session, _server, data_dir) = session_with_a_known_room("quiet").await;
        // A second `Client` over the same store and device is the hazard
        // `restore_and_start`'s guard exists for; a quiet restore beside a
        // live session must not build one either. Removing the stored
        // homeserver makes any rebuild observable: `restore` would find
        // nothing to restore and answer `false`.
        session.store.delete(KEY_HOMESERVER_URL).unwrap();
        assert!(
            session.restore_quietly().await.unwrap(),
            "a live client must be reused, not rebuilt from the keyring"
        );
        assert!(session.is_active().await);
        assert!(!session.is_running().await);
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    // --- Push, and a second process beside this one ----------------------

    /// A logged-in session against a mock homeserver that accepts pushers,
    /// holding the store lock as `process`.
    async fn session_for_push(
        label: &str,
        process: &str,
    ) -> (Session, wiremock::MockServer, std::path::PathBuf) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        tls::install_ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/_matrix/client/versions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "versions": ["r0.6.0"],
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/_matrix/client/r0/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "abc123",
                "device_id": "GHTYAJCE",
                "user_id": "@alice:localhost",
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/_matrix/client/r0/pushers/set"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .mount(&server)
            .await;

        let data_dir =
            std::env::temp_dir().join(format!("sm-push-{label}-{}", rand::random::<u64>()));
        let session =
            Session::for_process(data_dir.clone(), Box::new(MemoryStore::default()), process);
        session
            .login(&server.uri(), "alice", "hunter2")
            .await
            .unwrap();
        (session, server, data_dir)
    }

    fn registration(pushkey: &str) -> crate::push::PushRegistration {
        crate::push::PushRegistration {
            pushkey: pushkey.into(),
            app_id: "dev.supermessage.ios".into(),
            app_display_name: "supermessage".into(),
            device_display_name: "iPhone".into(),
            lang: "en".into(),
            gateway_url: "https://hub.agentpod.dev/_matrix/push/v1/notify".into(),
        }
    }

    /// Every `pushers/set` body the homeserver received, in order.
    async fn pusher_requests(server: &wiremock::MockServer) -> Vec<serde_json::Value> {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.url.path().ends_with("/pushers/set"))
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect()
    }

    /// A deletion is a `pushers/set` whose `kind` is null (spec §Push).
    fn is_removal(body: &serde_json::Value, pushkey: &str) -> bool {
        body["kind"].is_null() && body["pushkey"] == pushkey
    }

    #[tokio::test]
    async fn the_client_holds_the_store_lock_under_this_process_name() {
        let (session, _server, data_dir) = session_for_push("holder", NSE_PROCESS).await;
        let client = session.client().await.unwrap();
        assert_eq!(
            client.cross_process_lock_config().holder_name(),
            Some("nse")
        );
        assert_eq!(
            Session::new(data_dir.clone(), Box::new(MemoryStore::default())).process(),
            "main"
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    /// The app and the extension over one store: while one holds the crypto
    /// store lock, the other cannot take it. This is the whole of what keeps
    /// the two from ratcheting the same session at once.
    #[tokio::test]
    async fn two_processes_over_one_store_do_not_hold_its_lock_at_once() {
        let (app, _server, data_dir) = session_for_push("two", MAIN_PROCESS).await;

        // The extension: a second session over the same directory and the
        // same keychain items, as the App Group and access group give it.
        let shared = MemoryStore::default();
        for key in crate::secrets::ALL_KEYS {
            if let Some(value) = app.store.get(key).unwrap() {
                shared.set(key, &value).unwrap();
            }
        }
        let nse = Session::for_process(data_dir.clone(), Box::new(shared), NSE_PROCESS);
        assert!(nse.restore().await.unwrap());

        let app_client = app.client().await.unwrap();
        let nse_client = nse.client().await.unwrap();
        // Spun for, not tried once: the extension's restore just took and
        // released the lock, and a released lease lapses rather than being
        // handed back (`LEASE_DURATION_MS`, half a second).
        let held = app_client
            .encryption()
            .spin_lock_store(Some(3000))
            .await
            .unwrap()
            .expect("the app takes the lock");
        assert!(
            nse_client
                .encryption()
                .try_lock_store_once()
                .await
                .unwrap()
                .is_none(),
            "the extension must not get the lock the app holds"
        );
        drop(held);
        assert!(
            nse_client
                .encryption()
                .spin_lock_store(Some(3000))
                .await
                .unwrap()
                .is_some(),
            "and gets it once the app lets go"
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn signing_out_removes_this_devices_pusher() {
        let (session, server, data_dir) = session_for_push("logout", MAIN_PROCESS).await;
        session
            .register_pusher(&registration("tok-1"))
            .await
            .unwrap();
        assert!(session.store.get(KEY_PUSHER).unwrap().is_some());

        session.logout().await.unwrap();

        let requests = pusher_requests(&server).await;
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert_eq!(requests[0]["kind"], "http");
        assert!(is_removal(&requests[1], "tok-1"), "{:?}", requests[1]);
        assert_eq!(requests[1]["app_id"], "dev.supermessage.ios");
        assert_eq!(session.store.get(KEY_PUSHER).unwrap(), None);
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    /// The hub's token endpoint on `server`, answering `status`.
    async fn live_activity_hub(server: &wiremock::MockServer, status: u16) -> String {
        use wiremock::matchers::path;
        use wiremock::{Mock, ResponseTemplate};
        Mock::given(path(crate::live_activity::TOKENS_PATH))
            .respond_with(ResponseTemplate::new(status))
            .mount(server)
            .await;
        format!("{}/_matrix/push/v1/notify", server.uri())
    }

    async fn token_requests(
        server: &wiremock::MockServer,
    ) -> Vec<(String, String, serde_json::Value)> {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.url.path() == crate::live_activity::TOKENS_PATH)
            .map(|r| {
                let auth = r
                    .headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                (
                    r.method.to_string(),
                    auth,
                    serde_json::from_slice(&r.body).unwrap(),
                )
            })
            .collect()
    }

    fn la_token(
        kind: crate::live_activity::LiveActivityTokenKind,
        activity_id: Option<&str>,
    ) -> crate::live_activity::LiveActivityToken {
        crate::live_activity::LiveActivityToken {
            kind,
            token: "beef".repeat(16),
            sandbox: true,
            activity_id: activity_id.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn a_live_activity_token_goes_to_the_hub_as_this_session() {
        use crate::live_activity::LiveActivityTokenKind::{Start, Update};
        let (session, server, data_dir) = session_for_push("la-register", MAIN_PROCESS).await;
        let gateway = live_activity_hub(&server, 200).await;
        session
            .register_live_activity_token(&gateway, &la_token(Start, None))
            .await
            .unwrap();
        session
            .register_live_activity_token(&gateway, &la_token(Update, Some("act-1")))
            .await
            .unwrap();
        let requests = token_requests(&server).await;
        assert_eq!(requests.len(), 2, "{requests:?}");
        let (verb, auth, body) = &requests[0];
        assert_eq!(verb, "POST");
        assert_eq!(auth, "Bearer abc123", "the session's own access token");
        assert_eq!(
            body,
            &serde_json::json!({
                "kind": "start", "token": "beef".repeat(16), "environment": "sandbox",
                "device_id": "GHTYAJCE",
            })
        );
        assert_eq!(requests[1].2["activity_id"], "act-1");

        // An activity that ended is deleted, and forgotten.
        session
            .unregister_live_activity_token(&gateway, Update, Some("act-1".into()))
            .await
            .unwrap();
        let requests = token_requests(&server).await;
        assert_eq!(requests[2].0, "DELETE");
        assert_eq!(
            requests[2].2,
            serde_json::json!({"kind": "update", "device_id": "GHTYAJCE", "activity_id": "act-1"})
        );
        let stored = session.stored_live_activity_tokens();
        assert_eq!(stored.entries.len(), 1, "{stored:?}");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn a_token_the_hub_refuses_is_an_error_to_retry() {
        use crate::live_activity::LiveActivityTokenKind::Start;
        let (session, server, data_dir) = session_for_push("la-refused", MAIN_PROCESS).await;
        let gateway = live_activity_hub(&server, 401).await;
        let result = session
            .register_live_activity_token(&gateway, &la_token(Start, None))
            .await;
        assert!(result.is_err());
        assert!(session.stored_live_activity_tokens().entries.is_empty());
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn signing_out_deletes_this_devices_live_activity_tokens() {
        use crate::live_activity::LiveActivityTokenKind::{Start, Update};
        let (session, server, data_dir) = session_for_push("la-logout", MAIN_PROCESS).await;
        let gateway = live_activity_hub(&server, 200).await;
        session
            .register_live_activity_token(&gateway, &la_token(Start, None))
            .await
            .unwrap();
        session
            .register_live_activity_token(&gateway, &la_token(Update, Some("act-1")))
            .await
            .unwrap();

        session.logout().await.unwrap();

        let deletions: Vec<serde_json::Value> = token_requests(&server)
            .await
            .into_iter()
            .filter(|(verb, auth, _)| verb == "DELETE" && auth == "Bearer abc123")
            .map(|(_, _, body)| body)
            .collect();
        assert_eq!(
            deletions,
            vec![
                serde_json::json!({"kind": "start", "device_id": "GHTYAJCE"}),
                serde_json::json!({"kind": "update", "device_id": "GHTYAJCE", "activity_id": "act-1"}),
            ]
        );
        assert_eq!(session.store.get(KEY_LIVE_ACTIVITY).unwrap(), None);
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn a_new_device_token_replaces_the_old_pusher() {
        let (session, server, data_dir) = session_for_push("rotate", MAIN_PROCESS).await;
        session
            .register_pusher(&registration("tok-1"))
            .await
            .unwrap();
        session
            .register_pusher(&registration("tok-1"))
            .await
            .unwrap();
        session
            .register_pusher(&registration("tok-2"))
            .await
            .unwrap();

        // Registering the same token again changes nothing; a new token
        // removes the old one, and only then is added.
        let sequence: Vec<(bool, String)> = pusher_requests(&server)
            .await
            .iter()
            .map(|r| {
                (
                    r["kind"].is_null(),
                    r["pushkey"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(
            sequence,
            vec![
                (false, "tok-1".to_string()),
                (false, "tok-1".to_string()),
                (true, "tok-1".to_string()),
                (false, "tok-2".to_string()),
            ]
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    /// A homeserver whose account push rules are whatever was last PUT,
    /// listed back as a real one lists them — so a second call sees the
    /// first call's rules.
    struct PushRulesServer {
        rules: std::sync::Mutex<Vec<serde_json::Value>>,
    }

    impl wiremock::Respond for PushRulesServer {
        fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
            let path = request.url.path();
            let mut rules = self.rules.lock().unwrap();
            if request.method == wiremock::http::Method::PUT {
                let rule_id = path.rsplit('/').next().unwrap().to_string();
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                rules.retain(|r| r["rule_id"] != rule_id.as_str());
                rules.insert(
                    0,
                    serde_json::json!({
                        "rule_id": rule_id, "default": false, "enabled": true,
                        "actions": body["actions"], "conditions": body["conditions"],
                    }),
                );
                return wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({}));
            }
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "global": {
                    "override": *rules, "content": [], "room": [], "sender": [], "underride": []
                }
            }))
        }
    }

    async fn mount_push_rules(server: &wiremock::MockServer, initial: Vec<serde_json::Value>) {
        use wiremock::matchers::path_regex;
        wiremock::Mock::given(path_regex(r"^/_matrix/client/[^/]+/pushrules/"))
            .respond_with(PushRulesServer {
                rules: std::sync::Mutex::new(initial),
            })
            .mount(server)
            .await;
    }

    /// Every push-rule PUT: its path's rule id and its body.
    async fn rule_puts(server: &wiremock::MockServer) -> Vec<(String, serde_json::Value)> {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|r| {
                r.method == wiremock::http::Method::PUT && r.url.path().contains("/pushrules/")
            })
            .map(|r| {
                (
                    r.url.path().to_string(),
                    serde_json::from_slice(&r.body).unwrap(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn registering_a_pusher_installs_the_quiet_rules_once() {
        let (session, server, data_dir) = session_for_push("quiet", MAIN_PROCESS).await;
        // Somebody's own rule is already there, and must be left as it is.
        let theirs = serde_json::json!({
            "rule_id": "user.reactions", "default": false, "enabled": true,
            "actions": ["notify"],
            "conditions": [{ "kind": "event_match", "key": "type", "pattern": "m.reaction" }]
        });
        mount_push_rules(&server, vec![theirs]).await;

        session
            .register_pusher(&registration("tok-1"))
            .await
            .unwrap();
        let puts = rule_puts(&server).await;
        let paths: Vec<&str> = puts.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "/_matrix/client/r0/pushrules/global/override/dev.supermessage.quiet.reaction",
                "/_matrix/client/r0/pushrules/global/override/dev.supermessage.quiet.agentpod_turn",
                "/_matrix/client/r0/pushrules/global/override/dev.supermessage.quiet.agentpod_permission",
                "/_matrix/client/r0/pushrules/global/override/dev.supermessage.quiet.superpipeline_gate",
                "/_matrix/client/r0/pushrules/global/override/dev.supermessage.quiet.agentpod_voice_reply",
                "/_matrix/client/r0/pushrules/global/override/dev.supermessage.quiet.edit",
            ]
        );
        assert_eq!(
            puts[0].1,
            serde_json::json!({
                "actions": [],
                "conditions": [{ "kind": "event_match", "key": "type", "pattern": "m.reaction" }]
            })
        );
        assert_eq!(
            puts[5].1,
            serde_json::json!({
                "actions": [],
                "conditions": [{
                    "kind": "event_property_is",
                    "key": "content.m\\.relates_to.rel_type",
                    "value": "m.replace"
                }]
            })
        );

        // The next launch registers again, and writes nothing.
        session
            .register_pusher(&registration("tok-1"))
            .await
            .unwrap();
        assert_eq!(session.ensure_quiet_push_rules().await.unwrap(), 0);
        assert_eq!(rule_puts(&server).await.len(), 6);
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn a_homeserver_refusing_push_rules_does_not_fail_the_pusher() {
        // No push-rule endpoints at all: every call is a 404.
        let (session, server, data_dir) = session_for_push("norules", MAIN_PROCESS).await;
        session
            .register_pusher(&registration("tok-1"))
            .await
            .unwrap();
        assert!(session.store.get(KEY_PUSHER).unwrap().is_some());
        assert!(session.ensure_quiet_push_rules().await.is_err());
        assert_eq!(pusher_requests(&server).await.len(), 1);
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn signing_out_with_no_pusher_asks_the_homeserver_nothing() {
        let (session, server, data_dir) = session_for_push("none", MAIN_PROCESS).await;
        session.logout().await.unwrap();
        assert!(pusher_requests(&server).await.is_empty());
        let _ = std::fs::remove_dir_all(&data_dir);
    }
}
