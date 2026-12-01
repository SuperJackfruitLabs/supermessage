//! The exact strings the hosts' preview fixtures hard-code.
//!
//! ## Why this file exists
//!
//! Three times in one afternoon a fixture claimed a value the core does not
//! produce, and every time the preview built on it looked entirely plausible:
//!
//! - a roster row whose `identity.name` kept its glyph and whose `initial`
//!   was a letter, when the core strips the one and uses the other — so the
//!   frame used to check the amber rule was a screen the product does not
//!   have;
//! - `matrix-rust-sdk` shown verbatim, when the core humanises it to
//!   `Matrix Rust Sdk`;
//! - a person and a typing line both named with a raw Matrix id, when the
//!   core names them from a bounded localpart. That one was reported as a
//!   product defect — a row printing the same string twice — and no such
//!   defect exists.
//!
//! **No test could catch that.** The fixtures live in Swift, Kotlin and
//! TypeScript, on the far side of an FFI boundary from the functions that
//! decide these strings, and each was written by reading the Rust rather than
//! running it.
//!
//! This is the cheapest thing that can: the values are pinned *here*, next to
//! the code that produces them, so a change to a naming rule fails a Rust test
//! that names the host files to update. It cannot prove a fixture matches —
//! nothing can, across three languages — but it makes the drift loud on the
//! side where it starts.
//!
//! **Keep the list in step by hand.** A fixture added on a host without a line
//! here is a fixture nothing is watching.

use supermessage_core::display_name::{sender_parts, user_label};
use supermessage_core::people::project_person_parts;
use supermessage_core::room_identity::parse_room_identity;

/// Roster rows, in `PreviewFixtures.roster` on both native platforms.
#[test]
fn roster_identities() {
    let cases = [
        // raw name,                 glyph,       name,              role,          initial
        (
            "⌘ Superpipeline — Delivery",
            Some("⌘"),
            "Superpipeline",
            Some("Delivery"),
            "⌘",
        ),
        (
            "✳ Atlas — Platform",
            Some("✳"),
            "Atlas",
            Some("Platform"),
            "✳",
        ),
        (
            "✒ Quill — Writing",
            Some("✒"),
            "Quill",
            Some("Writing"),
            "✒",
        ),
        ("Estate Planning", None, "Estate Planning", None, "E"),
        // Humanised: a machine-written name is not shown verbatim.
        ("matrix-rust-sdk", None, "Matrix Rust Sdk", None, "M"),
    ];

    for (raw, glyph, name, role, initial) in cases {
        let id = parse_room_identity(raw);
        assert_eq!(id.glyph.as_deref(), glyph, "glyph of {raw:?}");
        assert_eq!(id.name, name, "name of {raw:?}");
        assert_eq!(id.role.as_deref(), role, "role of {raw:?}");
        assert_eq!(id.initial, initial, "initial of {raw:?}");
    }
}

/// The directory, in `PreviewFixtures.people`.
#[test]
fn people_directory() {
    let atlas = project_person_parts(
        "@atlas:example.org",
        Some("✳ Atlas — Platform (claude-code @ foundry)"),
        None,
    );
    // The glyph belongs to the face here too, as it does on a timeline row.
    assert_eq!(atlas.initial, "✳");
    assert_eq!(atlas.name, "Atlas — Platform");
    let runtime = atlas.runtime.expect("an agent has a runtime");
    // Humanised on the way out — the fixtures said `claude-code`/`foundry`.
    assert_eq!(runtime.harness, "Claude Code");
    assert_eq!(runtime.host, "Foundry");

    let krishna = project_person_parts("@krishna:example.org", Some("Krishna"), None);
    assert_eq!(krishna.name, "Krishna");
    assert_eq!(krishna.initial, "K", "no glyph, so a letter");
    assert!(krishna.runtime.is_none(), "a colleague has no runtime");

    // No display name: named from the localpart, and **bounded**. The fixture
    // that claimed the whole id here is what made a row look like it printed
    // the same string twice.
    let unnamed = project_person_parts("@9247e5a1b3c4:id.agentpod.dev", None, None);
    assert_eq!(unnamed.name, "9247e5…");
    assert_eq!(unnamed.initial, "9", "the localpart's first character");
    assert!(
        unnamed.name.chars().count() < 12,
        "the fallback is bounded, so a row cannot be overflowed by an id"
    );
}

/// The typing line, in `src/lib/fixtures/live.ts`.
#[test]
fn typing_label_for_someone_with_no_display_name() {
    // What `timeline::typing_users` composes: the localpart fallback, then
    // the same naming rules as everything else.
    let raw = user_label("@9247e5a1b3c4:id.agentpod.dev");
    assert_eq!(sender_parts(&raw).0, "9247e5…");
}

