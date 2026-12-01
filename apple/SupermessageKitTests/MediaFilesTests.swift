import Foundation
import SupermessageFFI
import Testing

@testable import SupermessageKit

/// What the timeline opens a received file through.
@MainActor
struct MediaFilesTests {
    /// Answers with a file inside whatever folder it was given, so a test can
    /// see that the store passed its own.
    struct FolderEcho: MediaFileFetching {
        func mediaFile(eventId: String, cacheDir: String) async throws -> MediaFile? {
            MediaFile(
                path: cacheDir + "/abc/report.pdf", filename: "report.pdf",
                mimetype: "application/pdf", size: 4)
        }
    }

    struct Failing: MediaFileFetching {
        struct Offline: Error {}
        func mediaFile(eventId: String, cacheDir: String) async throws -> MediaFile? {
            throw Offline()
        }
    }

    func scratch() -> URL {
        FileManager.default.temporaryDirectory
            .appendingPathComponent("media-files-\(UUID().uuidString)", isDirectory: true)
    }

    @Test("the file is asked for in the store's own folder")
    func asksInItsFolder() async {
        let folder = scratch()
        let files = MediaFiles(client: FolderEcho(), folder: folder)
        let url = await files.url(for: "$e:x")
        #expect(url?.path == folder.path + "/abc/report.pdf")
    }

    @Test("a file that cannot be fetched opens nothing")
    func failureIsNil() async {
        let files = MediaFiles(client: Failing(), folder: scratch())
        #expect(await files.url(for: "$e:x") == nil)
    }

    @Test("clearing removes every file")
    func clearRemovesTheFolder() throws {
        let folder = scratch()
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try Data("x".utf8).write(to: folder.appendingPathComponent("a.txt"))
        MediaFiles(client: FolderEcho(), folder: folder).clear()
        #expect(!FileManager.default.fileExists(atPath: folder.path))
    }

    /// Signs out while the file downloads: the core writes it after the
    /// folder was cleared, so the store must not open it, and removes it.
    struct ClearsWhileFetching: MediaFileFetching {
        final class Box: @unchecked Sendable { var files: MediaFiles? }
        let box: Box
        let folder: URL
        func mediaFile(eventId: String, cacheDir: String) async throws -> MediaFile? {
            await MainActor.run { box.files?.clear() }
            let path = folder.appendingPathComponent("late.txt")
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            try Data("x".utf8).write(to: path)
            return MediaFile(path: path.path, filename: "late.txt", mimetype: nil, size: 1)
        }
    }

    @Test("a file that lands after a sign-out is not opened, and is removed")
    func lateFileIsDropped() async {
        let folder = scratch()
        let box = ClearsWhileFetching.Box()
        let files = MediaFiles(client: ClearsWhileFetching(box: box, folder: folder), folder: folder)
        box.files = files
        #expect(await files.url(for: "$e:x") == nil)
        #expect(!FileManager.default.fileExists(atPath: folder.appendingPathComponent("late.txt").path))
    }

    @Test("the default folder is in Caches, which is never backed up")
    func defaultFolderIsInCaches() {
        let caches = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
        #expect(MediaFiles.defaultFolder.path.hasPrefix(caches.path))
    }
}
