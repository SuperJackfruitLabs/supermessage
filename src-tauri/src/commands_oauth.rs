//! OAuth 2.0 sign-in on the desktop: the system browser and a loopback
//! redirect (RFC 8252 §7.3).
//!
//! The core does the protocol (`supermessage_core::auth::oauth`, driven by
//! `Session::oauth_start` and `Session::oauth_finish_and_start`). What is
//! desktop-only is the browser and the redirect: a one-request HTTP server on
//! `127.0.0.1` at a port chosen per sign-in, which the client registers as
//! its redirect URI, and the person's own browser opened at the authorization
//! page. A loopback address needs nothing registered with the operating
//! system, so it works the same on macOS, Windows and Linux.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::utils::local_server::{
    LocalServerBuilder, LocalServerIpAddress, LocalServerResponse, LocalServerShutdownHandle,
};
use supermessage_core::auth::oauth::{LoginOptions, ReauthOutcome};
use supermessage_core::error::CoreError;
use supermessage_core::session::Session;
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;

use crate::host::TauriSink;

/// How long the browser has to come back before the sign-in is given up.
const WAIT_FOR_BROWSER: Duration = Duration::from_secs(10 * 60);

/// What the browser shows once it has been sent back here.
const DONE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>SuperMessage</title>\
<body style=\"font-family:system-ui;margin:4rem auto;max-width:28rem;text-align:center\">\
<p>You can close this tab and go back to SuperMessage.</p>";

/// The redirect server of the sign-in under way, so it can be cancelled.
#[derive(Default)]
pub struct OAuthLoginState(Mutex<Option<LocalServerShutdownHandle>>);

/// How `homeserver` lets people sign in: password always, OAuth when the
/// homeserver advertises it.
#[tauri::command]
pub async fn login_options(
    homeserver: String,
    session: State<'_, Session>,
) -> Result<LoginOptions, CoreError> {
    session.login_options(&homeserver).await
}

/// Signs in with OAuth 2.0: opens the homeserver's authorization page in the
/// system browser, waits for it to redirect back to a loopback address, then
/// finishes the sign-in and starts streaming, as `login` does.
///
/// Fails with an `auth` error when the person declined or cancelled, and
/// when the browser did not come back in time.
#[tauri::command]
pub async fn oauth_login(
    homeserver: String,
    app: AppHandle,
    session: State<'_, Session>,
    pending: State<'_, OAuthLoginState>,
) -> Result<(), CoreError> {
    let core: &Session = &session;
    let callback = through_browser(&app, core, &pending, |redirect| async move {
        core.oauth_start(&homeserver, &redirect).await
    })
    .await?;
    session
        .oauth_finish_and_start(&callback, Arc::new(TauriSink(app)))
        .await
}

/// Signs this session in again after the homeserver refused it (the
/// connection's `signed_out` state), through the same browser round trip as
/// [`oauth_login`]. Keeps the device when the homeserver still has it
/// (`Session::oauth_reauth_start`).
///
/// Answers how it ended: `keptDevice`, `newDevice`, or `deviceRemoved`
/// when one more sign-in is needed, for a new device.
#[tauri::command]
pub async fn oauth_reauth(
    app: AppHandle,
    session: State<'_, Session>,
    pending: State<'_, OAuthLoginState>,
) -> Result<ReauthOutcome, CoreError> {
    let core: &Session = &session;
    let callback = through_browser(&app, core, &pending, |redirect| async move {
        core.oauth_reauth_start(&redirect).await
    })
    .await?;
    session
        .oauth_reauth_finish_and_start(&callback, Arc::new(TauriSink(app)))
        .await
}

/// Listens on a loopback port, has `start` begin the sign-in with it as the
/// redirect, opens the page `start` returns in the system browser and waits
/// for the browser to come back. Returns the URL it came back to.
async fn through_browser<F, Fut>(
    app: &AppHandle,
    session: &Session,
    pending: &OAuthLoginState,
    start: F,
) -> Result<String, CoreError>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<String, CoreError>>,
{
    let (redirect, waiting) = LocalServerBuilder::new()
        .ip_address(LocalServerIpAddress::Localhostv4)
        .response(LocalServerResponse::Html(DONE_PAGE.to_owned()))
        .spawn()
        .await
        .map_err(|e| CoreError::Network(format!("could not listen for the sign-in: {e}")))?;
    let url = start(redirect.to_string()).await?;
    if let Some(previous) = pending
        .0
        .lock()
        .expect("oauth state poisoned")
        .replace(waiting.shutdown_handle())
    {
        previous.shutdown();
    }

    if let Err(e) = app.opener().open_url(&url, None::<&str>) {
        session.oauth_abort().await;
        return Err(CoreError::Network(format!(
            "could not open the browser: {e}"
        )));
    }

    let query = tokio::time::timeout(WAIT_FOR_BROWSER, waiting).await;
    pending.0.lock().expect("oauth state poisoned").take();
    let Ok(Some(query)) = query else {
        session.oauth_abort().await;
        return Err(CoreError::Auth("Sign-in was cancelled.".into()));
    };
    Ok(format!("{redirect}?{}", query.0))
}

/// Gives up the sign-in under way: the person closed the browser, or chose
/// password instead. A no-op when there is none.
#[tauri::command]
pub async fn oauth_login_abort(pending: State<'_, OAuthLoginState>) -> Result<(), CoreError> {
    if let Some(server) = pending.0.lock().expect("oauth state poisoned").take() {
        server.shutdown();
    }
    Ok(())
}
