import Foundation
import Observation
import RunodeConnection
import RunodeProtocol

/// 一条管理电脑上的文件的连接，真的是 `FilesConnection`，测试换成假的。
public protocol FileService: AnyObject, Sendable {
    func list(_ path: String?) async throws -> FileListing
    func read(_ path: String, max: UInt64) async throws -> FileContent
    func download(_ path: String, to destination: URL, progress: FilesConnection.Progress?) async throws
    func write(_ data: Data, dir: String, name: String, mode: WriteMode) async throws -> FileVersion
    func upload(
        file: URL, dir: String, name: String, mode: WriteMode, progress: FilesConnection.Progress?
    ) async throws -> FileVersion
    func create(dir: String, name: String, isDir: Bool) async throws
    func rename(_ path: String, to name: String) async throws
    func trash(_ path: String) async throws
    func close()
}

extension FilesConnection: FileService {}

/// 连上一台电脑的文件服务。App 入口给真的（`FilesConnection.open`），演示模式和测试不给。
public typealias FilesOpener = @Sendable (MachineRecord) async throws -> any FileService

/// 一台电脑上的文件页：一级级浏览目录，新建、改名、移到废纸篓，上传、下载，打开文件预览和编辑
/// （`FilePreviewModel`）。浏览和改文件经一条连接一件件地办；上传、下载各开一条，传的时候还能接着浏览，取消就
/// 断开那条。连接断了下一件事重新连。
@Observable
@MainActor
public final class FileBrowserModel {
    /// 正在传的一个文件。
    public struct Transfer: Hashable, Sendable {
        public enum Direction: Hashable, Sendable { case upload, download }
        public var direction: Direction
        public var name: String
        /// 传了的比例，0 到 1。
        public var fraction: Double
    }

    public let machine: MachineRecord
    /// 现在列着的目录；还没列出来时为空。
    public private(set) var listing: FileListing?
    /// 在等列目录的回话。
    public private(set) var isLoading = false
    /// 在办新建、改名、移到废纸篓。
    public private(set) var isBusy = false
    public private(set) var transfer: Transfer?
    /// 出的错，页面弹出来说。
    public var errorMessage: String?
    /// 下载好、等着交给系统分享的文件。
    public var shared: URL?

    @ObservationIgnored private let start: String?
    @ObservationIgnored private let open: FilesOpener
    @ObservationIgnored private var connection: (any FileService)?
    /// 上一件要用连接的事，下一件等它办完：连接上一次只能办一件。
    @ObservationIgnored private var tail: Task<Void, Never>?
    @ObservationIgnored private var transferTask: Task<Void, Never>?
    @ObservationIgnored private var transferConnection: (any FileService)?
    /// 离开了这一页：不再连。
    @ObservationIgnored private var closed = false

    /// 打开时列 `start`，为空时列家目录。
    public init(machine: MachineRecord, start: String?, open: @escaping FilesOpener) {
        self.machine = machine
        self.start = start
        self.open = open
    }

    public func load() async {
        await go(to: listing?.path ?? start)
    }

