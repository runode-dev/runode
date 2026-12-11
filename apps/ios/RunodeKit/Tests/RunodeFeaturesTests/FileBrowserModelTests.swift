import Foundation
import RunodeConnection
import RunodeProtocol
import Synchronization
import Testing

@testable import RunodeFeatures

/// 假的文件服务：内存里一个目录 `/d`，记下收到的请求。
final class FakeFiles: FileService {
    struct State {
        var files: [String: Data] = [:]
        var versions: [String: FileVersion] = [:]
        var calls: [String] = []
        var closed = false
    }

    let state = Mutex(State())

    init(_ files: [String: Data] = [:]) {
        state.withLock { state in
            state.files = files
            for (name, data) in files { state.versions[name] = FileVersion(size: UInt64(data.count), modifiedMs: 1) }
        }
    }

    func list(_ path: String?) async throws -> FileListing {
        state.withLock { state in
            state.calls.append("list \(path ?? "~")")
            let entries = state.files.keys.sorted().map { name in
                FileEntry(name: name, path: "/d/\(name)", isDir: false, size: UInt64(state.files[name]!.count), modifiedMs: 1)
            }
            return FileListing(path: path ?? "/d", parent: "/", entries: entries, truncated: false)
        }
    }

    func read(_ path: String, max: UInt64) async throws -> FileContent {
        try state.withLock { state in
            state.calls.append("read \(path)")
            let name = String(path.dropFirst(3))
            guard let data = state.files[name] else { throw FilesFailure(kind: .notFound, message: "") }
            return FileContent(data: data.prefix(Int(max)), size: UInt64(data.count), version: state.versions[name]!)
        }
    }

    func download(_ path: String, to destination: URL, progress: FilesConnection.Progress?) async throws {
        let content = try await read(path, max: .max)
        try content.data.write(to: destination)
        progress?(content.size, content.size)
    }

    func write(_ data: Data, dir: String, name: String, mode: WriteMode) async throws -> FileVersion {
        try state.withLock { state in
            state.calls.append("write \(dir)/\(name)")
            if case .edit(let version) = mode, state.versions[name] != version {
                throw FilesFailure(kind: .changed, message: "changed")
            }
            let version = FileVersion(size: UInt64(data.count), modifiedMs: (state.versions[name]?.modifiedMs ?? 0) + 1)
            state.files[name] = data
            state.versions[name] = version
            return version
        }
    }

    func upload(
        file: URL, dir: String, name: String, mode: WriteMode, progress: FilesConnection.Progress?
    ) async throws -> FileVersion {
        try await write(try Data(contentsOf: file), dir: dir, name: name, mode: mode)
    }

    func create(dir: String, name: String, isDir: Bool) async throws {
        try state.withLock { state in
            state.calls.append("create \(name)")
            guard state.files[name] == nil else { throw FilesFailure(kind: .exists, message: "exists") }
            state.files[name] = Data()
            state.versions[name] = FileVersion(size: 0, modifiedMs: 1)
        }
    }

    func rename(_ path: String, to name: String) async throws {
        state.withLock { state in
            state.calls.append("rename \(path) \(name)")
            let old = String(path.dropFirst(3))
            state.files[name] = state.files.removeValue(forKey: old)
            state.versions[name] = state.versions.removeValue(forKey: old)
        }
    }

    func trash(_ path: String) async throws {
        state.withLock { state in
            state.calls.append("trash \(path)")
            state.files.removeValue(forKey: String(path.dropFirst(3)))
        }
    }

    func close() {
        state.withLock { $0.closed = true }
    }
}

@MainActor
@Suite struct FileBrowserModelTests {
    let machine = machineRecord()

    /// 连了几次。
    final class Opens: Sendable {
        let count = Mutex(0)
    }

    func browser(_ files: FakeFiles, opens: Opens = Opens()) -> FileBrowserModel {
        FileBrowserModel(machine: machine, start: "/d", open: { _ in
            opens.count.withLock { $0 += 1 }
            return files
        })
    }

    func names(_ model: FileBrowserModel) -> [String]? {
        model.listing?.entries.map { $0.name }
    }

