import Foundation
import RunodeProtocol
import Synchronization

/// 管理一台电脑上的文件：找地址、TLS、门禁、`filesHello`，等到电脑的 `ready`。之后一次办一个请求，等回话再办
/// 下一个；同时调两个时后一个的回话会接错，调用方自己排队。传大文件时另开一条，取消就 `close`。
public final class FilesConnection: Sendable {
    private let transport: any FrameTransport
    /// 已经收到、还没切成帧的字节，一个个请求接着用。
    private let decoder: Mutex<FrameDecoder>

    private init(transport: any FrameTransport, decoder: FrameDecoder) {
        self.transport = transport
        self.decoder = Mutex(decoder)
    }

    /// 连上 `machine` 的文件服务。
    public static func open(
        machine: MachineRecord, keyStore: any DeviceKeyStore, discovery: any HostDiscovery,
        open: @escaping TransportOpener = { target, fingerprint in
            try await TLSChannel.open(to: target, fingerprint: fingerprint)
        },
        tunnel: @escaping TunnelOpener = { node, fingerprint, secret in
            try await IrohDialer.shared.open(node: node, fingerprint: fingerprint, secret: secret)
        }
    ) async throws -> FilesConnection {
        let deviceId = machine.deviceId
        return try await dial(
            machine, keyStore: keyStore, discovery: discovery, open: open, tunnel: tunnel,
            handshake: { transport, key in try await handshake(over: transport, deviceId: deviceId, key: key) },
            close: { $0.close() })
    }

    private static func handshake(
        over transport: any FrameTransport, deviceId: String, key: StoredDeviceKey
    ) async throws -> FilesConnection {
        let outcome = try await GateClient.run(over: transport, credential: .auth(deviceId: deviceId, key: key))
        transport.send(try Frame.control(FilesClientMsg.filesHello(version: filesVersion)).encoded())
        let decoder = try await withTimeout(GateClient.timeout, onTimeout: { transport.close() }) {
            var reader = FrameReader(transport: transport, decoder: outcome.decoder)
            switch try JSONDecoder().decode(FilesHostMsg.self, from: try await reader.nextControl()) {
            case .ready:
                return reader.decoder
            case .incompatible(let version):
                throw LinkFailure.incompatible(String(localized: "电脑管理文件的方式是第 \(version) 版，和这个 app 不一样"))
            default:
                throw LinkFailure.protocolViolation(String(localized: "电脑没有先报能不能管理文件"))
            }
        }
        return FilesConnection(transport: transport, decoder: decoder)
    }

    /// 一帧最多带这么多字节，不超过 `maxFilesFrame`。
    static let chunkSize = 256 << 10

    /// 等一次回话、一块内容各自最多等这么久：电脑合盖睡着时连接不断，不设上限就一直等下去。
    static let replyTimeout: Duration = .seconds(60)

    /// 每传一块报一次：已经传了的字节数、总字节数。
    public typealias Progress = @Sendable (_ done: UInt64, _ total: UInt64) -> Void

    /// 列目录，`path` 为空时列家目录。
    public func list(_ path: String?) async throws -> FileListing {
        switch try await ask(.list(path: path)) {
        case let .listing(path, parent, entries, truncated):
            return FileListing(path: path, parent: parent, entries: entries, truncated: truncated)
        case let reply: throw unexpected(reply)
        }
    }

    /// 读文件的前 `max` 个字节。
    public func read(_ path: String, max: UInt64) async throws -> FileContent {
        let buffer = Mutex(Data())
        let (size, version) = try await receive(path, max: max, progress: nil) { chunk in
            buffer.withLock { $0.append(chunk) }
        }
        return FileContent(data: buffer.withLock { $0 }, size: size, version: version)
    }