    /// 列目录 `path`，为空时列家目录。
    public func go(to path: String?) async {
        isLoading = true
        defer { isLoading = false }
        do {
            listing = try await serial { try await $0.list(path) }
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    public func goUp() async {
        guard let parent = listing?.parent else { return }
        await go(to: parent)
    }

    public func create(name: String, isDir: Bool) async {
        guard let dir = listing?.path else { return }
        await change { try await $0.create(dir: dir, name: name, isDir: isDir) }
    }

    public func rename(_ entry: FileEntry, to name: String) async {
        guard name != entry.name else { return }
        await change { try await $0.rename(entry.path, to: name) }
    }

    public func trash(_ entry: FileEntry) async {
        await change { try await $0.trash(entry.path) }
    }

    /// 读文件的开头给预览用，走浏览的那条连接。
    func read(_ entry: FileEntry, max: UInt64) async throws -> FileContent {
        try await serial { try await $0.read(entry.path, max: max) }
    }

    /// 把改过的文本存成目录 `dir` 里的 `name`，走浏览的那条连接。
    func write(_ data: Data, dir: String, name: String, mode: WriteMode) async throws -> FileVersion {
        try await serial { try await $0.write(data, dir: dir, name: name, mode: mode) }
    }

    /// 把手机上的 `files` 一个个传进电脑上的目录 `dir`（用户挑文件时列着的那个），已知同名的已经有了就跳过并说出来；
    /// 正在传别的时不传，说出来。`removeAfter` 时传完（不论成败、传没传）删掉手机上的这些文件（从相册导出的临时文件）。
    public func upload(_ files: [URL], to dir: String, removeAfter: Bool = false) {
        guard transferTask == nil else {
            if removeAfter { files.forEach { try? FileManager.default.removeItem(at: $0) } }
            errorMessage = String(localized: "正在传别的文件，这些没有上传")
            return
        }
        let existing = listing?.path == dir ? Set(listing?.entries.map(\.name) ?? []) : []
        transferTask = Task {
            defer {
                if removeAfter { files.forEach { try? FileManager.default.removeItem(at: $0) } }
                finishTransfer()
            }
            var skipped: [String] = []
            for file in files {
                let name = file.lastPathComponent
                if existing.contains(name) {
                    skipped.append(name)
                    continue
                }
                transfer = Transfer(direction: .upload, name: name, fraction: 0)
                do {
                    let connection = try await transferService()
                    _ = try await connection.upload(file: file, dir: dir, name: name, mode: .new) { done, total in
                        Task { @MainActor in self.progress(done, total) }
                    }
                } catch {
                    if !Task.isCancelled { errorMessage = error.localizedDescription }
                    break
                }
            }
            if !skipped.isEmpty {
                errorMessage = String(localized: "电脑上已经有同名的了，没有上传：\(skipped.joined(separator: "、"))")
            }
            // 传的时候用户可能进了别的目录，那就不把列表拉回来。
            if !closed, listing?.path == dir { await go(to: dir) }
        }
    }

    /// 把整个文件下载到手机的临时目录，下好后放进 `shared` 交给系统分享。
    public func download(_ entry: FileEntry) {
        guard transferTask == nil else { return }
        transferTask = Task {
            defer { finishTransfer() }
            let folder = FileManager.default.temporaryDirectory.appending(path: "downloads/\(UUID().uuidString)")
            let destination = folder.appending(path: entry.name)
            transfer = Transfer(direction: .download, name: entry.name, fraction: 0)
            do {
                try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
                let connection = try await transferService()
                try await connection.download(entry.path, to: destination) { done, total in
                    Task { @MainActor in self.progress(done, total) }
                }
                shared = destination
            } catch {
                try? FileManager.default.removeItem(at: folder)
                if !Task.isCancelled { errorMessage = error.localizedDescription }
            }
        }
    }

    /// 不传了：断开传文件的那条连接，电脑删掉没收完的文件。
    public func cancelTransfer() {
        transferTask?.cancel()
        transferConnection?.close()
    }

    /// 分享完了，删掉下载的临时文件。
    public func finishSharing() {
        if let shared { try? FileManager.default.removeItem(at: shared.deletingLastPathComponent()) }
        shared = nil
    }

    /// 离开这一页：断开连接，没传完的不传了。
    public func close() {
        closed = true
        cancelTransfer()
        connection?.close()
        connection = nil
        finishSharing()
    }

    // MARK: -

    private func progress(_ done: UInt64, _ total: UInt64) {
        guard transfer != nil else { return }
        transfer?.fraction = total == 0 ? 1 : Double(done) / Double(total)
    }

    private func finishTransfer() {
        transfer = nil
        transferTask = nil
        transferConnection?.close()
        transferConnection = nil
    }

    private func transferService() async throws -> any FileService {
        let connection = try await open(machine)
        if Task.isCancelled || closed {
            connection.close()
            throw CancellationError()
        }
        transferConnection = connection
        return connection
    }

    /// 办一件改文件的事，办完重新列目录；办不成也重新列，看到的才是电脑上现在的样子。
    private func change(_ body: @escaping @MainActor (any FileService) async throws -> Void) async {
        isBusy = true
        defer { isBusy = false }
        do {
            try await serial(body)
        } catch {
            errorMessage = error.localizedDescription
        }
        await go(to: listing?.path)
    }

    /// 等前面的事办完，在浏览的连接上办 `body`。连接出了 `FilesFailure` 以外的错就丢掉，下一件重新连。
    private func serial<T: Sendable>(_ body: @escaping @MainActor (any FileService) async throws -> T) async throws -> T {
        let previous = tail
        let task = Task { @MainActor () async throws -> T in
            await previous?.value
            let service: any FileService
            if let connection {
                service = connection
            } else {
                guard !closed else { throw CancellationError() }
                service = try await open(machine)
                guard !closed else {
                    service.close()
                    throw CancellationError()
                }
                connection = service
            }
            do {
                return try await body(service)
            } catch let failure as FilesFailure {
                throw failure
            } catch {
                service.close()
                if connection === service { connection = nil }
                throw error
            }
        }
        tail = Task { _ = try? await task.value }
        return try await task.value
    }
}

/// 预览、编辑一个文件：读开头（图片最多 `imageLimit`，别的最多 `limit` 字节），认成图片、文本或别的；整个读下来的文本可以
/// 改了存回去，存的时候带着读到的版本，文件在电脑上被改过就不覆盖，问用户。
@Observable
@MainActor
public final class FilePreviewModel {
    public enum Content: Hashable, Sendable {
        case loading
        case image(Data)
        /// `whole` 为假时只读了开头，不能改。
        case text(String, whole: Bool)
        /// 不是能预览的文件，只能下载。
        case binary
        case failed(String)
    }

    /// 预览文本最多读这么多字节。
    public static let limit: UInt64 = 1 << 20
    /// 预览图片最多读这么多字节，再大的只能下载。
    public static let imageLimit: UInt64 = 32 << 20

    public let entry: FileEntry
    public private(set) var content: Content = .loading
    /// 在存。
    public private(set) var isSaving = false
    /// 存的时候发现文件在电脑上被改过了，等用户选覆盖还是放弃。
    public var conflict = false
    public var errorMessage: String?

    @ObservationIgnored private let browser: FileBrowserModel
    /// `entry` 所在的目录，存回去时用；列表之后换了目录也不跟着变。
    @ObservationIgnored private let dir: String?
    @ObservationIgnored private var version: FileVersion?

    /// `entry` 要是浏览页现在列着的目录里的一项。
    public init(entry: FileEntry, browser: FileBrowserModel) {
        self.entry = entry
        self.browser = browser
        dir = browser.listing?.path
    }

    public var isEditable: Bool {
        if case .text(_, whole: true) = content { return true }
        return false
    }

    public func load() async {
        content = .loading
        do {
            let max = Self.isImage(entry.name) ? Self.imageLimit : Self.limit
            let read = try await browser.read(entry, max: max)
            version = read.version
            content = Self.classify(read, name: entry.name)
        } catch {
            content = .failed(error.localizedDescription)
        }
    }

    /// 存回 `text`；`overwrite` 时不管电脑上的文件改没改过，照样保留文件的权限。存好返回真。
    public func save(_ text: String, overwrite: Bool = false) async -> Bool {
        guard var version, let dir else { return false }
        isSaving = true
        defer { isSaving = false }
        do {
            if overwrite { version = try await browser.read(entry, max: 0).version }
            self.version = try await browser.write(Data(text.utf8), dir: dir, name: entry.name, mode: .edit(version: version))
            content = .text(text, whole: true)
            return true
        } catch let failure as FilesFailure where failure.kind == .changed {
            conflict = true
        } catch {
            errorMessage = error.localizedDescription
        }
        return false
    }

    static let imageExtensions: Set<String> = ["png", "jpg", "jpeg", "gif", "webp", "heic", "heif", "bmp", "tiff", "tif"]

    static func isImage(_ name: String) -> Bool {
        imageExtensions.contains((name as NSString).pathExtension.lowercased())
    }

    /// 按扩展名认图片（读全了才算），别的按内容：能按 UTF-8 读出来又没有 NUL 的是文本（只读了开头时末尾截断的字
    /// 不算错）。
    static func classify(_ read: FileContent, name: String) -> Content {
        if isImage(name) {
            return read.isWhole ? .image(read.data) : .binary
        }
        var data = read.data
        if data.contains(0) { return .binary }
        for _ in 0..<4 {
            if let text = String(data: data, encoding: .utf8) { return .text(text, whole: read.isWhole) }
            guard !read.isWhole, !data.isEmpty else { break }
            data = data.dropLast()
        }
        return .binary
    }
}

extension FileEntry {
    /// 修改时间。
    public var modified: Date? {
        modifiedMs == 0 ? nil : Date(timeIntervalSince1970: Double(modifiedMs) / 1000)
    }
}
