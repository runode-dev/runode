import Foundation

/// 管理电脑上的文件的这套消息的版本，要等于宿主的 `runode_protocol::remote_files::FILES_VERSION`，否则电脑回
/// `Incompatible` 后断开。
public let filesVersion: UInt32 = 1

/// 一帧 `FrameKind.media` 的载荷最多这么多字节，要等于宿主的 `runode_protocol::remote_files::MAX_FILES_FRAME`，
/// 否则手机发的帧可能超了电脑的上限，被电脑断开。
public let maxFilesFrame = 1 << 20

/// 上传的文件最多这么多字节，要等于宿主的 `runode_protocol::remote_files::MAX_WRITE_BYTES`。
public let maxWriteBytes: UInt64 = 4 << 30

/// 存改过的文本最多这么多字节，要等于宿主的 `runode_protocol::remote_files::MAX_EDIT_BYTES`。
public let maxEditBytes: UInt64 = 8 << 20

/// 文件的大小和修改时间（Unix 毫秒），两个都相等就当文件没变过。
public struct FileVersion: Hashable, Sendable, Codable {
    public var size: UInt64
    public var modifiedMs: UInt64

    public init(size: UInt64, modifiedMs: UInt64) {
        self.size = size
        self.modifiedMs = modifiedMs
    }

    private enum CodingKeys: String, CodingKey {
        case size
        case modifiedMs = "modified_ms"
    }
}

/// 目录里的一项。
public struct FileEntry: Hashable, Sendable, Decodable, Identifiable {
    public var name: String
    /// 电脑上的绝对路径，按电脑的写法。
    public var path: String
    /// 指向目录的符号链接也算目录。
    public var isDir: Bool
    /// 文件的字节数，目录为 0。
    public var size: UInt64
    /// 修改时间（Unix 毫秒），读不到时为 0。
    public var modifiedMs: UInt64

    public var id: String { path }

    public init(name: String, path: String, isDir: Bool, size: UInt64, modifiedMs: UInt64) {
        self.name = name
        self.path = path
        self.isDir = isDir
        self.size = size
        self.modifiedMs = modifiedMs
    }

    private enum CodingKeys: String, CodingKey {
        case name, path, size
        case isDir = "is_dir"
        case modifiedMs = "modified_ms"
    }
}

/// `FilesClientMsg.write` 怎么对待已有的同名文件。
public enum WriteMode: Hashable, Sendable {
    /// 只新建，已经有了时电脑回 `FailureKind.exists`。
    case new
    /// 有了就整个换掉。
    case replace
    /// 存改过的文本：文件现在的版本要还是读的时候拿到的 `version`，不然电脑回 `FailureKind.changed`。
    case edit(version: FileVersion)
}

/// 手机发给电脑的消息。一次发一个请求，等电脑回话再发下一个；文件的内容另由 `FrameKind.media` 帧带着。
public enum FilesClientMsg: Hashable, Sendable, Encodable {
    /// 过了门禁后的第一条，这条连接就接到电脑的文件服务。
    case filesHello(version: UInt32)
    /// 列目录，`path` 为空时列家目录。回 `listing`。
    case list(path: String?)
    /// 读普通文件的前 `max` 个字节。回 `content`，随后是内容帧。
    case read(path: String, max: UInt64)
    /// 随后发 `len` 字节的内容帧，写成 `dir` 下的 `name`。回 `written`。
    case write(dir: String, name: String, len: UInt64, mode: WriteMode)
    /// 在 `dir` 下新建空文件或目录 `name`。回 `done`。
    case create(dir: String, name: String, isDir: Bool)
    /// 把 `path` 改名成同一目录下的 `name`。回 `done`。
    case rename(path: String, name: String)
    /// 把 `path` 移到电脑的废纸篓。回 `done`。
    case trash(path: String)

