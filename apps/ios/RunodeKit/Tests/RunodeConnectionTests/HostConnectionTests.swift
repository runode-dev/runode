import CryptoKit
import Foundation
import RunodeProtocol
import Synchronization
import Testing

@testable import RunodeConnection

/// 连接 actor：门禁加 `Hello`，事件的先后，发的东西按先后写出，断线重连，不能重试的失败停下。
@Suite struct HostConnectionTests {
    let machine = MachineRecord.sample()
    let keys = MemoryDeviceKeyStore()
    let store = MemoryMachineStore()
    let supply = TransportSupply()

    init() throws {
        try keys.save(StoredDeviceKey(kind: .software, data: P256.Signing.PrivateKey().rawRepresentation), for: machine.id)
    }

    /// `record` 不给时连 `machine`，`open` 不给时用 `supply` 里准备好的连接，`networkChange` 不给时当网络一直没变。
    func connection(
        record: MachineRecord? = nil, discovery: any HostDiscovery = NoDiscovery(),
        policy: ReconnectPolicy = ReconnectPolicy(base: .milliseconds(10), maximum: .milliseconds(20)),
        open: TransportOpener? = nil, tunnel: @escaping TunnelOpener = IrohDialer.open(node:fingerprint:secret:),
        networkChange: @escaping @Sendable () async -> Void = { try? await Task.sleep(for: .seconds(3600)) }
    ) -> HostConnection {
        HostConnection(
            machine: record ?? machine, keyStore: keys, machines: store, discovery: discovery,
            identity: ClientIdentity(build: "ios-test", deviceName: "测试 iPhone"), policy: policy,
            open: open ?? supply.opener, tunnel: tunnel, networkChange: networkChange)
    }

    /// 扮演宿主走完门禁和握手，返回 `Hello` 的内容。
    func admit(_ host: inout FakeHost, welcome: String = FakeHost.welcome) async throws -> [String: Any] {
        host.challenge()
        let auth = try #require(try await host.readControl())
        #expect(auth["type"] as? String == "remote_auth")
        host.send(.accepted(deviceId: machine.deviceId))
        let hello = try #require(try await host.readControl())
        host.send(json: welcome)
        return hello
    }

    /// 等到 `ready`，返回它的 generation。
    func waitReady(_ iterator: inout AsyncStream<HostEvent>.Iterator) async -> UInt64? {
        while let event = await iterator.next() {
            if case .ready(let generation) = event { return generation }
        }
        return nil
    }

    /// 连好的一条连接和扮演宿主的一方，`hello` 是宿主收到的 `Hello`。
    struct Connected {
        let link: HostConnection
        let transport: FakeTransport
        var host: FakeHost
        var events: AsyncStream<HostEvent>.Iterator
        let hello: [String: Any]
        let generation: UInt64
    }

    /// 建一条连接，扮演宿主放它进来，等到 `ready`。
    func connected(welcome: String = FakeHost.welcome) async throws -> Connected {
        let transport = FakeTransport()
        supply.add(transport)
        let link = connection()
        var events = await link.events().makeAsyncIterator()
        await link.start()
        var host = FakeHost(transport)
        let hello = try await admit(&host, welcome: welcome)
        let generation = try #require(await waitReady(&events))
        return Connected(link: link, transport: transport, host: host, events: events, hello: hello, generation: generation)
    }

