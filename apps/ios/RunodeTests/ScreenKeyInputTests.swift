import Testing
import UIKit

@testable import Runode
@testable import RunodeFeatures

/// 远程桌面接软键盘的输入框。控件的事件要经 `UIApplication` 发出去，所以在 App 里测。
@MainActor
@Suite struct ScreenKeyInputTests {
    /// 按住 ⌘ 时在拼音键盘上打字母，输入法先拿去组字：照样当快捷键发，不留在组字里；组到一半才按住的不算。
    @Test func aHeldModifierTakesTheLetterThatStartsAComposition() async throws {
        let model = ScreenModel(machine: DemoComposition.machine, open: { _ in throw CancellationError() })
        let input = ScreenKeyInput(model: model)
        let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.addSubview(input)
        window.makeKeyAndVisible()
        defer { window.isHidden = true }
        // 有焦点的输入框才组字。
        #expect(input.becomeFirstResponder())

        model.stickyMods.cmd = true
        input.setMarkedText("c", selectedRange: NSRange(location: 1, length: 0))
        #expect(model.stickyMods.isEmpty)
        for _ in 0..<10_000 where input.markedTextRange != nil { await Task.yield() }
        #expect(input.text == "")

        input.setMarkedText("ni", selectedRange: NSRange(location: 2, length: 0))
        model.stickyMods.cmd = true
        input.setMarkedText("n", selectedRange: NSRange(location: 1, length: 0))
        #expect(model.stickyMods.cmd)
        #expect(input.text == "n")
    }
}
