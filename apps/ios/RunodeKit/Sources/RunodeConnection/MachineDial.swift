import Foundation
import RunodeProtocol

/// `dial` 上 `machine` 的一个服务：过门禁、发 `hello`，限时等电脑的第一条回话，由 `accept` 建成连接，它抛错就是
/// 没连上。交给 `accept` 的解码器里是回话之后已经收到的字节。
func dialService<Reply: Decodable & Sendable, Connection: Sendable>(
    _ machine: MachineRecord, keyStore: any DeviceKeyStore, discovery: any HostDiscovery,
    open: @escaping TransportOpener, tunnel: @escaping TunnelOpener, hello: some Encodable & Sendable,
    accept: @escaping @Sendable (any FrameTransport, FrameDecoder, Reply) throws -> Connection,
    close: @escaping @Sendable (Connection) -> Void
) async throws -> Connection {
    let deviceId = machine.deviceId
    return try await dial(
        machine, keyStore: keyStore, discovery: discovery, open: open, tunnel: tunnel,
        handshake: { transport, key in
            let outcome = try await GateClient.run(over: transport, credential: .auth(deviceId: deviceId, key: key))
            transport.send(try Frame.control(hello).encoded())
            return try await withTimeout(GateClient.timeout, onTimeout: { transport.close() }) {
                var reader = FrameReader(transport: transport, decoder: outcome.decoder)
                let reply = try JSONDecoder().decode(Reply.self, from: try await reader.nextControl())
                return try accept(transport, reader.decoder, reply)
            }
        },
        close: close)
}

/// 连上 `machine`、过门禁后在连接上做 `handshake`，返回它的结果。Bonjour 找到的地址、记着的地址（上次成功的、
/// 二维码里的，按顺序试）和跨网络的 iroh 同时试，谁先握完手用谁：组播不通的 Wi-Fi 上 Bonjour 要等满超时，
/// 记着的地址不跟着等；iroh 晚 `tunnelDelay` 才拨，在同一个局域网里时直连先到。晚到的那条也握完了手就交给
/// `close`。不能重试的失败（`LinkFailure.isFatal`）不等别的几条、直接报；都失败时报先到的那个不是「没有地址」
/// 的错，有限速的拒绝时报它，调用方才会等最长的退避。
func dial<Connection: Sendable>(
    _ machine: MachineRecord, keyStore: any DeviceKeyStore, discovery: any HostDiscovery,
    open: @escaping TransportOpener, tunnel: @escaping TunnelOpener,
    handshake: @escaping @Sendable (any FrameTransport, StoredDeviceKey) async throws -> Connection,
    close: @escaping @Sendable (Connection) -> Void
) async throws -> Connection {
    guard let key = try keyStore.key(for: machine.id) else { throw LinkFailure.missingKey }
    let attempt: @Sendable (@Sendable () async throws -> any FrameTransport) async throws -> Connection = { connect in
        let transport = try await connect()
        return try await withTaskCancellationHandler {
            do {
                return try await handshake(transport, key)
            } catch {
                transport.close()
                throw error
            }
        } onCancel: {
            transport.close()
        }
    }
    let fallback = machine.fallbackTargets
    let fingerprint = machine.fingerprint
    return try await withThrowingTaskGroup(of: Connection.self) { group in
        group.addTask {
            try await firstSuccess(of: fallback) { target in try await attempt { try await open(target, fingerprint) } }
        }
        group.addTask {
            guard let found = await discovery.locate(fingerprint, timeout: .seconds(2)) else {
                throw LinkFailure.noAddress
            }
            return try await attempt { try await open(found, fingerprint) }
        }
        if let node = machine.node {
            let id = machine.id
            group.addTask {
                try await Task.sleep(for: tunnelDelay)
                let secret = try keyStore.tunnelSecret(for: id)
                return try await attempt { try await tunnel(node, fingerprint, secret) }
            }
        }
        var winner: Connection?
        var failure: (any Error)?
        var fatal: LinkFailure?
        // 有了结果也把另一条等完：它可能也连上了，要关掉，不能留着一条没人读的连接。
        while let result = await group.nextResult() {
            switch result {
            case .success(let connection) where winner == nil && fatal == nil:
                winner = connection
                group.cancelAll()
            case .success(let connection):
                close(connection)
            case .failure(let error as LinkFailure) where error.isFatal && winner == nil:
                fatal = fatal ?? error
                group.cancelAll()
            case .failure(let error):
                if failure == nil || (failure as? LinkFailure) == .noAddress
                    || (error as? LinkFailure) == .rejected(.rateLimited)
                {
                    failure = error
                }
            }
        }
        if let fatal { throw fatal }
        if let winner { return winner }
        throw failure ?? LinkFailure.noAddress
    }
}
