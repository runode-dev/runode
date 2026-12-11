import Foundation
import RunodeProtocol
import Testing

/// 宿主 `runode_protocol::remote_files` 的样例，两边的测试读同一批文件。
enum RemoteFilesSamples {
    static let directory = PushSamples.repository.appending(path: "crates/protocol/tests/fixtures/remote_files")

    static func data(_ name: String) throws -> Data {
        try Data(contentsOf: directory.appending(path: name))
    }

    static let version = FileVersion(size: 1234, modifiedMs: 1_765_432_100_000)
}

@Suite struct RemoteFilesTests {
    @Test(arguments: [
        ("files_hello.json", FilesClientMsg.filesHello(version: filesVersion)),
        ("list.json", .list(path: "/Users/ethan/项目")),
        ("list_home.json", .list(path: nil)),
        ("read.json", .read(path: "/Users/ethan/项目/README.md", max: 1_048_576)),
        ("write_new.json", .write(dir: "/Users/ethan/项目", name: "照片.jpg", len: 245_760, mode: .new)),
        ("write_replace.json", .write(dir: "/Users/ethan", name: "a.txt", len: 3, mode: .replace)),
        (
            "write_edit.json",
            .write(dir: "/Users/ethan/项目", name: "README.md", len: 1240, mode: .edit(version: RemoteFilesSamples.version))
        ),
        ("create.json", .create(dir: "/Users/ethan/项目", name: "docs", isDir: true)),
        ("rename.json", .rename(path: "/Users/ethan/项目/a.txt", name: "b.txt")),
        ("trash.json", .trash(path: "/Users/ethan/项目/b.txt")),
    ])
    func clientMessagesMatchTheSamples(_ name: String, _ message: FilesClientMsg) throws {
        #expect(try sameJSON(JSONEncoder().encode(message), RemoteFilesSamples.data(name)), "\(name)")
    }

    @Test(arguments: [
        ("ready.json", FilesHostMsg.ready),
        ("incompatible.json", .incompatible(version: 1)),
        (
            "listing.json",
            .listing(
                path: "/Users/ethan/项目", parent: "/Users/ethan",
                entries: [
                    FileEntry(
                        name: "src", path: "/Users/ethan/项目/src", isDir: true, size: 0, modifiedMs: 1_765_432_000_000),
                    FileEntry(
                        name: "README.md", path: "/Users/ethan/项目/README.md", isDir: false, size: 1234,
                        modifiedMs: 1_765_432_100_000),
                ], truncated: false)
        ),
        ("listing_root.json", .listing(path: "/", parent: nil, entries: [], truncated: true)),
        ("content.json", .content(len: 1234, size: 1234, version: RemoteFilesSamples.version)),
        ("written.json", .written(version: RemoteFilesSamples.version)),
        ("done.json", .done),
        ("failed_changed.json", .failed(kind: .changed, message: "the file changed since it was read")),
    ])
    func hostMessagesMatchTheSamples(_ name: String, _ message: FilesHostMsg) throws {
        #expect(try JSONDecoder().decode(FilesHostMsg.self, from: RemoteFilesSamples.data(name)) == message, "\(name)")
    }

    @Test func aFutureFailureKindReadsAsUnknown() throws {
        let text = #"{"type":"failed","kind":"quota_exceeded","message":"something new"}"#
        #expect(
            try JSONDecoder().decode(FilesHostMsg.self, from: Data(text.utf8))
                == .failed(kind: .unknown, message: "something new"))
    }
}
