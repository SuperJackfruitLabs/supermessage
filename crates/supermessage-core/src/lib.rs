// `timeline::FocusedTimeline::subscribe`'s spawned task nests
// `Timeline::subscribe`'s stream type (itself wrapping `TimelineWithDropHandle`
// around an `eyeball_im` subscriber stream) inside a `pin_mut!`'d `while let`
// loop inside an `async move` block passed to `tokio::spawn` — deep enough
// that computing its layout overflows rustc's default query recursion limit.
//
// It travelled here with the code that needs it: the limit belongs to the
// crate holding the timeline, not to whichever host happens to embed it.
#![recursion_limit = "256"]

//! The Rust core.
//!
//! Architecture rule (docs/tech-stack.md): the Matrix client lives entirely
//! here. The webview is a dumb renderer — core state is streamed to Svelte
//! stores over Tauri events, and user intents come back down as Tauri commands.
//! Exactly one `matrix_sdk::Client` per logged-in account, owned by the core.
//!
//! `session` owns the client; `commands` is the seam where the webview's
//! Tauri invocations reach it.

// UniFFI's derives need the scaffolding to exist in the crate that *defines*
// the types — `#[derive(uniffi::Record)]` expands to code referring to this
// crate's `UniFfiTag`. Without it the derives do not compile at all, which is
// what forces the choice: either the types are declared here, or they are
// mirrored in the FFI crate.
//
// Declaring them here is the lesser cost, and consistent with `serde` already
// living in this crate: both are binding formats rather than hosts. The
// scaffolding emits a few `extern "C"` symbols the desktop build never calls.
uniffi::setup_scaffolding!();

pub mod account_link;
pub mod acknowledgement;
pub mod agent_avatar;
pub mod attachments;
pub mod attention_v2;
pub mod audio;
pub mod auth;
#[cfg(feature = "calls")]
pub mod calls;
pub mod custom_events;
pub mod decision_timeout;
pub mod delivery_v2;
pub mod display_name;
pub mod dto;
pub mod embedded;
pub mod error;
pub mod event;
pub mod first_run;
pub mod gate_checks;
pub mod gate_outcome;
pub mod gate_quorum;
pub mod gate_release;
pub mod gate_v2;
pub mod hidden_events;
pub mod invitation;
pub mod item_view;
pub mod live;
pub mod live_activity;
pub mod matrix_links;
pub mod media;
pub mod mentions;
pub mod notification;
pub mod notification_policy;
pub mod opus_container;
pub mod peer_color;
pub mod people;
pub mod permission_v2;
pub mod push;
pub mod question_v2;
pub mod recovery;
pub mod rich;
pub mod room_cast;
pub mod room_encryption;
pub mod room_identity;
pub mod room_info;
pub mod room_preview;
pub mod rooms;
pub mod roster;
pub mod safety;
pub mod search;
pub mod secrets;
pub mod send_recovery;
pub mod sent_rooms;
pub mod session;
pub mod spaces;
pub mod storage;
pub mod sync;
pub mod timeline;
pub mod timeline_grouping;
pub mod tls;
pub mod turn_card;
pub mod turn_error;
pub mod turn_label;
pub mod turn_watch;
pub mod turns;
pub mod typing_line;
pub mod voice_recording;
pub mod voice_reply;
pub mod voice_transcript;
pub mod widget;

#[cfg(test)]
mod treaty_activity;
#[cfg(test)]
mod treaty_corpus;
#[cfg(test)]
mod treaty_urls;