/// The sender attribution, in every timeline fixture on both platforms.
#[test]
fn sender_parts_split_the_glyph_off() {
    let (head, runtime) = sender_parts("✳ Atlas — Platform (claude-code @ foundry)");
    assert_eq!(head, "✳ Atlas — Platform");
    assert_eq!(runtime.as_deref(), Some("Claude Code on Foundry"));

    // And the face's half, which the hosts read as `sender_initial`.
    let (initial, name) = supermessage_core::room_identity::sender_face_parts(&head);
    assert_eq!(initial, "✳");
    assert_eq!(name, "Atlas — Platform");
}

/// krishna's failed turn, in `TurnErrorFixtures.swift` (iOS),
/// `TurnErrorPresentationTests.swift` (iOS kit) and `fixtures/turnError.ts`
/// (web). Parsed from the payload the hub sent, so the strings those fixtures
/// hard-code are the ones the core actually produces.
#[test]
fn turn_error_card() {
    use supermessage_core::turn_error::{parse_turn_error, TurnErrorKind};

    let routed = "Request is missing x-opencode-session and cannot be routed efficiently.";
    let qwen = serde_json::json!({
        "provider": "opencode-go", "model": "qwen3.7-plus", "kind": "bad_request", "message": routed,
    });
    let payload = serde_json::json!({
        "schema_version": 1,
        "kind": "quota",
        "message": "You've reached your weekly (7-day) usage limit.",
        "harness": "openclaw",
        "provider": "kimi-coding",
        "model": "k2p6",
        "retryable": false,
        "attempts": [
            { "provider": "kimi-coding", "model": "k2p6", "kind": "quota",
              "message": "You've reached your weekly (7-day) usage limit." },
            { "provider": "opencode-go", "model": "hy3-preview", "kind": "bad_request", "message": routed },
            qwen.clone(), qwen.clone(), qwen.clone(), qwen,
        ]
    });
    let card = parse_turn_error(&payload).expect("the hub's card parses");

    assert_eq!(card.label, "Usage limit reached");
    assert_eq!(card.source.as_deref(), Some("kimi-coding / k2p6"));
    assert_eq!(card.headline, "Usage limit reached · kimi-coding / k2p6");
    assert_eq!(
        card.message,
        "You've reached your weekly (7-day) usage limit."
    );
    assert_eq!(card.harness, "openclaw");
    assert_eq!(card.retry_hint.as_deref(), Some("Trying again won't help."));
    let lines: Vec<(&str, TurnErrorKind, &str, u32)> = card
        .attempts
        .iter()
        .map(|a| (a.source.as_str(), a.kind, a.label.as_str(), a.count))
        .collect();
    assert_eq!(
        lines,
        vec![
            (
                "kimi-coding / k2p6",
                TurnErrorKind::Quota,
                "Usage limit reached",
                1
            ),
            (
                "opencode-go / hy3-preview",
                TurnErrorKind::BadRequest,
                "Request rejected",
                1
            ),
            (
                "opencode-go / qwen3.7-plus",
                TurnErrorKind::BadRequest,
                "Request rejected",
                4
            ),
        ]
    );
}

/// The transcripts in `VoiceTranscriptFixtures.swift` (iOS) and
/// `fixtures/voiceTranscript.ts` (web), parsed from the payloads the hub would
/// send, so the captions those fixtures hard-code are the core's.
#[test]
fn voice_transcripts() {
    use supermessage_core::voice_transcript::parse_voice_transcript;

    let parse = |payload: serde_json::Value| parse_voice_transcript(&payload).expect("parses");

    let short = parse(serde_json::json!({
        "schema_version": 1, "text": "Can you move the review to Thursday?",
        "language": "en", "seconds": 42,
    }));
    assert_eq!(short.caption, "Transcript · en · 0:42");
    assert_eq!(
        short.accessibility_label,
        "Transcript of voice note: Can you move the review to Thursday?"
    );

    let long = parse(serde_json::json!({
        "schema_version": 1, "text": "x", "language": "en", "seconds": 138,
    }));
    assert_eq!(long.caption, "Transcript · en · 2:18");

    let bare =
        parse(serde_json::json!({ "schema_version": 1, "text": "Running ten minutes late." }));
    assert_eq!(bare.caption, "Transcript");
    assert_eq!(bare.duration, None);

    let hindi = parse(serde_json::json!({
        "schema_version": 1, "text": "कल सुबह दस बजे टीम की बैठक है",
        "language": "hi", "seconds": 4,
    }));
    assert_eq!(hindi.caption, "Transcript · hi · 0:04");
    assert_eq!(hindi.duration.as_deref(), Some("0:04"));
}

