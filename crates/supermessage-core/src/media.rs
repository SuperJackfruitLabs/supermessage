//! Resolves a Matrix `mxc://` URI to a `data:` URI the webview can render
//! directly.
//!
//! This homeserver is spec v1.11, where media moved to **authenticated**
//! endpoints requiring the access token as a header — there is deliberately
//! no `http(s)://` thumbnail URL that can be handed to a webview `<img
//! src>`. [`avatar_thumbnail`] instead uses `Client::media().get_media_content`,
//! which performs that authenticated fetch itself and returns decoded bytes,
//! and encodes the result as a `data:` URI.
//!
//! The SDK caches media in the same encrypted SQLite store the client is
//! already configured with (see `Session::build_client`), so repeat calls
//! for the same `mxc://` URI do not re-hit the network — no separate disk
//! cache is built here.
//!
//! This module only ever fetches an mxc URI it's handed — it has no opinion
//! on *which* mxc URI represents a room's avatar (that's
//! `core::rooms::resolve_room_avatar_mxc`'s job, since it needs the room's
//! member list, not just its own state). `Session::room_avatar` is what
//! wires the two together: resolve, then fetch via
//! [`avatar_thumbnail`]. Keeping the fetch keyed purely on the mxc URI
//! itself (never a room id) is also what lets this same function serve a
//! user avatar identically once the timeline needs one at M2.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use matrix_sdk::media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings};
use matrix_sdk::ruma::api::client::media::get_content_thumbnail::v3::Method;
use matrix_sdk::ruma::events::room::MediaSource;
use matrix_sdk::ruma::{OwnedMxcUri, UInt};
use matrix_sdk::Client;
use sha2::{Digest, Sha256};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::error::{CoreError, CoreResult};

/// Thumbnail dimensions requested for avatars. Sized generously above the
/// room list's 40px (`h-10 w-10`) circle to stay crisp at 2x DPI, while
/// staying a thumbnail request (not [`MediaFormat::File`]) — full-size
/// avatars can be megabytes, and nothing here needs more than a small
/// circle's worth of detail.
const AVATAR_THUMBNAIL_SIZE: u16 = 96;

/// Thumbnail dimensions requested for an inline message image
/// (`Timeline.svelte`'s `render: "image"` row). Sized above the webview-side
/// display cap (`IMAGE_MAX_WIDTH`/`IMAGE_MAX_HEIGHT` in `Timeline.svelte`,
/// 320px) for 2x-DPI crispness, while staying a thumbnail request — the
/// same reasoning as [`AVATAR_THUMBNAIL_SIZE`], just for a bigger box: a
/// full-size photo can run to many megabytes, and nothing this pass renders
/// needs more detail than a bubble-sized thumbnail carries.
const MESSAGE_THUMBNAIL_SIZE: u16 = 640;

/// Fetches `mxc_uri` as a thumbnail and encodes it as a `data:` URI.
///
/// Returns `Ok(None)` when the fetched bytes don't sniff to a known image
/// format (see [`sniff_mime`]), so the webview is never handed a `data:` URI
/// it can't render rather than one guessing a MIME type that turns out
/// wrong. A genuinely missing/unreachable media item surfaces as `Err`
/// instead — `mxc_uri` here is always one `resolve_room_avatar_mxc` already
/// resolved to *some* real avatar source before calling this (the room's
/// own avatar, a hero's, or a member's), so "there is no avatar" is decided
/// before this function is ever called; a fetch failure past that point is a
/// real error, not an expected "no avatar" case.
///
/// A thin wrapper over [`fetch_thumbnail`], fixing the source to
/// `MediaSource::Plain` — correct here because a room/member avatar is
/// always unencrypted in this deployment's model (`resolve_room_avatar_mxc`
/// only ever resolves a plain mxc URI, never an `EncryptedFile`). Message
/// media (see [`message_media_thumbnail`]) can be either, which is exactly
/// why that one takes a full `MediaSource` instead of also assuming `Plain`.
pub async fn avatar_thumbnail(client: &Client, mxc_uri: &str) -> CoreResult<Option<String>> {
    fetch_thumbnail(
        client,
        MediaSource::Plain(OwnedMxcUri::from(mxc_uri)),
        AVATAR_THUMBNAIL_SIZE,
    )
    .await
}

