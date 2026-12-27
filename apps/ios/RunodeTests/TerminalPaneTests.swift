import RunodeProtocol
import RunodeTerminal
import SwiftUI
import Testing
import UIKit

@testable import Runode
@testable import RunodeFeatures

/// 终端页显示的会话结束时的输入焦点。焦点要在真的窗口里才有，所以在 App 里测。
@MainActor
@Suite struct TerminalPaneTests {
    private let machine = DemoComposition.machine.id

    /// 键盘开着时显示的分屏结束了：换成旁边的分屏，终端视图一直有输入焦点，键盘不收起来。
    @Test func theKeyboardStaysWhenThePaneEnds() async throws {
        let (app, list) = try await demoApp()
        let split = try #require(list.sessions.map { list.panes(sharingTabWith: $0.id) }.first { $0.count == 2 })
        let (ended, neighbour) = (split[0].id, split[1].id)
        let (window, view) = try await openTerminal(ended, in: app)
        defer { window.isHidden = true }

        var resigned = false
        app.terminal(machine: machine, session: ended)?.handle(.message(.exited(id: ended, status: 0)))
        #expect(
            await eventually {
                resigned = resigned || !view.isFirstResponder
                return app.shownSession(machine: machine, session: ended) == neighbour
                    && app.terminal(machine: machine, session: neighbour)?.phase == .live
            })
        #expect(!resigned)
        #expect(terminalView(in: window) === view)
        #expect(view.isFirstResponder)
    }

    /// 旁边的分屏也都结束了：留在这页，键盘收起来。
    @Test func theKeyboardClosesWhenTheLastPaneEnds() async throws {
        let (app, list) = try await demoApp()
        let split = try #require(list.sessions.map { list.panes(sharingTabWith: $0.id) }.first { $0.count == 2 })
        let (ended, neighbour) = (split[0].id, split[1].id)
        let (window, view) = try await openTerminal(ended, in: app)
        defer { window.isHidden = true }
        list.handle(.message(.exited(id: neighbour, status: 0)))

        app.terminal(machine: machine, session: ended)?.handle(.message(.exited(id: ended, status: 0)))
        #expect(await eventually { !view.isFirstResponder })
        #expect(!view.canBecomeFirstResponder)
        #expect(app.shownSession(machine: machine, session: ended) == ended)
    }

    /// 演示用的 app，会话列表和分屏布局都读回来了。
    private func demoApp() async throws -> (AppModel, SessionListModel) {
        let app = AppModel(dependencies: DemoComposition.dependencies())
        await app.machineList.load()
        let list = try #require(app.sessionList(for: machine))
        #expect(await eventually { !list.sessions.isEmpty })
        list.refreshLayout()
        #expect(await eventually { list.sessions.contains { list.panes(sharingTabWith: $0.id).count == 2 } })
        return (app, list)
    }

    /// 在新的窗口里打开终端页，等会话连上、终端视图拿到输入焦点。
    private func openTerminal(_ session: SessionId, in app: AppModel) async throws -> (UIWindow, TerminalView) {
        app.path = [.machine(machine), .terminal(machine: machine, session: session)]
        let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: RootView(app: app))
        window.makeKeyAndVisible()
        #expect(await eventually { terminalView(in: window) != nil })
        let view = try #require(terminalView(in: window))
        #expect(view.becomeFirstResponder())
        let model = try #require(app.terminal(machine: machine, session: session))
        #expect(await eventually { model.phase == .live && model.keyboardVisible })
        return (window, view)
    }

    private func terminalView(in view: UIView) -> TerminalView? {
        if let view = view as? TerminalView { return view }
        for child in view.subviews {
            if let found = terminalView(in: child) { return found }
        }
        return nil
    }

    private func eventually(_ condition: () -> Bool) async -> Bool {
        for _ in 0..<1000 {
            if condition() { return true }
            try? await Task.sleep(for: .milliseconds(5))
        }
        return condition()
    }
}
