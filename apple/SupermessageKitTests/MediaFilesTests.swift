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

    @Test("the default folder is in Caches, which is never backed up")
    func defaultFolderIsInCaches() {
        let caches = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
        #expect(MediaFiles.defaultFolder.path.hasPrefix(caches.path))
    }
}