/// Fetches `mxc_uri` as an avatar thumbnail and returns its bytes, or `None`
/// when they are not an image this module recognises ([`sniff_mime`]).
///
/// The same request as [`avatar_thumbnail`] — so the SDK's media store
/// serves both from one fetch — for a host that writes the picture to a file
/// rather than drawing it: the fleet Live Activity's cached avatars
/// (`Session::agent_avatar`), which a widget extension reads with no core.
pub async fn avatar_thumbnail_bytes(client: &Client, mxc_uri: &str) -> CoreResult<Option<Vec<u8>>> {
    let request = MediaRequestParameters {
        source: MediaSource::Plain(OwnedMxcUri::from(mxc_uri)),
        format: MediaFormat::Thumbnail(MediaThumbnailSettings::with_method(
            Method::Scale,
            UInt::from(AVATAR_THUMBNAIL_SIZE),
            UInt::from(AVATAR_THUMBNAIL_SIZE),
        )),
    };
    let bytes = client
        .media()
        .get_media_content(&request, true)
        .await
        .map_err(|e| CoreError::Network(e.to_string()))?;
    Ok(sniff_mime(&bytes).is_some().then_some(bytes))
}

/// Fetches an avatar at its **original** size, for a reader looking at the
/// picture itself rather than at a row.
///
/// [`avatar_thumbnail`] asks for 96px, which is right for a circle in a list
/// and wrong the moment someone opens it full screen — a 96px image on a
/// 400pt-wide phone is scaled four times up, and reads as a broken picture
/// rather than a small one.
///
/// Deliberately not what the roster caches: this can be megabytes, and paying
/// that for every row of a list to serve the rare tap is the trade
/// [`AVATAR_THUMBNAIL_SIZE`] exists to avoid. Fetched on demand instead, and
/// the SDK's own media store means opening the same picture twice hits the
/// network once.
pub async fn avatar_full(client: &Client, mxc_uri: &str) -> CoreResult<Option<String>> {
    let request = MediaRequestParameters {
        source: MediaSource::Plain(OwnedMxcUri::from(mxc_uri)),
        format: MediaFormat::File,
    };

    let bytes = client
        .media()
        .get_media_content(&request, true)
        .await
        .map_err(|e| CoreError::Network(e.to_string()))?;

    Ok(to_data_uri(&bytes))
}

/// Fetches a message's media (an `m.image`/`m.file`/`m.audio`/`m.video`'s
/// `source`) as a thumbnail and encodes it as a `data:` URI, exactly like
/// [`avatar_thumbnail`] but sized for a bubble-width image instead of an
/// avatar circle.
///
/// Takes the real `MediaSource` — `Plain(OwnedMxcUri)` or
/// `Encrypted(Box<EncryptedFile>)` — rather than a bare mxc string, because
/// only the former can address encrypted media at all: `Client::media().
/// get_media_content` (called from [`fetch_thumbnail`]) transparently
/// decrypts an `Encrypted` source using the keys carried on the source
/// itself, but there is nothing to decrypt *with* if this function were
/// handed just the mxc URI. This deployment's rooms are unencrypted today
/// (every source that reaches this function is `Plain`), but the signature
/// makes an encrypted room work through the exact same path with no
/// redesign here — see `core::timeline::FocusedTimeline::media_source` for
/// where the `MediaSource` this function receives actually comes from (the
/// live timeline item, looked up by event id, never a cached mxc string).
/// Fetches a media message's **whole** file, not a thumbnail.
///
/// The receive side has only ever been a 640px thumbnail for images and a
/// labelled row for everything else, which means an agent could send you an
/// artifact — a log, a diff, a config, a screenshot at full size — and you
/// could see that it existed and nothing more. This is the other half.
///
/// Returns raw bytes rather than a `data:` URI: this is destined for a file on
/// disk, and base64 in the middle of that would inflate a 40MB video by a
/// third for no reader.
pub async fn message_media_file(client: &Client, source: MediaSource) -> CoreResult<Vec<u8>> {
    let request = MediaRequestParameters {
        source,
        format: MediaFormat::File,
    };

    client
        .media()
        .get_media_content(&request, true)
        .await
        .map_err(|e| CoreError::Network(e.to_string()))
}

pub async fn message_media_thumbnail(
    client: &Client,
    source: MediaSource,
) -> CoreResult<Option<String>> {
    fetch_thumbnail(client, source, MESSAGE_THUMBNAIL_SIZE).await
}

