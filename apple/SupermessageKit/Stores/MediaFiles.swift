import Foundation
import SupermessageFFI

/// Received files on this device, for QuickLook and the share sheet.
///
/// The timeline only ever had a 640px thumbnail of a picture and a labelled
/// row for anything else, so a report, a log or a video an agent sent could be
/// seen to exist and nothing more. This asks the core for the whole file,
/// decrypted, in a folder of the app's caches, and hands back where it is.
///
/// The folder holds decrypted copies of what may be encrypted messages, so it
/// lives in Caches (the system may purge it, and it is never backed up) and is
/// emptied at sign-out (`Session.signOut`). A file already there is not
/// fetched again; that is the core's (`core::media::store_media_file`).
@MainActor
public final class MediaFiles {
    private let client: any MediaFileFetching
    /// Where the files go.
    public let folder: URL

    public init(client: any MediaFileFetching, folder: URL = MediaFiles.defaultFolder) {
        self.client = client
        self.folder = folder
    }

    /// `Library/Caches/received-files`.
    public nonisolated static var defaultFolder: URL {
        FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("received-files", isDirectory: true)
    }

    /// The message's file on this device, or `nil` when it is not a media
    /// message in the open room or could not be fetched.
    public func url(for eventId: String) async -> URL? {
        let asked = generation
        guard let file = try? await client.mediaFile(eventId: eventId, cacheDir: folder.path)
        else { return nil }
        let url = URL(fileURLWithPath: file.path)
        // Cleared while it downloaded — a sign-out: the file belongs to the
        // account that has gone, and is not opened.
        guard generation == asked else {
            try? FileManager.default.removeItem(at: url)
            return nil
        }
        return url
    }

    /// Bumped by every `clear`, so a download that finishes after one knows.
    private var generation = 0

    /// Forget every file: at sign-out, and at a start that finds no account,
    /// so the next account on this device cannot open the last one's.
    public func clear() {
        generation += 1
        try? FileManager.default.removeItem(at: folder)
    }
}
