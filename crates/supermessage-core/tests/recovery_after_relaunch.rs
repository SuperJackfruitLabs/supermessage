//! A room list that stays stale after the recovery key, once the app has been
//! relaunched since sign-in.
//!
//! On a new device every encrypted message is undecryptable until the
//! recovery key is entered. With `BackupDownloadStrategy::AfterDecryptionFailure`
//! the keys come from the backup only when a decryption is attempted, and the
//! SDK's own retry when backups turn on covers only the events it holds in
//! memory. After a relaunch it holds none, and the SDK's `LatestEvents`
//! follows only rooms a sync or a room subscription has touched. So nothing
//! asked for the keys, and even once they arrived the room kept a blank
//! preview until it was opened. Reproduced live against tuwunel 2.1.0.
//!
//! This builds that state for real — an event encrypted by another account's
//! machine, synced into a sqlite store, the client dropped and rebuilt on the
//! same store — and checks the two things `recovery::retry_undecryptable` must
//! cause: the key is asked of the backup, and when it arrives the room's
//! latest event is the decrypted message.

// Same reasoning as `lib.rs`'s identical attribute.
#![recursion_limit = "256"]

use std::path::Path;
use std::time::Duration;

use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
use matrix_sdk::latest_events::LatestEventValue;
use matrix_sdk::ruma::events::{AnyMessageLikeEventContent, AnySyncTimelineEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{device_id, event_id, room_id, user_id};
use matrix_sdk::test_utils::mocks::MatrixMockServer;
use matrix_sdk::Client;
use matrix_sdk_crypto::store::types::BackupDecryptionKey;
use matrix_sdk_crypto::OlmMachine;
use matrix_sdk_test::event_factory::EventFactory;
use matrix_sdk_test::JoinedRoomBuilder;
use serde_json::json;
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, ResponseTemplate};

use supermessage_core::recovery::retry_undecryptable;
use supermessage_core::tls::install_ring_provider;

async fn client_on(server: &MatrixMockServer, store: &Path) -> Client {
    let store = store.to_owned();
    let client = server
        .client_builder()
        .on_builder(move |builder| {
            // As `Session::build_client` sets it: keys come from the backup
            // when a decryption fails, which is the strategy this is about.
            builder
                .sqlite_store(store, None)
                .with_encryption_settings(EncryptionSettings {
                    backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
                    ..Default::default()
                })
        })
        .build()
        .await;
    client.event_cache().subscribe().unwrap();
    client
}

/// Polls `check` for up to five seconds.
async fn eventually(mut check: impl AsyncFnMut() -> bool) -> bool {
    for _ in 0..100 {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// The room's latest event, read from the base room as `core::rooms` reads it.
fn latest(room: &matrix_sdk::Room) -> LatestEventValue {
    matrix_sdk::BaseRoom::latest_event(room)
}

fn backup_requests(requests: &[wiremock::Request]) -> usize {
    requests
        .iter()
        .filter(|r| {
            r.url
                .path()
                .starts_with("/_matrix/client/v3/room_keys/keys/")
        })
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_relaunch_the_recovery_key_repairs_the_room_list_preview() {
    install_ring_provider();
    let room_id = room_id!("!encrypted:localhost");
    let alice = user_id!("@alice:localhost");
    let store = std::env::temp_dir().join(format!("sm-recovery-relaunch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&store);

    // Another account's device encrypts a message this device has no key for.
    let sender = OlmMachine::new(alice, device_id!("ALICEDEVICE")).await;
    sender
        .share_room_key(
            room_id,
            std::iter::empty(),
            matrix_sdk_crypto::EncryptionSettings::default(),
        )
        .await
        .unwrap();
    let plaintext: Raw<AnyMessageLikeEventContent> =
        serde_json::from_value(json!({ "msgtype": "m.text", "body": "the latest message" }))
            .unwrap();
    let encrypted = sender
        .encrypt_room_event_raw(room_id, "m.room.message", &plaintext)
        .await
        .unwrap()
        .content;
    let room_key = sender.store().export_room_keys(|_| true).await.unwrap();

    let server = MatrixMockServer::new().await;

    // Signed in, synced: the message is stored, undecryptable.
    {
        let client = client_on(&server, &store).await;
        let f = EventFactory::new().room(room_id).sender(alice);
        let event: Raw<AnySyncTimelineEvent> = serde_json::from_value(json!({
            "type": "m.room.encrypted",
            "event_id": "$encrypted",
            "sender": alice,
            "origin_server_ts": 1_700_000_000_000u64,
            "content": encrypted,
        }))
        .unwrap();
        let room = server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(room_id)
                    .add_state_event(f.room_encryption())
                    .add_timeline_event(event),
            )
            .await;
        let (cache, _handles) = room.event_cache().await.unwrap();
        assert!(
            eventually(async || cache
                .find_event(event_id!("$encrypted"))
                .await
                .ok()
                .flatten()
                .is_some_and(|e| e.kind.is_utd()))
            .await,
            "the message is in the event cache, undecryptable"
        );
        client.pause().await.ok();
    }

    // The app is relaunched: same store, nothing in memory, no sync since.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let client = client_on(&server, &store).await;
    let room = client
        .get_room(room_id)
        .expect("the room survives the relaunch");
    assert!(matches!(latest(&room), LatestEventValue::None));

    // The recovery key has just turned backups on.
    {
        let machine = client.olm_machine_for_testing().await;
        let machine = machine.as_ref().unwrap();
        let decryption_key = BackupDecryptionKey::new();
        let backup_key = decryption_key.megolm_v1_public_key();
        backup_key.set_version("1".to_owned());
        let backups = machine.backup_machine();
        backups
            .save_decryption_key(Some(decryption_key), Some("1".to_owned()))
            .await
            .unwrap();
        backups.enable_backup_v1(backup_key).await.unwrap();
    }
    assert!(client.encryption().backups().are_enabled().await);
    Mock::given(method("GET"))
        .and(path_regex(r"^/_matrix/client/v3/room_keys/keys/"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "errcode": "M_NOT_FOUND",
            "error": "not here",
        })))
        .mount(server.server())
        .await;

    retry_undecryptable(&client).await;

    assert!(
        eventually(async || backup_requests(
            &server
                .server()
                .received_requests()
                .await
                .unwrap_or_default()
        ) > 0)
        .await,
        "the message's key is asked of the backup"
    );

    // The backup's answer, delivered: the room's preview must follow.
    {
        let machine = client.olm_machine_for_testing().await;
        machine
            .as_ref()
            .unwrap()
            .store()
            .import_exported_room_keys(room_key, |_, _| {})
            .await
            .unwrap();
    }
    assert!(
        eventually(async || matches!(latest(&room), LatestEventValue::Remote(_))).await,
        "the room's latest event is the decrypted message, without opening the room"
    );
    let LatestEventValue::Remote(event) = latest(&room) else {
        unreachable!()
    };
    assert_eq!(event.event_id(), Some(event_id!("$encrypted")));

    let _ = std::fs::remove_dir_all(&store);
}
