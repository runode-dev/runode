import CryptoKit
import Foundation
import RunodeProtocol
import Testing

@testable import RunodeConnection

/// 管理文件的连接：门禁后先发 `files_hello`，等电脑的 `ready`；之后一问一答，文件的内容走 `media` 帧。
@Suite struct FilesConnectionTests {
    let machine = MachineRecord.sample()
    let keys = MemoryDeviceKeyStore()
    let supply = TransportSupply()

    init() throws {
        try keys.save(StoredDeviceKey(kind: .software, data: P256.Signing.PrivateKey().rawRepresentation), for: machine.id)
    }

    /// 扮演电脑走完门禁，收下 `files_hello` 后回 `reply`。
    func admit(_ host: inout FakeHost, reply: String = #"{"type":"ready"}"#) async throws {
        host.challenge()
        _ = try #require(try await host.readControl())
        host.send(.accepted(deviceId: machine.deviceId))
        let hello = try #require(try await host.readControl())
        #expect(hello["type"] as? String == "files_hello")
        #expect(hello["version"] as? Int == Int(filesVersion))
        host.send(json: reply)
    }

    func open() async throws -> FilesConnection {
        try await FilesConnection.open(machine: machine, keyStore: keys, discovery: NoDiscovery(), open: supply.opener)
    }

    func connect() async throws -> (FilesConnection, FakeHost) {
        let transport = FakeTransport()
        supply.add(transport)
        var host = FakeHost(transport)
        async let opened = open()
        try await admit(&host)
        return (try await opened, host)
    }

    func bytes(_ count: Int) -> Data {
        Data((0..<count).map { UInt8(truncatingIfNeeded: $0 * 7) })
    }

    @Test func chunksFitInAFrame() {
        #expect(FilesConnection.chunkSize <= maxFilesFrame)
    }

    @Test func listsADirectory() async throws {
        let (connection, admitted) = try await connect()
        var host = admitted
        let listing = Task { try await connection.list(nil) }
        let request = try #require(try await host.readControl())
        #expect(request["type"] as? String == "list")
        host.send(
            json: #"""
                {"type":"listing","path":"/u/项目","parent":"/u","entries":[{"name":"src","path":"/u/项目/src","is_dir":true,"size":0,"modified_ms":1},{"name":"a.md","path":"/u/项目/a.md","is_dir":false,"size":3,"modified_ms":2}]}
                """#)
        let read = try await listing.value
        #expect(read.path == "/u/项目" && read.parent == "/u" && !read.truncated)
        #expect(read.entries.map(\.name) == ["src", "a.md"])
    }

    /// 读文件：`content` 之后的内容帧接起来；同一条连接接着办下一件。
    @Test func readsContentFrames() async throws {
        let (connection, admitted) = try await connect()
        var host = admitted
        let content = bytes(1000)
        let reading = Task { try await connection.read("/a.txt", max: 4096) }
        let request = try #require(try await host.readControl())
        #expect(request["type"] as? String == "read" && request["max"] as? Int == 4096)
        host.send(json: #"{"type":"content","len":1000,"size":5000,"version":{"size":5000,"modified_ms":7}}"#)
        host.send(frame: Frame(kind: .media, channel: 0, payload: content.prefix(400)))
        host.send(frame: Frame(kind: .media, channel: 0, payload: content.suffix(600)))
        let read = try await reading.value
        #expect(read.data == content && read.size == 5000 && !read.isWhole)
        #expect(read.version == FileVersion(size: 5000, modifiedMs: 7))

        let renaming = Task { try await connection.rename("/a.txt", to: "b.txt") }
        let rename = try #require(try await host.readControl())
        #expect(rename["type"] as? String == "rename" && rename["name"] as? String == "b.txt")
        host.send(json: #"{"type":"done"}"#)
        try await renaming.value
    }

    /// 下载一块块写进手机上的文件，按块报进度。
    @Test func downloadsIntoAFile() async throws {
        let (connection, admitted) = try await connect()
        var host = admitted
        let content = bytes(3000)
        let destination = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: destination) }
        let downloading = Task { try await connection.download("/big.bin", to: destination) }
        _ = try #require(try await host.readControl())
        host.send(json: #"{"type":"content","len":3000,"size":3000,"version":{"size":3000,"modified_ms":1}}"#)
        for start in stride(from: 0, to: 3000, by: 1000) {
            host.send(frame: Frame(kind: .media, channel: 0, payload: content[start..<(start + 1000)]))
        }
        try await downloading.value
        #expect(try Data(contentsOf: destination) == content)
    }

    /// 写文件：先报长度和方式，再分块发内容，等 `written`。
    @Test func writesInChunks() async throws {
        let (connection, admitted) = try await connect()
        var host = admitted
        let content = bytes(FilesConnection.chunkSize + 10)
        let version = FileVersion(size: 3, modifiedMs: 9)
        let writing = Task { try await connection.write(content, dir: "/d", name: "n", mode: .edit(version: version)) }
        let header = try #require(try await host.readControl())
        #expect(header["type"] as? String == "write" && header["len"] as? Int == content.count)
        let mode = try #require(header["mode"] as? [String: Any])
        #expect(mode["kind"] as? String == "edit")
        var received = Data()
        while received.count < content.count {
            let frame = try #require(try await host.readFrame())
            #expect(frame.kind == .media)
            received.append(frame.payload)
        }
        #expect(received == content)
        host.send(json: #"{"type":"written","version":{"size":265,"modified_ms":10}}"#)
        #expect(try await writing.value == FileVersion(size: 265, modifiedMs: 10))
    }

    /// 超过上限的编辑不发出去就回绝，连接照旧能用。
    @Test func anOversizedEditIsRefusedWithoutSending() async throws {
        let (connection, admitted) = try await connect()
        var host = admitted
        let oversized = Data(count: Int(maxEditBytes) + 1)
        await #expect(throws: FilesFailure.self) {
            _ = try await connection.write(oversized, dir: "/d", name: "n", mode: .edit(version: FileVersion(size: 3, modifiedMs: 9)))
        }
        let listing = Task { try await connection.list(nil) }
        let request = try #require(try await host.readControl())
        #expect(request["type"] as? String == "list")
        host.send(json: #"{"type":"listing","path":"/","entries":[]}"#)
        #expect(try await listing.value.path == "/")
    }

    /// 电脑办不了时报 `FilesFailure`，连接照旧能用。
    @Test func aFailureKeepsTheConnection() async throws {
        let (connection, admitted) = try await connect()
        var host = admitted
        let creating = Task { try await connection.create(dir: "/d", name: "x", isDir: true) }
        _ = try #require(try await host.readControl())
        host.send(json: #"{"type":"failed","kind":"exists","message":"File exists"}"#)
        await #expect(throws: FilesFailure(kind: .exists, message: "File exists")) { try await creating.value }

        let trashing = Task { try await connection.trash("/d/x") }
        _ = try #require(try await host.readControl())
        host.send(json: #"{"type":"done"}"#)
        try await trashing.value
    }

    @Test func aDifferentVersionIsIncompatible() async throws {
        let transport = FakeTransport()
        supply.add(transport)
        var host = FakeHost(transport)
        let opened = Task { try await open() }
        try await admit(&host, reply: #"{"type":"incompatible","version":9}"#)
        await #expect(throws: LinkFailure.self) { _ = try await opened.value }
    }
}
