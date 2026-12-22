import Foundation
import RunodeProtocol

/// 远程桌面的连接上收到的东西。
public enum ScreenEvent: Sendable {
    case message(ScreenHostMsg)
    case video(VideoFrame)
}

/// 一台电脑的远程桌面：找地址、TLS、门禁、`ScreenHello`，等到电脑的 `Ready`。断了不自动重连，由页面
/// 重新打开。
public final class ScreenConnection: Sendable {
    /// 电脑握手后报的各块屏幕，主屏排第一，至少一块。
    public let displays: [ScreenDisplay]
    /// 电脑有没有屏幕录制的授权；没有时 `Start` 只换来 `Stopped`。
    public let screenCapture: Bool
    /// 电脑有没有注入键鼠的授权；没有时输入被系统悄悄丢掉。
    public let postEvent: Bool
    private let transport: any FrameTransport
    /// `Ready` 之后已经收到、还没切成帧的字节。
    private let decoder: FrameDecoder

    private init(
        transport: any FrameTransport, decoder: FrameDecoder, displays: [ScreenDisplay], screenCapture: Bool,
        postEvent: Bool
    ) {
        self.transport = transport
        self.decoder = decoder
        self.displays = displays
        self.screenCapture = screenCapture
        self.postEvent = postEvent
    }

    /// 连上 `machine` 的远程桌面。
    public static func open(
        machine: MachineRecord, keyStore: any DeviceKeyStore, discovery: any HostDiscovery,
        open: @escaping TransportOpener = TLSChannel.opener,
        tunnel: @escaping TunnelOpener = IrohDialer.open(node:fingerprint:secret:)
    ) async throws -> ScreenConnection {
        try await dialService(
            machine, keyStore: keyStore, discovery: discovery, open: open, tunnel: tunnel,
            hello: ScreenClientMsg.screenHello(version: screenVersion),
            accept: { (transport, decoder, reply: ScreenHostMsg) in
                switch reply {
                case let .ready(displays, screenCapture, postEvent) where !displays.isEmpty:
                    return ScreenConnection(
                        transport: transport, decoder: decoder, displays: displays, screenCapture: screenCapture,
                        postEvent: postEvent)
                case .incompatible(let version):
                    throw LinkFailure.incompatible(String(localized: "电脑的远程桌面是第 \(version) 版，和这个 app 不一样"))
                default:
                    throw LinkFailure.protocolViolation(String(localized: "电脑没有先报屏幕的情况"))
                }
            },
            close: { $0.close() })
    }

    /// 电脑发来的消息和画面，到连接断开为止；只能取一次。流结束时连接已经关了。取一个才读一个：
    /// 页面处理不过来时不再往下读，由 TCP 压住电脑，不在手机上越积越多。
    public func events() -> ScreenEvents {
        ScreenEvents(transport: transport, decoder: decoder)
    }

    fileprivate static func event(from frame: Frame) throws -> ScreenEvent {
        switch frame.kind {
        case .control:
            return .message((try? frame.message(ScreenHostMsg.self)) ?? .unknown)
        case .video:
            guard let video = VideoFrame(payload: frame.payload) else {
                throw LinkFailure.protocolViolation(String(localized: "画面的格式不对"))
            }
            return .video(video)
        case .output, .input, .snapshot, .audio, .media:
            throw LinkFailure.protocolViolation(String(localized: "远程桌面上收到了类型 \(frame.kind.rawValue) 的帧"))
        }
    }

    public func send(_ message: ScreenClientMsg) {
        guard let frame = try? Frame.control(message).encoded() else { return }
        transport.send(frame)
    }

    public func close() {
        transport.close()
    }
}

public struct ScreenEvents: AsyncSequence, Sendable {
    fileprivate let transport: any FrameTransport
    fileprivate let decoder: FrameDecoder

    public func makeAsyncIterator() -> Iterator {
        Iterator(reader: FrameReader(
            transport: transport, decoder: decoder, closed: String(localized: "电脑关闭了远程桌面")))
    }

    public struct Iterator: AsyncIteratorProtocol, Sendable {
        fileprivate var reader: FrameReader
        fileprivate var finished = false

        public mutating func next() async throws -> ScreenEvent? {
            guard !finished else { return nil }
            do {
                return try ScreenConnection.event(from: try await reader.next())
            } catch {
                finished = true
                reader.transport.close()
                throw error
            }
        }
    }
}
