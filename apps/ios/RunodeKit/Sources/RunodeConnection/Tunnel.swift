import Foundation
import IrohLib
import Network
import RunodeProtocol
import Synchronization

/// 局域网和跨网络一起试时，iroh 晚这么久才拨：在同一个局域网里时直连先过门禁，不白占中继。
let tunnelDelay: Duration = .milliseconds(500)

/// 经 iroh 按电脑的公钥（`MachineRecord.node`）开一条连接，手机这头的端点用 `secret` 这把私钥；真的实现是
/// `IrohDialer.open`，测试换成假的。
public typealias TunnelOpener =
    @Sendable (_ node: String, _ fingerprint: CertificateFingerprint, _ secret: Data) async throws -> any FrameTransport

/// 关掉用 `secret` 建的 iroh 端点；真的实现是 `IrohDialer.forget(secret:)`，测试换成假的。
public typealias TunnelCloser = @Sendable (_ secret: Data) async -> Void

/// 同时留着的 iroh 端点最多几个。
let tunnelEndpointLimit = 8

/// 跨网络连电脑：iroh 按电脑的公钥拨号，先打洞直连，打不通走中继。连接上开一条双向流，流上跑的和局域网的
/// TCP 一样是 TLS 加门禁。Network.framework 的 TLS 只能开在真的网络连接上，所以在本机回环地址上起一个只接
/// 一条连接的代理接到流上，`TLSChannel` 连它。每把私钥一个 iroh 端点，第一次用它拨号时建，最多留
/// `tunnelEndpointLimit` 个（`TunnelEndpointPool`）。
public actor IrohDialer {
    public static let shared = IrohDialer()
    /// 正在建或者建好了的端点；同一把私钥同时拨号时共用同一次建。
    private var pool = TunnelEndpointPool<Task<Endpoint, any Error>>(limit: tunnelEndpointLimit)

    public func open(node: String, fingerprint: CertificateFingerprint, secret: Data) async throws -> any FrameTransport {
        let id: EndpointId
        do {
            id = try EndpointId.fromString(s: node)
        } catch {
            throw LinkFailure.protocolViolation(String(localized: "电脑报的跨网络地址不对"))
        }
        let (endpoint, lease) = try await bound(secret: secret)
        do {
            return try await Self.connect(endpoint, to: id, fingerprint: fingerprint) {
                Task { await self.giveBack(lease) }
            }
        } catch {
            giveBack(lease)
            throw error
        }
    }

    /// 关掉 `secret` 的端点，经它开着的连接一起断掉。
    public func forget(secret: Data) {
        close(pool.remove(secret).map { [$0] } ?? [])
    }

    /// 在 `shared` 上 `open`。
    public static func open(
        node: String, fingerprint: CertificateFingerprint, secret: Data
    ) async throws -> any FrameTransport {
        try await shared.open(node: node, fingerprint: fingerprint, secret: secret)
    }

    /// 在 `shared` 上 `forget`。
    public static func forget(secret: Data) async {
        await shared.forget(secret: secret)
    }

    /// 在 `endpoint` 上开一条到 `id` 的连接；连接关掉时调 `release`。
    private static func connect(
        _ endpoint: Endpoint, to id: EndpointId, fingerprint: CertificateFingerprint,
        release: @escaping @Sendable () -> Void
    ) async throws -> any FrameTransport {
        let connection: Connection
        let stream: BiStream
        do {
            (connection, stream) = try await abandoningOnCancel {
                let connection = try await endpoint.connect(
                    addr: EndpointAddr(id: id, relayUrl: nil, addresses: []), alpn: Data(tunnelALPN.utf8))
                do {
                    return (connection, try await connection.openBi())
                } catch {
                    try? connection.close(errorCode: 0, reason: Data())
                    throw error
                }
            } discard: { connection, _ in
                try? connection.close(errorCode: 0, reason: Data())
            }
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            throw LinkFailure.connectionFailed(error.localizedDescription)
        }
        let proxy: LoopbackProxy
        do {
            proxy = try await LoopbackProxy.start(stream: stream)
        } catch {
            try? connection.close(errorCode: 0, reason: Data())
            throw error
        }
        do {
            let tls = try await TLSChannel.open(to: proxy.target, fingerprint: fingerprint)
            return TunnelledTransport(tls: tls, proxy: proxy, connection: connection, release: release)
        } catch {
            proxy.close()
            try? connection.close(errorCode: 0, reason: Data())
            throw error
        }
    }

    /// `secret` 的端点和借它的凭据，用完要 `giveBack`。等着的时候凭据也拿着，端点不会被收掉。
    private func bound(secret: Data) async throws -> (Endpoint, TunnelEndpointPool<Task<Endpoint, any Error>>.Lease) {
        while let (binding, lease) = pool.borrow(secret) {
            if let endpoint = try? await binding.value, !endpoint.isClosed() { return (endpoint, lease) }
            // 建失败了或者已经关了；别的拨号已经换上了新的时不动它，再借一遍。
            _ = pool.remove(lease)
        }
        let task = Task {
            let builder = EndpointBuilder()
            builder.applyN0()
            try builder.secretKey(bytes: secret)
            return try await builder.bind()
        }
        let (lease, evicted) = pool.insert(task, for: secret)
        close(evicted)
        do {
            return (try await task.value, lease)
        } catch {
            _ = pool.remove(lease)
            throw LinkFailure.connectionFailed(error.localizedDescription)
        }
    }

    private func giveBack(_ lease: TunnelEndpointPool<Task<Endpoint, any Error>>.Lease) {
        close(pool.giveBack(lease))
    }

    private func close(_ endpoints: [Task<Endpoint, any Error>]) {
        for endpoint in endpoints {
            Task { try? await endpoint.value.close() }
        }
    }
}