    /// `keepAwake` 只发给在 `Welcome` 里说认得它的宿主：宿主对不认得的消息回不带编号的 `Error`，会被别的页面认错。
    @Test(arguments: [false, true]) func keepAwakeOnlyGoesToHostsThatKnowIt(_ knows: Bool) async throws {
        var c = try await connected(
            welcome: knows
                ? FakeHost.welcome.replacingOccurrences(of: "}", with: #","keep_awake":true}"#) : FakeHost.welcome)
        c.link.send(.keepAwake)
        c.link.send(.listSessions)
        let first = try await c.host.readControl()?["type"] as? String
        #expect(first == (knows ? "keep_awake" : "list_sessions"))
        await c.link.stop()
    }

    /// `findCommands` 也只发给在 `Welcome` 里说认得它的宿主。
    @Test(arguments: [false, true]) func findCommandsOnlyGoesToHostsThatKnowIt(_ knows: Bool) async throws {
        var c = try await connected(
            welcome: knows ? FakeHost.welcome.replacingOccurrences(of: "}", with: #","shells":true}"#) : FakeHost.welcome)
        c.link.send(.findCommands(req: 1, path: nil, programs: ["claude"]))
        c.link.send(.listSessions)
        let first = try await c.host.readControl()?["type"] as? String
        #expect(first == (knows ? "find_commands" : "list_sessions"))
        await c.link.stop()
    }

    /// `pastePath` 也只发给在 `Welcome` 里说认得它的宿主，认不认得也同步报给界面。
    @Test(arguments: [false, true]) func pastePathOnlyGoesToHostsThatKnowIt(_ knows: Bool) async throws {
        let transport = FakeTransport()
        supply.add(transport)
        let link = connection()
        #expect(!link.pastesPaths)
        var events = await link.events().makeAsyncIterator()
        await link.start()
        var host = FakeHost(transport)
        let welcome =
            knows ? FakeHost.welcome.replacingOccurrences(of: "}", with: #","paste_path":true}"#) : FakeHost.welcome
        _ = try await admit(&host, welcome: welcome)
        _ = try #require(await waitReady(&events))
        #expect(link.pastesPaths == knows)
        link.send(.pastePath(req: 1, id: SessionId("0123456789abcdef0011223344556677")!, path: "/tmp/a.png"))
        link.send(.listSessions)
        let first = try await host.readControl()?["type"] as? String
        #expect(first == (knows ? "paste_path" : "list_sessions"))
        await link.stop()
    }

    /// `isConnected` 同步跟着连接：连上后为真，宿主断开后为假。
    @Test func isConnectedFollowsTheConnection() async throws {
        let transport = FakeTransport()
        supply.add(transport)
        let link = connection()
        #expect(!link.isConnected)
        var events = await link.events().makeAsyncIterator()
        await link.start()
        var host = FakeHost(transport)
        _ = try await admit(&host)
        _ = try #require(await waitReady(&events))
        #expect(link.isConnected)
        transport.close()
        while let event = await events.next() {
            if case .state(let state) = event, !state.isConnected { break }
        }
        #expect(!link.isConnected)
        await link.stop()
        #expect(!link.isConnected)
    }

    @Test func connectsSaysHelloAndForwardsMessages() async throws {
        // 连接开着时用户改了名字：记地址不能把名字改回去。
        var renamed = machine
        renamed.name = "改过名"
        await store.upsert(renamed)
        var c = try await connected()
        #expect(c.hello["type"] as? String == "hello")
        #expect(c.hello["client"] as? String == "mobile")
        #expect(c.hello["device"] as? String == "测试 iPhone")
        #expect((c.hello["caps"] as? [String: Bool]) == ["snapshot": false, "vt_replay": true, "shell_report": true])

        c.link.send(.listSessions)
        #expect(try await c.host.readControl()?["type"] as? String == "list_sessions")
        // 旧连接的输入丢掉，当前的照常写出。
        c.link.sendInput(Data("stale".utf8), channel: 1, generation: c.generation + 1)
        c.link.sendInput(Data("ls\r".utf8), channel: 1, generation: c.generation)
        let input = try #require(try await c.host.readFrame())
        #expect(input.kind == .input)
        #expect(input.payload == Data("ls\r".utf8))

        c.host.send(json: #"{"type":"bell","id":"0123456789abcdef0011223344556677"}"#)
        c.host.send(frame: Frame(kind: .output, channel: 3, payload: Data("hi".utf8)))
        var sawBell = false
        while let event = await c.events.next() {
            if case .message(.bell) = event { sawBell = true }
            if case .frame(let frame, let frameGeneration) = event {
                #expect(frame.payload == Data("hi".utf8))
                #expect(frameGeneration == c.generation)
                break
            }
        }
        #expect(sawBell)
        // 记下实际连上的地址。
        #expect(await store.all().first?.lastAddress == "192.168.1.20")
        #expect(await store.all().first?.name == "改过名")
        await c.link.stop()
    }

    @Test func helloCarriesTheRenamedDevice() async throws {
        let transport = FakeTransport()
        supply.add(transport)
        let link = connection()
        await link.setDeviceName("书房的 iPhone")
        await link.start()
        var host = FakeHost(transport)
        let hello = try await admit(&host)
        #expect(hello["device"] as? String == "书房的 iPhone")
        await link.stop()
    }

    static let node = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6"

    /// 电脑在挑战里报的跨网络地址记进电脑的记录，下次不在同一个网络时按它拨。
    @Test func remembersTheNodeFromTheChallenge() async throws {
        await store.upsert(machine)
        let transport = FakeTransport()
        supply.add(transport)
        let link = connection()
        var events = await link.events().makeAsyncIterator()
        await link.start()
        var host = FakeHost(transport)
        host.challenge(node: Self.node)
        _ = try await host.readControl()
        host.send(.accepted(deviceId: machine.deviceId))
        _ = try await host.readControl()
        host.send(json: FakeHost.welcome)
        _ = try #require(await waitReady(&events))
        #expect(await store.all().first?.node == Self.node)
        await link.stop()
    }

    /// 记着的地址都连不上时经 iroh 按公钥拨过去，用这台电脑存着的端点私钥，门禁照常走。
    @Test func fallsBackToTheTunnel() async throws {
        var remote = machine
        remote.node = Self.node
        var key = try #require(try keys.key(for: machine.id))
        key.tunnel = Data(repeating: 9, count: 32)
        try keys.save(key, for: machine.id)
        let tunnelled = FakeTransport(remoteAddress: nil)
        let dialed = Mutex<[String]>([])
        let secrets = Mutex<[Data]>([])
        let link = connection(
            record: remote,
            tunnel: { node, _, secret in
                dialed.withLock { $0.append(node) }
                secrets.withLock { $0.append(secret) }
                return tunnelled
            })
        var events = await link.events().makeAsyncIterator()
        await link.start()
        var host = FakeHost(tunnelled)
        _ = try await admit(&host)
        _ = try #require(await waitReady(&events))
        #expect(dialed.withLock { $0 } == [Self.node])
        #expect(secrets.withLock { $0 } == [Data(repeating: 9, count: 32)])
        await link.stop()
    }

    @Test func reconnectsAfterTheHostGoesAway() async throws {
        var c = try await connected()
        let second = FakeTransport()
        supply.add(second)
        c.transport.close()
        var host2 = FakeHost(second)
        _ = try await admit(&host2)
        let next = try #require(await waitReady(&c.events))
        #expect(next == c.generation + 1)
        await c.link.stop()
    }

    /// `unknown_device`（电脑上撤销了这台设备）不自动重连：不换下一个地址、不按退避重试，App 回到前台
    /// 再 `start` 也不连；只有用户点重试（`reconnectNow`）才再试一次。电脑把这类失败计入限速。
    @Test func aRevokedDeviceStopsRetrying() async throws {
        let transport = FakeTransport()
        supply.add(transport)
        let link = connection()
        var events = await link.events().makeAsyncIterator()
        await link.start()
        var host = FakeHost(transport)
        host.challenge()
        _ = try await host.readControl()
        host.send(.rejected(.unknownDevice))
        var failure: LinkFailure?
        while let event = await events.next() {
            if case .state(.failed(let reason)) = event {
                failure = reason
                break
            }
        }
        #expect(failure == .rejected(.unknownDevice))
        // 退避只有 10 毫秒，等它十几倍的时间也没有再连。
        try await Task.sleep(for: .milliseconds(150))
        #expect(supply.requestedTargets == ["192.168.1.20"])
        // App 回到前台时会再 `start`：照样不连。
        await link.start()
        try await Task.sleep(for: .milliseconds(150))
        #expect(supply.requestedTargets == ["192.168.1.20"])
        // 用户点了重试才再连。
        let retry = FakeTransport()
        supply.add(retry)
        await link.reconnectNow()
        var retryHost = FakeHost(retry)
        _ = try await admit(&retryHost)
        #expect(await waitReady(&events) != nil)
        #expect(supply.requestedTargets == ["192.168.1.20", "192.168.1.20"])
        await link.stop()
    }

    /// 握手中途 `stop`（App 退到后台）：卡在门禁上读的那一步也要停下，回到 `idle`，不一直停在「连接中」。
    @Test func stoppingDuringTheHandshakeGivesUp() async throws {
        let transport = FakeTransport()
        supply.add(transport)
        let link = connection()
        let events = await link.events()
        let states = Mutex<[LinkState]>([])
        let watcher = Task {
            for await event in events {
                if case .state(let state) = event { states.withLock { $0.append(state) } }
            }
        }
        defer { watcher.cancel() }
        await link.start()
        // 宿主一直不发 challenge：连接开好以后停。
        while supply.requestedTargets.isEmpty {
            try await Task.sleep(for: .milliseconds(5))
        }
        await link.stop()
        // 门禁的超时是 10 秒，两秒内回到 `idle` 说明是取消让它停下的。
        func stopped() -> Bool { states.withLock { $0.drop { $0 != .connecting }.contains(.idle) } }
        for _ in 0..<200 where !stopped() {
            try await Task.sleep(for: .milliseconds(10))
        }
        #expect(stopped())
    }

    @Test func onlyRateLimitsAreRetried() {
        for reason in [GateRejection.unknownDevice, .badSignature, .pairingInvalid] {
            #expect(LinkFailure.rejected(reason).isFatal, "\(reason)")
        }
        #expect(!LinkFailure.rejected(.rateLimited).isFatal)
        #expect(!LinkFailure.rejected(.disabled).isFatal)
        #expect(!LinkFailure.rejected(.unknown("future")).isFatal)
        #expect(!LinkFailure.timeout.isFatal)
        // 连不上和远程访问没开算电脑离线：等它上线，不按退避一遍遍试。
        for failure in [LinkFailure.timeout, .noAddress, .connectionFailed("refused"), .rejected(.disabled)] {
            #expect(failure.isOffline, "\(failure)")
        }
        #expect(!LinkFailure.rejected(.rateLimited).isOffline)
        #expect(!LinkFailure.closed("bye").isOffline)
    }

    /// 电脑离线（连不上）时不按退避一遍遍试：等它在局域网里重新公布服务，公布了马上连。
    @Test func anOfflineHostIsNotPolledUntilItReappears() async throws {
        let discovery = SignalDiscovery()
        let link = connection(
            discovery: discovery,
            policy: ReconnectPolicy(base: .milliseconds(10), maximum: .milliseconds(20), offlineRetry: .seconds(30)))
        var events = await link.events().makeAsyncIterator()
        await link.start()
        // 没有准备连接，连不上：进入等待，下次兜底的重试在很久以后。
        while let event = await events.next() {
            if case .state(.waiting(_, let retryAt, let offline)) = event, retryAt.timeIntervalSinceNow > 10 {
                #expect(offline)
                break
            }
        }
        let attempts = supply.requestedTargets.count
        try await Task.sleep(for: .milliseconds(200))
        #expect(supply.requestedTargets.count == attempts)
        // 电脑回来了：公布服务，连接马上再试。
        let transport = FakeTransport()
        supply.add(transport)
        let started = ContinuousClock.now
        await discovery.appear()
        var host = FakeHost(transport)
        _ = try await admit(&host)
        #expect(await waitReady(&events) != nil)
        // 兜底的重试在 30 秒以后，早于它连上就是公布叫醒的。
        #expect(ContinuousClock.now - started < .seconds(20))
        await link.stop()
    }

    /// 连不上、服务却还公布着（Mac 睡着、睡眠代理替它公布）：不按退避一遍遍连，也不干等兜底的重试，
    /// 按 `idleMaximum` 隔一会儿试一次。
    @Test func aPublishedButUnreachableHostIsRetriedAtTheIdlePace() async throws {
        struct Published: HostDiscovery {
            func locate(_ fingerprint: CertificateFingerprint, timeout: Duration) async -> TransportTarget? {
                .address("192.168.1.30", port: 7290)
            }
        }
        let link = connection(
            discovery: Published(),
            policy: ReconnectPolicy(
                base: .milliseconds(10), maximum: .milliseconds(20), idleMaximum: .milliseconds(800),
                offlineRetry: .seconds(30)))
        var events = await link.events().makeAsyncIterator()
        let started = ContinuousClock.now
        await link.start()
        while let event = await events.next() {
            if case .state(.waiting(_, _, let offline)) = event {
                #expect(offline)
                break
            }
        }
        let transport = FakeTransport()
        supply.add(transport)
        var host = FakeHost(transport)
        _ = try await admit(&host)
        #expect(await waitReady(&events) != nil)
        // 从第一次连之前起算，不短于离上次失败的时间，机器再慢也不误报；兜底的重试在 30 秒以后。
        let elapsed = ContinuousClock.now - started
        #expect(elapsed >= .milliseconds(800) && elapsed < .seconds(20))
        await link.stop()
    }

    /// 经记着的地址连的电脑离线（没有 Bonjour 可等）：本机网络恢复或变化时马上再试，不等兜底的重试。
    @Test func anOfflineHostIsRetriedWhenTheNetworkChanges() async throws {
        let network = NetworkSignal()
        let link = connection(
            policy: ReconnectPolicy(base: .milliseconds(10), maximum: .milliseconds(20), offlineRetry: .seconds(30)),
            networkChange: { await network.wait() })
        var events = await link.events().makeAsyncIterator()
        await link.start()
        while let event = await events.next() {
            if case .state(.waiting(_, let retryAt, let offline)) = event, retryAt.timeIntervalSinceNow > 10 {
                #expect(offline)
                break
            }
        }
        let attempts = supply.requestedTargets.count
        try await Task.sleep(for: .milliseconds(200))
        #expect(supply.requestedTargets.count == attempts)
        let transport = FakeTransport()
        supply.add(transport)
        let started = ContinuousClock.now
        await network.waitForWaiter()
        await network.change()
        var host = FakeHost(transport)
        _ = try await admit(&host)
        #expect(await waitReady(&events) != nil)
        // 兜底的重试在 30 秒以后，早于它连上就是网络变化叫醒的。
        #expect(ContinuousClock.now - started < .seconds(20))
        await link.stop()
    }

    /// 网络接连变化（换接口、连 VPN）时也守着退避：离上次失败不到退避的时长不再试，到了才试。
    @Test func networkChangesDoNotBypassTheBackoff() async throws {
        let network = NetworkSignal()
        let link = connection(
            policy: ReconnectPolicy(base: .milliseconds(600), maximum: .milliseconds(600), offlineRetry: .seconds(30)),
            networkChange: { await network.wait() })
        var events = await link.events().makeAsyncIterator()
        let started = ContinuousClock.now
        await link.start()
        while let event = await events.next() {
            if case .state(.waiting(_, _, let offline)) = event {
                #expect(offline)
                break
            }
        }
        let transport = FakeTransport()
        supply.add(transport)
        await network.waitForWaiter()
        await network.change()
        var host = FakeHost(transport)
        _ = try await admit(&host)
        #expect(await waitReady(&events) != nil)
        // 从第一次连之前起算，不短于离上次失败的时间，机器再慢也不误报；兜底的重试在 30 秒以后，早于它连上就是网络变化叫醒的。
        let elapsed = ContinuousClock.now - started
        #expect(elapsed >= .milliseconds(600) && elapsed < .seconds(20))
        await link.stop()
    }

    @Test func triesTheNextAddressWhenOneFails() async throws {
        let transport = FakeTransport()
        // 第一个地址打不开（没有准备连接），第二个连上。
        let opener = supply.opener
        let flaky = connection(open: { target, fingerprint in
            if target.label == "192.168.1.20" { throw LinkFailure.connectionFailed("refused") }
            return try await opener(target, fingerprint)
        })
        supply.add(transport)
        var events = await flaky.events().makeAsyncIterator()
        await flaky.start()
        var host = FakeHost(transport)
        _ = try await admit(&host)
        #expect(await waitReady(&events) != nil)
        #expect(supply.requestedTargets == ["fd7a::1"])
        await flaky.stop()
    }

    /// 组播不通、Bonjour 一直找不到时，记着的地址照常马上连，不等 Bonjour 的超时。
    @Test func storedAddressesDoNotWaitForBonjour() async throws {
        struct SlowDiscovery: HostDiscovery {
            func locate(_ fingerprint: CertificateFingerprint, timeout: Duration) async -> TransportTarget? {
                try? await Task.sleep(for: .seconds(30))
                return nil
            }
        }
        let link = connection(discovery: SlowDiscovery())
        let transport = FakeTransport()
        supply.add(transport)
        var events = await link.events().makeAsyncIterator()
        let started = ContinuousClock.now
        await link.start()
        var host = FakeHost(transport)
        _ = try await admit(&host)
        #expect(await waitReady(&events) != nil)
        #expect(ContinuousClock.now - started < .seconds(5))
        await link.stop()
    }

    /// 一次读到的帧里，同一通道上连着的输出拼成一帧交出去；控制消息和别的通道把它隔开，先后不变。
    @Test func mergesConsecutiveOutputFrames() async throws {
        var c = try await connected()
        func output(_ channel: UInt32, _ text: String) throws -> Data {
            try Frame(kind: .output, channel: channel, payload: Data(text.utf8)).encoded()
        }
        let bell = try Frame(
            kind: .control, channel: 0, payload: Data(#"{"type":"bell","id":"0123456789abcdef0011223344556677"}"#.utf8)
        ).encoded()
        c.transport.inbound.push(try output(1, "ab") + output(1, "cd") + bell + output(1, "ef") + output(2, "gh"))
        var seen: [String] = []
        while seen.count < 4, let event = await c.events.next() {
            switch event {
            case .frame(let frame, _): seen.append("\(frame.channel):\(String(decoding: frame.payload, as: UTF8.self))")
            case .message(.bell): seen.append("bell")
            default: break
            }
        }
        #expect(seen == ["1:abcd", "bell", "1:ef", "2:gh"])
        await c.link.stop()
    }

    /// 订阅者不取输出、积压过了上限时不再往下读，积压留在网络和宿主那边；取走以后接着读，一帧不丢。
    @Test func stopsReadingWhileASubscriberFallsBehind() async throws {
        var c = try await connected()
        let chunk = try Frame(kind: .output, channel: 1, payload: Data(count: 64 << 10)).encoded()
        for _ in 0..<16 { c.transport.inbound.push(chunk) }
        try await Task.sleep(for: .milliseconds(200))
        #expect(c.transport.inbound.pending > 8)
        var frames = 0
        while frames < 16, let event = await c.events.next() {
            if case .frame = event { frames += 1 }
        }
        #expect(frames == 16)
        #expect(c.transport.inbound.pending == 0)
        await c.link.stop()
    }

    @Test func missingKeyIsFatal() async throws {
        try keys.deleteKey(for: machine.id)
        let link = connection()
        var events = await link.events().makeAsyncIterator()
        await link.start()
        while let event = await events.next() {
            if case .state(.failed(let reason)) = event {
                #expect(reason == .missingKey)
                break
            }
        }
    }

    @Test func backoffGrowsAndCaps() {
        let policy = ReconnectPolicy(base: .seconds(1), maximum: .seconds(15))
        #expect(policy.delay(afterFailures: 0) == .zero)
        #expect(policy.delay(afterFailures: 1) == .seconds(1))
        #expect(policy.delay(afterFailures: 3) == .seconds(4))
        #expect(policy.delay(afterFailures: 10) == .seconds(15))
        #expect(policy.delay(afterFailures: 3, focused: false) == .seconds(4))
        #expect(policy.delay(afterFailures: 6, focused: false) == .seconds(32))
        #expect(policy.delay(afterFailures: 10, focused: false) == .seconds(60))
    }

    /// 不在看的电脑连不上时退避到 `idleMaximum`；变回在看时不等这么久，马上重试。
    @Test func focusingAnIdleMachineRetriesAtOnce() async throws {
        let link = connection(
            // 第一次失败就等 5 秒，比 `maximum` 长得多，测试不用等它一档档涨上去。
            policy: ReconnectPolicy(base: .seconds(5), maximum: .milliseconds(20), idleMaximum: .seconds(30)))
        link.setFocused(false)
        var events = await link.events().makeAsyncIterator()
        await link.start()
        // 没有准备连接，连不上。
        while let event = await events.next() {
            if case .state(.waiting(_, let retryAt, _)) = event, retryAt.timeIntervalSinceNow > 2 { break }
        }
        let transport = FakeTransport()
        supply.add(transport)
        let started = ContinuousClock.now
        link.setFocused(true)
        var host = FakeHost(transport)
        _ = try await admit(&host)
        #expect(await waitReady(&events) != nil)
        #expect(ContinuousClock.now - started < .seconds(2))
        await link.stop()
    }
}

@Suite struct MachineTests {
    @Test func fallbackTargetsPutTheLastAddressFirst() {
        var machine = MachineRecord.sample()
        machine.lastAddress = "fd7a::1"
        #expect(machine.fallbackTargets.map(\.label) == ["fd7a::1", "192.168.1.20"])
    }

    @Test func fileStoreRoundTrips() async throws {
        let url = FileManager.default.temporaryDirectory.appending(path: "runode-test-\(UUID().uuidString)/machines.json")
        let store = FileMachineStore(url: url)
        var machine = MachineRecord.sample()
        try await store.upsert(machine)
        machine.name = "改过名"
        try await store.upsert(machine)
        let reloaded = await FileMachineStore(url: url).all()
        #expect(reloaded == [machine])
        try await store.remove(id: machine.id)
        #expect(await FileMachineStore(url: url).all().isEmpty)
        try? FileManager.default.removeItem(at: url.deletingLastPathComponent())
    }

    @Test func updatingTheAddressKeepsTheNewName() async throws {
        let url = FileManager.default.temporaryDirectory.appending(path: "runode-test-\(UUID().uuidString)/machines.json")
        defer { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }
        let store = FileMachineStore(url: url)
        var machine = MachineRecord.sample()
        try await store.upsert(machine)
        machine.name = "改过名"
        try await store.upsert(machine)
        try await store.updateLastAddress(id: machine.id, "fd7a::1")
        machine.lastAddress = "fd7a::1"
        #expect(await FileMachineStore(url: url).all() == [machine])
    }

    @Test func updatingTheAddressOfADeletedMachineWritesNothing() async throws {
        let url = FileManager.default.temporaryDirectory.appending(path: "runode-test-\(UUID().uuidString)/machines.json")
        defer { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }
        let store = FileMachineStore(url: url)
        let machine = MachineRecord.sample()
        try await store.upsert(machine)
        try await store.remove(id: machine.id)
        try await store.updateLastAddress(id: machine.id, "fd7a::1")
        #expect(await FileMachineStore(url: url).all().isEmpty)

        let memory = MemoryMachineStore()
        await memory.updateLastAddress(id: machine.id, "fd7a::1")
        #expect(await memory.all().isEmpty)
    }

    @Test func anUnreadableStoreIsNotOverwritten() async throws {
        let url = FileManager.default.temporaryDirectory.appending(path: "runode-test-\(UUID().uuidString)/machines.json")
        defer { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }
        let first = MachineRecord.sample()
        try await FileMachineStore(url: url).upsert(first)
        // 读不出来（比如数据保护还没放行）时，加一台不能把文件换成只剩新的那台。
        try FileManager.default.setAttributes([.posixPermissions: 0], ofItemAtPath: url.path)
        let store = FileMachineStore(url: url)
        #expect(await store.all().isEmpty)
        await #expect(throws: (any Error).self) { try await store.upsert(MachineRecord.sample()) }
        await #expect(throws: (any Error).self) { try await store.remove(id: first.id) }
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
        #expect(await FileMachineStore(url: url).all() == [first])
    }
}

/// 测试代替本机网络监听：`change` 叫醒正在等的。
actor NetworkSignal {
    private var waiters: [CheckedContinuation<Void, Never>] = []
    private var watchers: [CheckedContinuation<Void, Never>] = []

    func wait() async {
        await withCheckedContinuation {
            waiters.append($0)
            for watcher in watchers { watcher.resume() }
            watchers.removeAll()
        }
    }

    /// 等到有人在等网络变化：早于它的 `change` 谁也叫不醒。
    func waitForWaiter() async {
        if waiters.isEmpty { await withCheckedContinuation { watchers.append($0) } }
    }

    func change() {
        for waiter in waiters {
            waiter.resume()
        }
        waiters.removeAll()
    }
}

/// 找不到电脑，直到测试调 `appear`：那之后 `awaitPresence` 立刻返回。
actor SignalDiscovery: HostDiscovery {
    private var present = false
    private var waiters: [CheckedContinuation<Void, Never>] = []

    nonisolated func locate(_ fingerprint: CertificateFingerprint, timeout: Duration) async -> TransportTarget? {
        nil
    }

    func awaitPresence(_ fingerprint: CertificateFingerprint) async {
        if present { return }
        await withCheckedContinuation { waiters.append($0) }
    }

    func appear() {
        present = true
        for waiter in waiters {
            waiter.resume()
        }
        waiters.removeAll()
    }
}