    private enum Keys: String, CodingKey {
        case type, version, path, max, dir, name, len, mode, kind
        case isDir = "is_dir"
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: Keys.self)
        switch self {
        case let .filesHello(version):
            try c.encode("files_hello", forKey: .type)
            try c.encode(version, forKey: .version)
        case let .list(path):
            try c.encode("list", forKey: .type)
            try c.encode(path, forKey: .path)
        case let .read(path, max):
            try c.encode("read", forKey: .type)
            try c.encode(path, forKey: .path)
            try c.encode(max, forKey: .max)
        case let .write(dir, name, len, mode):
            try c.encode("write", forKey: .type)
            try c.encode(dir, forKey: .dir)
            try c.encode(name, forKey: .name)
            try c.encode(len, forKey: .len)
            var m = c.nestedContainer(keyedBy: ModeKeys.self, forKey: .mode)
            switch mode {
            case .new: try m.encode("new", forKey: .kind)
            case .replace: try m.encode("replace", forKey: .kind)
            case let .edit(version):
                try m.encode("edit", forKey: .kind)
                try m.encode(version, forKey: .version)
            }
        case let .create(dir, name, isDir):
            try c.encode("create", forKey: .type)
            try c.encode(dir, forKey: .dir)
            try c.encode(name, forKey: .name)
            try c.encode(isDir, forKey: .isDir)
        case let .rename(path, name):
            try c.encode("rename", forKey: .type)
            try c.encode(path, forKey: .path)
            try c.encode(name, forKey: .name)
        case let .trash(path):
            try c.encode("trash", forKey: .type)
            try c.encode(path, forKey: .path)
        }
    }

    private enum ModeKeys: String, CodingKey {
        case kind, version
    }
}

/// 电脑办不了一个请求的种类，按它挑提示；别的情况看 `message`。
public enum FailureKind: String, Hashable, Sendable, Decodable {
    case notFound = "not_found"
    case exists
    /// 存改过的文本时，文件在读过以后被改过。
    case changed
    case tooLarge = "too_large"
    /// 名字是空的、带分隔符，或者是 `.`、`..`。
    case badName = "bad_name"
    case other
    /// 这个 app 不认识的种类。
    case unknown

    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .unknown
    }
}

/// 电脑发给手机的消息。
public enum FilesHostMsg: Hashable, Sendable, Decodable {
    /// 握手后的第一条。
    case ready
    /// 电脑的版本和这个 app 不同，随后断开。
    case incompatible(version: UInt32)
    /// 回 `list`：实际列的目录、它的上一级（已经是根时为空）、目录里的项（目录在前，按名字排好），以及是不是
    /// 多得没列全。
    case listing(path: String, parent: String?, entries: [FileEntry], truncated: Bool)
    /// 回 `read`：随后的内容帧带着文件的前 `len` 个字节，`size` 是整个文件的字节数。
    case content(len: UInt64, size: UInt64, version: FileVersion)
    /// 回 `write`：写好了，文件现在的版本。
    case written(version: FileVersion)
    /// 回 `create`、`rename`、`trash`。
    case done
    /// 办不了，`message` 是给人看的英文。
    case failed(kind: FailureKind, message: String)
    /// 这个 app 不认识的消息。
    case unknown

    private enum Keys: String, CodingKey {
        case type, version, path, parent, entries, truncated, len, size, kind, message
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        switch try c.decode(String.self, forKey: .type) {
        case "ready": self = .ready
        case "incompatible": self = .incompatible(version: try c.decode(UInt32.self, forKey: .version))
        case "listing":
            self = .listing(
                path: try c.decode(String.self, forKey: .path),
                parent: try c.decodeIfPresent(String.self, forKey: .parent),
                entries: try c.decode([FileEntry].self, forKey: .entries),
                truncated: try c.decodeIfPresent(Bool.self, forKey: .truncated) ?? false)
        case "content":
            self = .content(
                len: try c.decode(UInt64.self, forKey: .len), size: try c.decode(UInt64.self, forKey: .size),
                version: try c.decode(FileVersion.self, forKey: .version))
        case "written": self = .written(version: try c.decode(FileVersion.self, forKey: .version))
        case "done": self = .done
        case "failed":
            self = .failed(
                kind: try c.decode(FailureKind.self, forKey: .kind), message: try c.decode(String.self, forKey: .message))
        default: self = .unknown
        }
    }
}