/// 跑不理会取消的 `work`（iroh-ffi 的异步调用取消了也要等到它自己成功或超时）：取消时马上抛
/// `CancellationError`，不等它；它晚到的结果交给 `discard` 收掉。
func abandoningOnCancel<T: Sendable>(
    _ work: @escaping @Sendable () async throws -> T,
    discard: @escaping @Sendable (T) -> Void
) async throws -> T {
    let waiter = Abandonable<T>()
    return try await withTaskCancellationHandler {
        try await withCheckedThrowingContinuation { continuation in
            guard waiter.arm(continuation) else { return }
            Task {
                let result: Result<T, any Error>
                do {
                    result = .success(try await work())
                } catch {
                    result = .failure(error)
                }
                if !waiter.finish(result), case .success(let value) = result { discard(value) }
            }
        }
    } onCancel: {
        waiter.cancel()
    }
}

/// `abandoningOnCancel` 的续体，结果和取消谁先到都只恢复一次。
private final class Abandonable<T: Sendable>: Sendable {
    private enum State {
        case idle
        case waiting(CheckedContinuation<T, any Error>)
        case cancelled
        case done
    }

    private let state = Mutex(State.idle)

    /// 已经取消时当场抛出，为假。
    func arm(_ continuation: CheckedContinuation<T, any Error>) -> Bool {
        let cancelled = state.withLock { state in
            if case .cancelled = state {
                state = .done
                return true
            }
            state = .waiting(continuation)
            return false
        }
        if cancelled { continuation.resume(throwing: CancellationError()) }
        return !cancelled
    }

    /// 交出 `work` 的结果；已经因取消恢复过时为假，结果没人要。
    func finish(_ result: Result<T, any Error>) -> Bool {
        guard let continuation = take() else { return false }
        continuation.resume(with: result)
        return true
    }

    func cancel() {
        let continuation = state.withLock { state -> CheckedContinuation<T, any Error>? in
            if case .waiting(let continuation) = state {
                state = .done
                return continuation
            }
            state = .cancelled
            return nil
        }
        continuation?.resume(throwing: CancellationError())
    }

    private func take() -> CheckedContinuation<T, any Error>? {
        state.withLock { state in
            guard case .waiting(let continuation) = state else { return nil }
            state = .done
            return continuation
        }
    }
}

/// 经 iroh 的 TLS 连接。对方地址不报：报的是本机代理，不是电脑的，不能记成下次先试的地址。
final class TunnelledTransport: FrameTransport {
    private let tls: TLSChannel
    private let proxy: LoopbackProxy
    private let connection: Connection
    private let release: @Sendable () -> Void
    private let released = OnceFlag()

    /// `release` 在关掉（或者没关就放掉）时调一次。
    init(tls: TLSChannel, proxy: LoopbackProxy, connection: Connection, release: @escaping @Sendable () -> Void) {
        self.tls = tls
        self.proxy = proxy
        self.connection = connection
        self.release = release
    }