/// Shared implementation behind [`avatar_thumbnail`]/[`message_media_thumbnail`]:
/// fetches `source` as a `size`x`size` thumbnail and encodes the result as a
/// `data:` URI (`None` when the bytes don't sniff to a known image format —
/// see [`sniff_mime`]).
async fn fetch_thumbnail(
    client: &Client,
    source: MediaSource,
    size: u16,
) -> CoreResult<Option<String>> {
    let request = MediaRequestParameters {
        source,
        format: MediaFormat::Thumbnail(MediaThumbnailSettings::with_method(
            Method::Scale,
            UInt::from(size),
            UInt::from(size),
        )),
    };

    let bytes = client
        .media()
        .get_media_content(&request, true)
        .await
        .map_err(|e| CoreError::Network(e.to_string()))?;

    Ok(to_data_uri(&bytes))
}

/// Sniffs `bytes`' leading magic number to a MIME type.
///
/// Pure and SDK-free on purpose, so it's unit-testable without a live
/// homeserver or a real fetched image. `get_media_content` returns raw bytes
/// with no content type attached, so this is what stands between "some
/// bytes" and a `data:` URI that actually needs a real MIME type to render.
/// Returns `None` for anything that doesn't match a known signature rather
/// than guessing — see [`avatar_thumbnail`]'s doc comment for why that
/// matters.
pub fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG") {
        Some("image/png")
    } else if bytes.starts_with(b"\xFF\xD8\xFF") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF8") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Base64-encodes `bytes` into a `data:` URI, or `None` when [`sniff_mime`]
/// can't identify the format.
fn to_data_uri(bytes: &[u8]) -> Option<String> {
    let mime = sniff_mime(bytes)?;
    let encoded = BASE64.encode(bytes);
    Some(format!("data:{mime};base64,{encoded}"))
}

/// A media message's file on this device, for a host that opens, previews or
/// shares files by path.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MediaFile {
    /// Where the decrypted file is, inside the folder the host chose.
    pub path: String,
    /// Its name, as the sender gave it and made safe (see [`safe_filename`]).
    pub filename: String,
    /// The type the sender declared. A claim, not a fact: a viewer should
    /// still judge the bytes.
    pub mimetype: Option<String>,
    /// Its size on disk, in bytes.
    pub size: u64,
}

/// The longest name [`safe_filename`] gives, in bytes. File systems refuse
/// more than 255, and the partial file written beside it needs no more room.
pub(crate) const MAX_NAME_BYTES: usize = 200;

/// A sender's file name made safe to use as one path component: only what
/// follows the last `/` or `\\`, trimmed, and `download` when nothing usable
/// is left. A name is not a path, and the sender controls this string.
pub fn safe_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    // Controls, and the marks that reorder how text reads: a right-to-left
    // override shows `x\u{202E}fdp.apk` as `xkpa.pdf`.
    let base: String = base
        .chars()
        .filter(|c| !c.is_control() && !is_bidi_control(*c))
        .collect();
    if base.is_empty() || base == "." || base == ".." {
        return "download".to_string();
    }
    shorten(&base, MAX_NAME_BYTES)
}

pub(crate) fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// `name` cut to at most `max` bytes on a character boundary, keeping a short
/// extension so the file still opens as what it is.
fn shorten(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_string();
    }
    let extension = name
        .rfind('.')
        .map(|dot| &name[dot..])
        .filter(|ext| ext.len() <= 16 && ext.len() < name.len());
    let room = max - extension.map_or(0, str::len);
    let mut end = room;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &name[..end], extension.unwrap_or(""))
}