    /// 把整个文件一块块地写进手机上的 `destination`（已有的换掉），不整个读进内存。
    public func download(_ path: String, to destination: URL, progress: Progress? = nil) async throws {
        FileManager.default.createFile(atPath: destination.path(percentEncoded: false), contents: nil)
        let handle = try FileHandle(forWritingTo: destination)
        defer { try? handle.close() }
        _ = try await receive(path, max: .max, progress: progress) { chunk in try handle.write(contentsOf: chunk) }
    }

    /// 把 `data` 写成电脑上 `dir` 下的 `name`，回写好后的版本。
    public func write(_ data: Data, dir: String, name: String, mode: WriteMode) async throws -> FileVersion {
        try await send(dir: dir, name: name, mode: mode, length: UInt64(data.count), progress: nil) { offset, count in
            let start = data.startIndex + Int(offset)
            return data[start..<(start + count)]
        }
    }

    /// 从手机上的文件一块块读着传成电脑上 `dir` 下的 `name`，不整个读进内存，回写好后的版本。
    public func upload(
        file: URL, dir: String, name: String, mode: WriteMode, progress: Progress? = nil
    ) async throws -> FileVersion {
        let size = try FileManager.default.attributesOfItem(atPath: file.path(percentEncoded: false))[.size] as? UInt64 ?? 0
        let handle = try FileHandle(forReadingFrom: file)
        defer { try? handle.close() }
        return try await send(dir: dir, name: name, mode: mode, length: size, progress: progress) { _, count in
            guard let chunk = try handle.read(upToCount: count), chunk.count == count else {
                throw CocoaError(.fileReadCorruptFile, userInfo: [NSURLErrorKey: file])
            }
            return chunk
        }
    }

    public func create(dir: String, name: String, isDir: Bool) async throws {
        try expectDone(try await ask(.create(dir: dir, name: name, isDir: isDir)))
    }

    public func rename(_ path: String, to name: String) async throws {
        try expectDone(try await ask(.rename(path: path, name: name)))
    }

    /// 移到电脑的废纸篓。
    public func trash(_ path: String) async throws {
        try expectDone(try await ask(.trash(path: path)))
    }

    public func close() {
        transport.close()
    }

    // MARK: - 收发

    private func ask(_ message: FilesClientMsg) async throws -> FilesHostMsg {
        transport.send(try Frame.control(message).encoded())
        return try await reply()
    }

    /// 下一条回话；`failed` 换成 `FilesFailure` 抛出。
    private func reply() async throws -> FilesHostMsg {
        let message: FilesHostMsg = try await reading { reader in
            try JSONDecoder().decode(FilesHostMsg.self, from: try await reader.nextControl())
        }
        if case let .failed(kind, message) = message { throw FilesFailure(kind: kind, message: message) }
        return message
    }

    /// 发 `read`，把随后的内容一块块交给 `sink`，回整个文件的大小和版本。
    private func receive(
        _ path: String, max: UInt64, progress: Progress?, sink: @escaping @Sendable (Data) throws -> Void
    ) async throws -> (UInt64, FileVersion) {
        guard case let .content(len, size, version) = try await ask(.read(path: path, max: max)) else {
            close()
            throw LinkFailure.protocolViolation(String(localized: "电脑没有回文件的内容"))
        }
        var received: UInt64 = 0
        do {
            while received < len {
                let payload = try await reading { reader in
                    let frame = try await reader.next()
                    guard frame.kind == .media, frame.channel == 0 else {
                        throw LinkFailure.protocolViolation(String(localized: "文件的内容里夹着类型 \(frame.kind.rawValue) 的帧"))
                    }
                    return frame.payload
                }
                received += UInt64(payload.count)
                guard received <= len else {
                    throw LinkFailure.protocolViolation(String(localized: "电脑发来的内容比说好的长"))
                }
                try sink(payload)
                progress?(received, len)
            }
        } catch {
            // 内容没收全，后面的帧对不上了。
            close()
            throw error
        }
        return (size, version)
    }