/// Voice notes and audio files, in `PreviewFixtures.voiceAudio` /
/// `standupRecording` (iOS, `VoiceNoteFixtures.swift`) and the Android and
/// desktop player fixtures: the length labels and screen-reader sentences
/// they hard-code, and the clock they show mid-play.
#[test]
fn audio_players() {
    use supermessage_core::audio::{audio_clock_label, audio_view};
    use supermessage_core::dto::AudioMetaDto;

    let voice = |ms: Option<u64>| {
        audio_view(
            Some(&AudioMetaDto {
                is_voice: true,
                duration_ms: ms,
                waveform: None,
            }),
            "Voice message.ogg".into(),
            None,
            Some("audio/ogg".into()),
            None,
        )
    };
    for (ms, label, spoken) in [
        (7_400, "0:07", "Voice message, 7 seconds"),
        (12_000, "0:12", "Voice message, 12 seconds"),
        (299_000, "4:59", "Voice message, 4 minutes 59 seconds"),
    ] {
        let view = voice(Some(ms));
        assert_eq!(view.title, "Voice message");
        assert_eq!(view.length_label.as_deref(), Some(label), "{ms}");
        assert_eq!(view.accessibility_label, spoken, "{ms}");
    }
    let unknown = voice(None);
    assert_eq!(unknown.length_label, None);
    assert_eq!(unknown.accessibility_label, "Voice message");

    let file = audio_view(
        Some(&AudioMetaDto {
            is_voice: false,
            duration_ms: Some(185_000),
            waveform: None,
        }),
        "Standup recording.mp3".into(),
        Some(2_960_000),
        Some("audio/mpeg".into()),
        None,
    );
    assert_eq!(file.title, "Standup recording.mp3");
    assert_eq!(file.length_label.as_deref(), Some("3:05"));
    assert_eq!(
        file.accessibility_label,
        "Audio, Standup recording.mp3, 3 minutes 5 seconds"
    );

    // Mid-play clocks the fixtures show.
    assert_eq!(audio_clock_label(3_200), "0:03");
    assert_eq!(audio_clock_label(5_100), "0:05");
}

/// Voice replies, in `PreviewFixtures.voiceReply*` (iOS `VoiceNoteFixtures`,
/// Android `PreviewFixtures`, desktop `fixtures/timeline.ts`): the player's
/// title and what a screen reader says, and the blocks of the reply that
/// carries code.
#[test]
fn voice_replies() {
    use supermessage_core::dto::{AudioMetaDto, MediaMetaDto, TimelineItemDto};
    use supermessage_core::item_view::{voice_reply_view, ItemView};
    use supermessage_core::timeline::project_item_parts;

    let item = |id: &str, msgtype: &str, body: &str| -> TimelineItemDto {
        project_item_parts(
            id,
            Some(id),
            "message",
            Some(msgtype),
            None,
            Some("@agent_scribe:example.org"),
            Some("Scribe"),
            None,
            false,
            Some(body),
            None,
            None,
            None,
            Some(1),
            false,
            None,
            None,
            false,
            Vec::new(),
            Vec::new(),
        )
    };
    let voice = |ms: u64| {
        let mut it = item("$v", "m.audio", "Voice message.ogg");
        it.media = Some(MediaMetaDto {
            filename: "Voice message.ogg".into(),
            mimetype: Some("audio/ogg".into()),
            size: Some(48_213),
            width: None,
            height: None,
            audio: Some(AudioMetaDto {
                is_voice: true,
                duration_ms: Some(ms),
                waveform: None,
            }),
        });
        it
    };
    for (ms, label, spoken) in [
        (4_210, "0:04", "Voice reply, 4 seconds"),
        (6_900, "0:07", "Voice reply, 7 seconds"),
        (41_800, "0:42", "Voice reply, 42 seconds"),
    ] {
        let Some(ItemView::Bubble {
            voice: Some(player),
            muted,
            ..
        }) = voice_reply_view(&item("$t", "m.text", "Yes."), &voice(ms))
        else {
            panic!("a pair draws as a bubble with its player");
        };
        assert!(!muted);
        assert_eq!(player.event_id, "$v");
        assert_eq!(player.audio.title, "Voice reply");
        assert_eq!(player.audio.length_label.as_deref(), Some(label), "{ms}");
        assert_eq!(player.audio.accessibility_label, spoken, "{ms}");
    }

    let code = "Run `pnpm check` first, then:\n\n```bash\ncargo test -p supermessage-core voice_reply\n```";
    let Some(ItemView::Bubble { blocks, .. }) =
        voice_reply_view(&item("$t", "m.text", code), &voice(6_900))
    else {
        panic!("a pair draws as a bubble");
    };
    assert_eq!(
        serde_json::to_value(&blocks).unwrap(),
        serde_json::json!([
            { "block": "paragraph", "inlines": [
                { "inline": "text", "text": "Run " },
                { "inline": "code", "text": "pnpm check" },
                { "inline": "text", "text": " first, then:" }
            ]},
            { "block": "codeBlock", "language": "bash",
              "text": "cargo test -p supermessage-core voice_reply\n" }
        ])
    );
}