/// Puts a message's whole file in `dir` and returns where it is, for a host
/// that opens, previews or shares files by path (QuickLook on iOS, a content
/// URI on Android).
///
/// Each event gets its own folder, named from a hash of its id, so two
/// messages carrying `log.txt` never replace each other and nothing in the id
/// can climb out of `dir`. Inside it the file keeps its sender's name (see
/// [`safe_filename`]), because that name is what a share sheet or another app
/// shows.
///
/// A file already there is returned without `fetch` running, so opening it
/// again costs nothing. The bytes are written beside it under a temporary
/// name and renamed into place, so a failed or interrupted write never leaves
/// something a later call would take for the finished file.
pub async fn store_media_file<F, Fut>(
    dir: &Path,
    event_id: &str,
    filename: &str,
    fetch: F,
) -> CoreResult<PathBuf>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = CoreResult<Vec<u8>>>,
{
    let folder = dir.join(event_folder(event_id));
    let path = folder.join(safe_filename(filename));
    if tokio::fs::metadata(&path)
        .await
        .is_ok_and(|meta| meta.is_file())
    {
        return Ok(path);
    }

    let bytes = fetch().await?;
    let io = |what: &str, e: std::io::Error| CoreError::Protocol(format!("could not {what}: {e}"));
    tokio::fs::create_dir_all(&folder)
        .await
        .map_err(|e| io("create the media folder", e))?;
    static PARTIAL: AtomicU64 = AtomicU64::new(0);
    let partial = folder.join(format!(
        ".partial-{}-{}",
        std::process::id(),
        PARTIAL.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(e) = tokio::fs::write(&partial, &bytes).await {
        let _ = tokio::fs::remove_file(&partial).await;
        return Err(io("write the file", e));
    }
    if let Err(e) = tokio::fs::rename(&partial, &path).await {
        let _ = tokio::fs::remove_file(&partial).await;
        return Err(io("move the file into place", e));
    }
    Ok(path)
}

/// One event's folder name: the first 16 bytes of the SHA-256 of its id, in
/// hex. Event ids carry `$`, `:` and, from old room versions, a sender-chosen
/// local part, none of which belongs in a path.
fn event_folder(event_id: &str) -> String {
    Sha256::digest(event_id.as_bytes())[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_png() {
        let bytes = b"\x89PNG\r\n\x1a\nrest-of-file";
        assert_eq!(sniff_mime(bytes), Some("image/png"));
    }

    #[test]
    fn sniffs_jpeg() {
        let bytes = b"\xFF\xD8\xFFrest-of-file";
        assert_eq!(sniff_mime(bytes), Some("image/jpeg"));
    }

    #[test]
    fn sniffs_gif87a() {
        let bytes = b"GIF87arest-of-file";
        assert_eq!(sniff_mime(bytes), Some("image/gif"));
    }

    #[test]
    fn sniffs_gif89a() {
        let bytes = b"GIF89arest-of-file";
        assert_eq!(sniff_mime(bytes), Some("image/gif"));
    }

    #[test]
    fn sniffs_webp() {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&[0, 0, 0, 0]); // chunk size, irrelevant here
        bytes.extend_from_slice(b"WEBPrest-of-file");
        assert_eq!(sniff_mime(&bytes), Some("image/webp"));
    }

    #[test]
    fn rejects_riff_that_is_not_webp() {
        // A RIFF container that isn't WebP (e.g. a WAV file) must not be
        // mistaken for one just because it starts with "RIFF".
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        bytes.extend_from_slice(b"WAVEfmt ");
        assert_eq!(sniff_mime(&bytes), None);
    }

    #[test]
    fn rejects_unknown_bytes_instead_of_guessing() {
        assert_eq!(sniff_mime(b"not an image"), None);
        assert_eq!(sniff_mime(b""), None);
    }

    #[test]
    fn rejects_a_riff_header_too_short_to_carry_a_format_tag() {
        // Fewer than 12 bytes: indexing bytes[8..12] would panic without the
        // length guard.
        assert_eq!(sniff_mime(b"RIFF\x00\x00"), None);
    }

    #[test]
    fn encodes_a_known_format_as_a_data_uri() {
        let bytes = b"\x89PNGrest-of-file";
        let uri = to_data_uri(bytes).expect("PNG bytes must sniff successfully");
        assert!(uri.starts_with("data:image/png;base64,"));

        // Round-trip: decoding the base64 payload back out must reproduce
        // the original bytes exactly.
        let payload = uri.strip_prefix("data:image/png;base64,").unwrap();
        let decoded = BASE64.decode(payload).unwrap();
        assert_eq!(decoded, bytes);
    }

    #[test]
    fn refuses_to_encode_bytes_that_do_not_sniff_to_a_known_format() {
        assert_eq!(to_data_uri(b"definitely not an image"), None);
    }
}

#[cfg(test)]
mod store_tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "sm-media-file-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    async fn bytes(b: &'static [u8]) -> CoreResult<Vec<u8>> {
        Ok(b.to_vec())
    }

    #[test]
    fn a_name_is_its_last_component_without_controls() {
        assert_eq!(safe_filename("../../etc/passwd"), "passwd");
        assert_eq!(safe_filename("C:\\Users\\x\\report.pdf"), "report.pdf");
        assert_eq!(safe_filename("a\u{0}b\nc.txt"), "abc.txt");
        assert_eq!(safe_filename(".."), "download");
        assert_eq!(safe_filename("dir/.."), "download");
        assert_eq!(safe_filename("   "), "download");
    }

    /// A right-to-left override shows `x\u{202E}fdp.apk` as `xkpa.pdf`.
    #[test]
    fn a_name_cannot_reorder_how_it_reads() {
        assert_eq!(safe_filename("x\u{202E}fdp.apk"), "xfdp.apk");
        assert_eq!(safe_filename("a\u{2066}b\u{2069}.txt"), "ab.txt");
    }

    /// File systems refuse a name over 255 bytes, and a long name in a
    /// multi-byte script reaches that well before 255 characters.
    #[test]
    fn a_long_name_is_cut_and_keeps_its_extension() {
        let long = format!("{}.pdf", "報".repeat(100));
        let safe = safe_filename(&long);
        assert!(safe.len() <= MAX_NAME_BYTES, "{} bytes", safe.len());
        assert!(safe.ends_with(".pdf"));
        assert!(safe.starts_with('報'));
        let no_extension = "x".repeat(400);
        assert_eq!(safe_filename(&no_extension).len(), MAX_NAME_BYTES);
    }

    #[tokio::test]
    async fn the_file_lands_in_the_folder_under_its_own_name() {
        let dir = scratch("lands");
        let path = store_media_file(&dir, "$abc:x", "report.pdf", || bytes(b"%PDF"))
            .await
            .unwrap();
        assert!(path.starts_with(&dir));
        assert_eq!(path.file_name().unwrap(), "report.pdf");
        assert_eq!(std::fs::read(&path).unwrap(), b"%PDF");
    }

    /// Two messages may carry files with the same name; neither may replace
    /// the other.
    #[tokio::test]
    async fn two_events_with_one_name_do_not_collide() {
        let dir = scratch("collide");
        let a = store_media_file(&dir, "$a:x", "log.txt", || bytes(b"first"))
            .await
            .unwrap();
        let b = store_media_file(&dir, "$b:x", "log.txt", || bytes(b"second"))
            .await
            .unwrap();
        assert_ne!(a, b);
        assert_eq!(std::fs::read(&a).unwrap(), b"first");
        assert_eq!(std::fs::read(&b).unwrap(), b"second");
    }

    /// Opening the same file twice costs no second download.
    ///
    /// Mutation seen failing: fetching whether or not the file is there.
    #[tokio::test]
    async fn a_file_already_there_is_not_fetched_again() {
        let dir = scratch("reuse");
        let first = store_media_file(&dir, "$a:x", "a.png", || bytes(b"png"))
            .await
            .unwrap();
        let again = store_media_file(&dir, "$a:x", "a.png", || async {
            Err::<Vec<u8>, _>(CoreError::Network("must not fetch".into()))
        })
        .await
        .unwrap();
        assert_eq!(first, again);
        assert_eq!(std::fs::read(&again).unwrap(), b"png");
    }

    /// A failed download leaves nothing that a later call would mistake for
    /// the file.
    #[tokio::test]
    async fn a_failed_fetch_leaves_no_file_behind() {
        let dir = scratch("failed");
        let err = store_media_file(&dir, "$a:x", "a.bin", || async {
            Err::<Vec<u8>, _>(CoreError::Network("offline".into()))
        })
        .await;
        assert!(err.is_err());
        let after = store_media_file(&dir, "$a:x", "a.bin", || bytes(b"real"))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&after).unwrap(), b"real");
    }

    /// The event id is the sender's string as much as the name is: neither
    /// may climb out of the folder.
    #[tokio::test]
    async fn nothing_from_the_event_escapes_the_folder() {
        let dir = scratch("escape");
        for (event_id, name) in [
            ("$../../etc:x", "passwd"),
            ("$a/b\\c:x", "x.txt"),
            ("..", "y"),
        ] {
            let path = store_media_file(&dir, event_id, name, || bytes(b"x"))
                .await
                .unwrap();
            let parent = path.parent().unwrap();
            assert_eq!(parent.parent().unwrap(), dir.as_path(), "{event_id}");
            assert!(!parent.file_name().unwrap().to_str().unwrap().contains(".."));
        }
    }
}