    @Test func listsTheStartDirectoryAndChangesFiles() async throws {
        let files = FakeFiles(["a.txt": Data("a".utf8)])
        let model = browser(files)
        await model.load()
        #expect(names(model) == ["a.txt"])
        await model.create(name: "b.txt", isDir: false)
        #expect(names(model) == ["a.txt", "b.txt"])
        await model.rename(try #require(model.listing?.entries.first), to: "c.txt")
        await model.trash(try #require(model.listing?.entries.first))
        #expect(names(model) == ["c.txt"])
        #expect(files.state.withLock { state in state.calls.first } == "list /d")
    }

    /// 电脑办不了时说出来，连接留着接着用；页面照样重新列一次。
    @Test func aFailureIsShownAndTheConnectionKept() async {
        let files = FakeFiles(["a.txt": Data()])
        let opens = Opens()
        let model = browser(files, opens: opens)
        await model.load()
        await model.create(name: "a.txt", isDir: false)
        #expect(model.errorMessage == FilesFailure(kind: .exists, message: "exists").errorDescription)
        #expect(opens.count.withLock { count in count } == 1)
        #expect(!files.state.withLock { state in state.closed })
    }

    /// 上传时同名的跳过并说出来，别的照传。
    @Test func uploadSkipsNamesThatExist() async throws {
        let files = FakeFiles(["a.txt": Data("old".utf8)])
        let model = browser(files)
        await model.load()
        let folder = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let same = folder.appending(path: "a.txt")
        let new = folder.appending(path: "b.txt")
        try Data("new".utf8).write(to: same)
        try Data("b".utf8).write(to: new)
        model.upload([same, new], to: "/d")
        for _ in 0..<10_000 where model.transfer != nil || model.listing?.entries.count != 2 { await Task.yield() }
        #expect(files.state.withLock { state in state.files["a.txt"] } == Data("old".utf8))
        #expect(files.state.withLock { state in state.files["b.txt"] } == Data("b".utf8))
        #expect(model.errorMessage?.contains("a.txt") == true)
    }

    /// 存文本带着读到的版本；电脑上改过了就问用户，选覆盖时照样存进去。
    @Test func savingAChangedFileAsksFirst() async throws {
        let files = FakeFiles(["a.txt": Data("one".utf8)])
        let model = browser(files)
        await model.load()
        let preview = FilePreviewModel(entry: try #require(model.listing?.entries.first), browser: model)
        await preview.load()
        #expect(preview.content == FilePreviewModel.Content.text("one", whole: true) && preview.isEditable)
        #expect(await preview.save("two"))
        // 电脑上又被改了。
        _ = try await files.write(Data("three".utf8), dir: "/d", name: "a.txt", mode: .replace)
        #expect(await !preview.save("four"))
        #expect(preview.conflict)
        #expect(await preview.save("four", overwrite: true))
        #expect(files.state.withLock { state in state.files["a.txt"] } == Data("four".utf8))
    }

    /// 预览存回它打开时所在的目录，浏览页之后进了别的目录也一样。
    @Test func aPreviewSavesIntoItsOwnDirectory() async throws {
        let files = FakeFiles(["a.txt": Data("one".utf8)])
        let model = browser(files)
        await model.load()
        let preview = FilePreviewModel(entry: try #require(model.listing?.entries.first), browser: model)
        await preview.load()
        await model.go(to: "/other")
        #expect(await preview.save("two"))
        #expect(files.state.withLock { state in state.calls.last } == "write /d/a.txt")
    }

    @Test func classifiesContent() {
        let version = FileVersion(size: 0, modifiedMs: 0)
        func classify(_ bytes: [UInt8], size: Int? = nil, name: String = "a") -> FilePreviewModel.Content {
            FilePreviewModel.classify(
                FileContent(data: Data(bytes), size: UInt64(size ?? bytes.count), version: version), name: name)
        }
        #expect(classify(Array("你好".utf8)) == .text("你好", whole: true))
        #expect(classify([0x89, 0x50, 0x00]) == .binary)
        // 只读了开头，末尾切断了一个字。
        #expect(classify(Array("你好".utf8).dropLast(1), size: 100) == .text("你", whole: false))
        #expect(classify([1, 2, 3], name: "a.PNG") == .image(Data([1, 2, 3])))
        #expect(classify([1, 2, 3], size: 10, name: "a.png") == .binary)
    }
}
