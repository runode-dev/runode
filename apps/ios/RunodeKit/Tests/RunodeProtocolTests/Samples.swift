import Foundation

/// 仓库的根目录。
let repository: URL = URL(filePath: #filePath)
    .deletingLastPathComponent()  // RunodeProtocolTests
    .deletingLastPathComponent()  // Tests
    .deletingLastPathComponent()  // RunodeKit
    .deletingLastPathComponent()  // ios
    .deletingLastPathComponent()  // apps
    .deletingLastPathComponent()  // 仓库根

/// 宿主 `runode_protocol` 的一组样例，都在样例目录下名叫 `folder` 的目录里。
protocol SampleDirectory {
    static var folder: String { get }
}

extension SampleDirectory {
    static func data(_ name: String) throws -> Data {
        try Data(contentsOf: repository.appending(path: "crates/protocol/tests/fixtures/\(folder)/\(name)"))
    }
}
