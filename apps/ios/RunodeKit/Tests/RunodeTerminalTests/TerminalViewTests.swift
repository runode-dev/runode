#if os(iOS)
    import RunodeProtocol
    import Testing
    import UIKit
    import UniformTypeIdentifiers

    @testable import RunodeTerminal

    /// 软键盘弹出、收起时终端视图向上层报「适配手机」尺寸的次数。
    @MainActor @Suite struct TerminalViewTests {
        @MainActor final class Recorder: TerminalViewDelegate {
            var fitSizes: [GridSize] = []
            var inputs: [TerminalInput] = []
            var images: [Data] = []

            func terminalView(_ view: TerminalView, didInput input: TerminalInput) { inputs.append(input) }
            func terminalView(_ view: TerminalView, fitSizeDidChange size: GridSize) { fitSizes.append(size) }
            func terminalView(_ view: TerminalView, didScrollBack scrolledBack: Bool) {}
            func terminalView(_ view: TerminalView, keyboardVisible visible: Bool) {}
            func terminalView(_ view: TerminalView, dictation press: DictationPress) {}
            func terminalViewRequestsMedia(_ view: TerminalView) {}
            func terminalView(_ view: TerminalView, didPasteImage data: Data) { images.append(data) }
        }

        /// 键盘动的时候视图的高度一下变好几次，只在停稳以后按最后的大小报一次。
        @Test func keyboardMotionReportsTheFitSizeOnceItSettles() {
            let view = TerminalView(frame: CGRect(x: 0, y: 0, width: 402, height: 680))
            let recorder = Recorder()
            view.delegate = recorder
            view.layoutIfNeeded()
            #expect(recorder.fitSizes.count == 1)

            let center = NotificationCenter.default
            center.post(name: UIResponder.keyboardWillShowNotification, object: nil)
            for height: CGFloat in [724, 457, 413] {
                view.frame.size.height = height
                view.layoutIfNeeded()
            }
            #expect(recorder.fitSizes.count == 1)
            center.post(name: UIResponder.keyboardDidShowNotification, object: nil)
            view.layoutIfNeeded()
            #expect(recorder.fitSizes.count == 2)
            #expect(recorder.fitSizes.last == view.fitSize)
        }

        /// 输入法设的选区是照更长的组字文字算的：按现在的长度夹住，退格只删得到还在的字，不越界。
        @Test func aStaleSelectionIsClampedToTheMarkedText() {
            let view = TerminalView(frame: CGRect(x: 0, y: 0, width: 402, height: 680))
            view.setMarkedText("ab", selectedRange: NSRange(location: 2, length: 0))
            view.selectedTextRange = TerminalTextRange(1, 5)
            #expect(view.markedSelection == NSRange(location: 1, length: 1))
            view.deleteBackward()
            #expect(view.markedText == "a")
            #expect(view.markedSelection == NSRange(location: 1, length: 0))
        }

        /// 组字到一半换了会话：组字中的文字丢掉，之后输入法再交出来也不发给新的会话。
        @Test func switchingSessionsDiscardsTheComposition() {
            let view = TerminalView(frame: CGRect(x: 0, y: 0, width: 402, height: 680))
            let recorder = Recorder()
            view.delegate = recorder
            view.setMarkedText("ni", selectedRange: NSRange(location: 2, length: 0))
            view.terminalDidReset(nil, settings: .default)
            #expect(view.markedText.isEmpty)
            #expect(view.markedTextRange == nil)
            view.unmarkText()
            #expect(recorder.inputs.isEmpty)
        }

        /// 数系统键盘收到了几次文字变了的通知。
        final class KeyboardDelegate: NSObject, UITextInputDelegate {
            var textChanges = 0

            func selectionWillChange(_ textInput: (any UITextInput)?) {}
            func selectionDidChange(_ textInput: (any UITextInput)?) {}
            func textWillChange(_ textInput: (any UITextInput)?) {}
            func textDidChange(_ textInput: (any UITextInput)?) { textChanges += 1 }
            @available(iOS 18.4, *)
            func conversationContext(_ context: UIConversationContext?, didChange textInput: (any UITextInput)?) {}
        }

        /// 粘着 Ctrl 时在拼音键盘上打字母，输入法开始组字：这个字母按 Ctrl 组合键发出去，不留在组字里，之后照常组字。
        /// 系统在 `setMarkedText` 里不理会通知，要等它返回再告诉键盘组字没了。
        @Test func latchedControlTakesTheLetterThatStartsAComposition() async throws {
            let view = TerminalView(frame: CGRect(x: 0, y: 0, width: 402, height: 680))
            let recorder = Recorder()
            let keyboard = KeyboardDelegate()
            view.delegate = recorder
            view.inputDelegate = keyboard
            view.controlLatched = true
            view.setMarkedText("c", selectedRange: NSRange(location: 1, length: 0))
            #expect(recorder.inputs == [.key(try #require(KeyInput.typing("c", modifiers: .control)))])
            #expect(!view.controlLatched)
            #expect(keyboard.textChanges == 0)
            for _ in 0..<10_000 where view.markedTextRange != nil { await Task.yield() }
            #expect(view.markedText.isEmpty)
            #expect(keyboard.textChanges == 1)
            view.setMarkedText("n", selectedRange: NSRange(location: 1, length: 0))
            view.setMarkedText("ni", selectedRange: NSRange(location: 2, length: 0))
            #expect(view.markedText == "ni")
            #expect(recorder.inputs.count == 1)
        }

        /// 组到一半才粘住 Ctrl、滑行输入一次交来一整串、打的字没有 Ctrl 组合键：组字接着组。
        @Test func latchedControlLeavesOtherCompositionsAlone() {
            let view = TerminalView(frame: CGRect(x: 0, y: 0, width: 402, height: 680))
            let recorder = Recorder()
            view.delegate = recorder
            view.setMarkedText("ni", selectedRange: NSRange(location: 2, length: 0))
            view.controlLatched = true
            view.setMarkedText("n", selectedRange: NSRange(location: 1, length: 0))
            #expect(view.markedText == "n")
            for text in ["nihao", "ㅎ"] {
                view.setMarkedText(nil, selectedRange: NSRange(location: 0, length: 0))
                view.setMarkedText(text, selectedRange: NSRange(location: (text as NSString).length, length: 0))
                #expect(view.markedText == text)
            }
            #expect(recorder.inputs.isEmpty)
        }

        // MARK: 选区

        /// 字号定死的视图挂着一份写了 `text` 的真 VT。
        func selectionView(_ text: String) throws -> (TerminalView, VTerminal, Recorder) {
            let view = TerminalView(frame: CGRect(x: 0, y: 0, width: 402, height: 680))
            view.fontSizeOverride = 13
            let recorder = Recorder()
            view.delegate = recorder
            let terminal = try VTerminal(
                size: GridSize(cols: 30, rows: 8, cellWidthPx: 16, cellHeightPx: 32), settings: .default)
            terminal.feed(Array(text.utf8))
            view.terminalDidReset(terminal, settings: .default)
            view.layoutIfNeeded()
            return (view, terminal, recorder)
        }

        /// 第 `row` 行第 `column` 列格子里 x 方向 `fraction` 处的点（网格坐标）。
        func point(_ column: Int, _ row: Int, fraction: CGFloat = 0.5) -> CGPoint {
            let font = TerminalFont(size: 13)
            return CGPoint(x: (CGFloat(column) + fraction) * font.cellWidth, y: (CGFloat(row) + 0.5) * font.cellHeight)
        }

        /// 长按选中一个词，打一个字就退出选中、清掉 VT 里的选区。
        @Test func typingEndsTheSelection() throws {
            let (view, terminal, recorder) = try selectionView("hello world")
            #expect(view.beginSelection(at: point(7, 0)))
            #expect(view.selecting)
            #expect(terminal.selectionText() == "world")
            view.emit(.text("x"))
            #expect(!view.selecting)
            #expect(!terminal.hasSelection)
            #expect(recorder.inputs.count == 1)
        }

        /// 长按在空白上不进入选中。
        @Test func pressingOnBlanksSelectsNothing() throws {
            let (view, terminal, _) = try selectionView("hello     world")
            #expect(!view.beginSelection(at: point(7, 0)))
            #expect(!view.beginSelection(at: point(3, 5)))
            #expect(!view.selecting)
            #expect(!terminal.hasSelection)
        }

        /// 选中时再长按空白格或网格外：退出选中、清掉原来的选区，不在旧选区上接着选。
        @Test func pressingOnBlanksWhileSelectingEndsTheSelection() throws {
            let (view, terminal, _) = try selectionView("hello world")
            #expect(view.beginSelection(at: point(1, 0)))
            #expect(!view.beginSelection(at: point(20, 5)))
            #expect(!view.selecting)
            #expect(!terminal.hasSelection)
            #expect(view.beginSelection(at: point(1, 0)))
            #expect(!view.beginSelection(at: CGPoint(x: -5, y: -5)))
            #expect(!view.selecting)
            #expect(!terminal.hasSelection)
        }

        /// 拖终点柄把选区拉长，拷贝写进剪贴板后退出选中。
        @Test func copyWritesTheDraggedSelectionAndEnds() throws {
            let (view, terminal, _) = try selectionView("hello world")
            let pasteboard = try #require(UIPasteboard(name: UIPasteboard.Name("runode-test-\(UUID())"), create: true))
            defer { UIPasteboard.remove(withName: pasteboard.name) }
            view.pasteboard = pasteboard
            #expect(view.beginSelection(at: point(1, 0)))
            #expect(terminal.selectionText() == "hello")
            view.dragSelection(to: point(10, 0, fraction: 0.9))
            #expect(terminal.selectionText() == "hello world")
            view.copy(nil)
            #expect(pasteboard.string == "hello world")
            #expect(!view.selecting)
            #expect(!terminal.hasSelection)
        }

        /// 剪贴板上只有图片时粘贴交出图片的原始数据，有文字时照旧粘贴文字。
        @Test func pastingAnImageHandsItToTheDelegate() throws {
            let (view, _, recorder) = try selectionView("hello")
            let pasteboard = try #require(UIPasteboard(name: UIPasteboard.Name("runode-test-\(UUID())"), create: true))
            defer { UIPasteboard.remove(withName: pasteboard.name) }
            view.pasteboard = pasteboard
            let png = try #require(
                UIGraphicsImageRenderer(size: CGSize(width: 4, height: 4)).image { context in
                    UIColor.red.setFill()
                    context.fill(CGRect(x: 0, y: 0, width: 4, height: 4))
                }.pngData())
            pasteboard.setData(png, forPasteboardType: UTType.png.identifier)
            #expect(view.canPerformAction(#selector(UIResponderStandardEditActions.paste(_:)), withSender: nil))
            view.paste(nil)
            #expect(recorder.images == [png])
            #expect(recorder.inputs.isEmpty)

            pasteboard.string = "ls"
            view.paste(nil)
            #expect(recorder.images.count == 1)
            #expect(recorder.inputs == [.paste("ls")])
        }

        /// 选中时轻点选区外只退出选中：程序开着鼠标上报也不发点击，不弹键盘；点在选区里还在选中。
        @Test func tappingOutsideTheSelectionOnlyEndsIt() throws {
            let (view, terminal, recorder) = try selectionView("\u{1b}[?1000hhello world")
            #expect(terminal.mouseTracking)
            #expect(view.beginSelection(at: point(1, 0)))
            // 选区落进视图的帧要一次刷新；`scrollToBottom` 当场刷新。
            view.scrollToBottom()
            view.handleTap(at: point(2, 0))
            #expect(view.selecting)
            view.handleTap(at: point(4, 5))
            #expect(!view.selecting)
            #expect(!terminal.hasSelection)
            #expect(recorder.inputs.isEmpty)
            #expect(!view.isFirstResponder)
        }

        /// 双下划线的两条线都在自己那一行里：一行变了只重画这一行，画到下一行里的看不见。颜色跟文字，单设了
        /// 就用单设的。
        @Test(arguments: ["38;2;255;0;0", "38;2;0;255;0;58;2;255;0;0"])
        func bothLinesOfADoubleUnderlineAreDrawnWithTheirRow(colors: String) throws {
            let terminal = try VTerminal(
                size: GridSize(cols: 20, rows: 6, cellWidthPx: 8, cellHeightPx: 16), settings: .default)
            terminal.feed(Array("\u{1b}[\(colors);4:2m  ".utf8))
            let grid = TerminalGridView(frame: CGRect(x: 0, y: 0, width: 200, height: 100))
            _ = terminal.refresh(&grid.screen)
            // 只画第一行，取两格交界处一个像素宽的一列。
            let scale = 3
            let height = Int(grid.font.cellHeight) * scale
            let context = try #require(
                CGContext(
                    data: nil, width: 1, height: height, bitsPerComponent: 8, bytesPerRow: 4,
                    space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
            context.translateBy(x: 0, y: CGFloat(height))
            context.scaleBy(x: CGFloat(scale), y: -CGFloat(scale))
            context.translateBy(x: -grid.font.cellWidth, y: 0)
            UIGraphicsPushContext(context)
            grid.draw(grid.rect(forRow: 0))
            UIGraphicsPopContext()
            let pixels = try #require(context.data).assumingMemoryBound(to: UInt8.self)
            let red = (0..<height).map { pixels[$0 * 4] > 128 && pixels[$0 * 4 + 1] < 64 }
            #expect(zip(red, red.dropFirst()).count { !$0 && $1 } == 2)
        }

        /// 换一份 VT 就退出选中，原来那份的选区也清掉。
        @Test func resettingTheTerminalEndsTheSelection() throws {
            let (view, terminal, _) = try selectionView("hello world")
            #expect(view.beginSelection(at: point(1, 0)))
            view.terminalDidReset(nil, settings: .default)
            #expect(!view.selecting)
            #expect(!terminal.hasSelection)
        }

        /// 程序自己管滚动时，拖动后内容整块挪了一行：刚换屏时还画在原来的位置，滑完才是新的一屏；底下没挪的
        /// 那行一直不动。没拖过时，内容挪了马上就是新的一屏。
        @Test func scrollingTheProgramSlidesFromTheOldPosition() async throws {
            /// 前七行从第 `first` 种颜色起一行一种，最后一行总是同一种。
            func screen(_ first: Int) -> String {
                (0..<8).map { row in
                    "\u{1b}[\(row + 1);1H\u{1b}[48;2;\(row == 7 ? 255 : (first + row) * 20);0;0m    \u{1b}[0m"
                }.joined()
            }
            let (view, terminal, _) = try selectionView("\u{1b}[?1049h\u{1b}[?1000h\u{1b}[?25l" + screen(1))
            func shown() throws -> [Int] {
                let size = view.bounds.size
                let context = try #require(
                    CGContext(
                        data: nil, width: Int(size.width), height: Int(size.height), bitsPerComponent: 8,
                        bytesPerRow: Int(size.width) * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
                context.translateBy(x: 0, y: size.height)
                context.scaleBy(x: 1, y: -1)
                view.layer.render(in: context)
                let pixels = try #require(context.data).assumingMemoryBound(to: UInt8.self)
                return (0..<8).map { row in
                    let point = view.grid.convert(self.point(1, row), to: view)
                    return Int(pixels[Int(point.y) * context.bytesPerRow + Int(point.x) * 4])
                }
            }
            func show(_ first: Int) {
                terminal.feed(Array(screen(first).utf8))
                view.scrollToBottom()
            }
            show(2)
            #expect(try shown() == [40, 60, 80, 100, 120, 140, 160, 255])

            view.scrollContent(by: -TerminalFont(size: 13).cellHeight * 1.5)
            show(3)
            #expect(try shown() == [40, 60, 80, 100, 120, 140, 160, 255])
            // 不再刷新，靠每帧的计时自己滑完停下。
            for _ in 0..<200 where !view.glideClip.isHidden { try await Task.sleep(for: .milliseconds(10)) }
            #expect(view.glideClip.isHidden)
            #expect(try shown() == [60, 80, 100, 120, 140, 160, 180, 255])
        }
    }
#endif