    /// 报长度，按 `chunkSize` 分块逐块交给网络栈，再等电脑回话。`read` 给出从 `offset` 起的 `count` 个字节。
    private func send(
        dir: String, name: String, mode: WriteMode, length: UInt64, progress: Progress?,
        read: (_ offset: UInt64, _ count: Int) throws -> Data
    ) async throws -> FileVersion {
        // 电脑要把超限的内容收完才回绝，在这里先拦下，省得白传。
        let limit = if case .edit = mode { maxEditBytes } else { maxWriteBytes }
        guard length <= limit else { throw FilesFailure(kind: .tooLarge, message: "\(length) bytes is over \(limit)") }
        let transport = transport
        do {
            transport.send(try Frame.control(FilesClientMsg.write(dir: dir, name: name, len: length, mode: mode)).encoded())
            var offset: UInt64 = 0
            while offset < length {
                let count = Int(min(UInt64(Self.chunkSize), length - offset))
                let frame = try Frame(kind: .media, channel: 0, payload: read(offset, count)).encoded()
                try await withTimeout(Self.replyTimeout, onTimeout: { transport.close() }) {
                    try await transport.sendAndWait(frame)
                }
                offset += UInt64(count)
                progress?(offset, length)
            }
        } catch {
            // 长度报出去了、内容没发全，电脑那边接不上了。
            transport.close()
            throw error
        }
        switch try await reply() {
        case let .written(version): return version
        case let reply: throw unexpected(reply)
        }
    }

    /// 在接着上次的解码器上读，限时；超时关掉连接。
    private func reading<T: Sendable>(_ body: @escaping @Sendable (inout FrameReader) async throws -> T) async throws -> T {
        let transport = transport
        let start = decoder.withLock { $0 }
        let (value, rest) = try await withTimeout(Self.replyTimeout, onTimeout: { transport.close() }) {
            var reader = FrameReader(transport: transport, decoder: start)
            let value = try await body(&reader)
            return (value, reader.decoder)
        }
        decoder.withLock { $0 = rest }
        return value
    }

    private func expectDone(_ reply: FilesHostMsg) throws {
        guard case .done = reply else { throw unexpected(reply) }
    }

    private func unexpected(_ reply: FilesHostMsg) -> Error {
        close()
        return LinkFailure.protocolViolation(String(localized: "电脑回的话对不上请求"))
    }
}

/// 列出来的一个目录。
public struct FileListing: Hashable, Sendable {
    /// 电脑上实际列的目录。
    public var path: String
    /// 上一级，已经是根时为空。
    public var parent: String?
    /// 目录在前，各自按名字排好。
    public var entries: [FileEntry]
    /// 项太多，没列全。
    public var truncated: Bool

    public init(path: String, parent: String?, entries: [FileEntry], truncated: Bool) {
        self.path = path
        self.parent = parent
        self.entries = entries
        self.truncated = truncated
    }
}

/// 读到的文件开头。
public struct FileContent: Hashable, Sendable {
    public var data: Data
    /// 整个文件的字节数，比 `data` 长时后面没读。
    public var size: UInt64
    public var version: FileVersion

    public var isWhole: Bool { UInt64(data.count) == size }

    public init(data: Data, size: UInt64, version: FileVersion) {
        self.data = data
        self.size = size
        self.version = version
    }
}

/// 电脑办不了一个请求，连接照旧能用。
public struct FilesFailure: LocalizedError, Hashable, Sendable {
    public var kind: FailureKind
    /// 电脑给的原因，英文。
    public var message: String

    public init(kind: FailureKind, message: String) {
        self.kind = kind
        self.message = message
    }

    public var errorDescription: String? {
        switch kind {
        case .notFound: String(localized: "电脑上找不到这个文件或文件夹")
        case .exists: String(localized: "已经有同名的文件或文件夹了")
        case .changed: String(localized: "文件在电脑上被改过了")
        case .tooLarge: String(localized: "文件太大了")
        case .badName: String(localized: "名字不能为空，不能带 / 或 \\，也不能是 . 或 ..")
        case .other, .unknown: String(localized: "电脑没能办成：\(message)")
        }
    }
}