    deinit {
        if released.claim() { release() }
    }

    func receive() async throws -> Data? { try await tls.receive() }
    func send(_ data: Data) { tls.send(data) }
    func sendAndWait(_ data: Data) async throws { try await tls.sendAndWait(data) }
    func exporter() throws -> Data { try tls.exporter() }
    var remoteAddress: String? { nil }

    func close() {
        tls.close()
        proxy.close()
        try? connection.close(errorCode: 0, reason: Data())
        if released.claim() { release() }
    }
}

/// 本机回环地址上只接一条连接的 TCP 代理，两个方向搬到 iroh 的双向流上，两边都说完为止。
final class LoopbackProxy: Sendable {
    let target: TransportTarget
    private let listener: NWListener
    private let accepted = Mutex<NWConnection?>(nil)
    private let pumps = Mutex<[Task<Void, Never>]>([])

    private init(target: TransportTarget, listener: NWListener) {
        self.target = target
        self.listener = listener
    }

    static func start(stream: BiStream) async throws -> LoopbackProxy {
        let parameters = NWParameters.tcp
        parameters.requiredLocalEndpoint = .hostPort(host: .ipv4(.loopback), port: .any)
        let listener = try NWListener(using: parameters)
        let queue = DispatchQueue(label: "dev.runode.tunnel")
        let once = OnceFlag()
        let port: NWEndpoint.Port = try await withCheckedThrowingContinuation { continuation in
            // 回调都不强引用 `listener`：它持有回调，强引用会成环，关掉以后也放不掉。
            listener.stateUpdateHandler = { [weak listener] state in
                switch state {
                case .ready:
                    if let port = listener?.port, once.claim() { continuation.resume(returning: port) }
                case .failed(let error):
                    if once.claim() { continuation.resume(throwing: LinkFailure.connectionFailed(error.localizedDescription)) }
                case .cancelled:
                    if once.claim() { continuation.resume(throwing: CancellationError()) }
                default:
                    break
                }
            }
            listener.newConnectionHandler = { _ in }
            listener.start(queue: queue)
        }
        let target = TransportTarget(endpoint: .hostPort(host: .ipv4(.loopback), port: port), label: "iroh")
        let proxy = LoopbackProxy(target: target, listener: listener)
        listener.newConnectionHandler = { [weak proxy] connection in
            guard let proxy, proxy.accepted.withLock({ $0 == nil }) else { return connection.cancel() }
            proxy.accepted.withLock { $0 = connection }
            proxy.listener.cancel()
            connection.start(queue: queue)
            proxy.pump(connection, stream)
        }
        return proxy
    }

    private func pump(_ connection: NWConnection, _ stream: BiStream) {
        let up = Task {
            let send = stream.send()
            while let data = await Self.receive(connection) {
                guard (try? await send.writeAll(buf: data)) != nil else { break }
            }
            try? await send.finish()
        }
        let down = Task {
            let recv = stream.recv()
            while let data = try? await recv.read(sizeLimit: 64 << 10), !data.isEmpty {
                guard await Self.send(connection, data) else { break }
            }
            connection.send(content: nil, contentContext: .finalMessage, isComplete: true, completion: .idempotent)
        }
        pumps.withLock { $0 = [up, down] }
    }

    /// 下一块字节；对方说完或者出错时为空。
    private static func receive(_ connection: NWConnection) async -> Data? {
        await withCheckedContinuation { continuation in
            connection.receive(minimumIncompleteLength: 1, maximumLength: 64 << 10) { data, _, isComplete, error in
                if let data, !data.isEmpty {
                    continuation.resume(returning: data)
                } else if isComplete || error != nil {
                    continuation.resume(returning: nil)
                } else {
                    continuation.resume(returning: Data())
                }
            }
        }
    }

    /// 写完这块再返回，慢的一方压住快的一方；写失败时为假。
    private static func send(_ connection: NWConnection, _ data: Data) async -> Bool {
        await withCheckedContinuation { continuation in
            connection.send(content: data, completion: .contentProcessed { error in continuation.resume(returning: error == nil) })
        }
    }

    func close() {
        listener.cancel()
        accepted.withLock { $0?.cancel() }
        pumps.withLock { $0.forEach { $0.cancel() } }
    }
}
