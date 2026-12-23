import RunodeProtocol
import Testing

@testable import RunodeTerminal

/// 喂字节后读出的屏幕、改尺寸、换主题和输入编码，都经真的 libghostty-vt。
@Suite struct VTerminalTests {
    let size = GridSize(cols: 20, rows: 5, cellWidthPx: 8, cellHeightPx: 16)

    func terminal() throws -> VTerminal {
        try VTerminal(size: size, settings: .default)
    }

    @Test func feedingBytesShowsText() throws {
        let vt = try terminal()
        vt.feed(Array("hello\r\n中文 ok".utf8))
        let lines = vt.screenLines()
        #expect(lines.count == 5)
        #expect(lines[0] == "hello")
        #expect(lines[1] == "中文 ok")
    }

    @Test func wideCharactersTakeTwoCells() throws {
        let vt = try terminal()
        vt.feed(Array("中a".utf8))
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        #expect(frame.cells[0][0].text == "中")
        #expect(frame.cells[0][0].width == .wide)
        #expect(frame.cells[0][1].width == .spacerTail)
        #expect(frame.cells[0][2].text == "a")
    }

    @Test func stylesAndColorsAreRead() throws {
        let vt = try terminal()
        vt.feed(Array("\u{1b}[1;3;4;31;44mX\u{1b}[0m\u{1b}[7mY".utf8))
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        let x = frame.cells[0][0]
        #expect(x.attributes.contains(.bold))
        #expect(x.attributes.contains(.italic))
        #expect(x.underline == .single)
        // 调色板 1 和 4 是默认主题里的红、蓝。
        #expect(x.foreground == Rgb(hex: 0xFF1261))
        #expect(x.background == Rgb(hex: 0x2D9AFF))
        #expect(frame.cells[0][1].attributes.contains(.inverse))
        #expect(frame.background == TermSettings.default.background)
    }

    /// 每个 SGR 属性只读出它自己那一个，下划线的几种样式各是各的。
    @Test(arguments: [
        (1, CellAttributes.bold), (2, .faint), (3, .italic), (5, .blink), (7, .inverse), (8, .invisible),
        (9, .strikethrough),
    ])
    func eachAttributeIsReadAlone(sgr: Int, attribute: CellAttributes) throws {
        let vt = try terminal()
        vt.feed(Array("\u{1b}[\(sgr)mX".utf8))
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        #expect(frame.cells[0][0].attributes == attribute)
        #expect(frame.cells[0][0].underline == .none)
    }

    @Test(arguments: [
        ("4", UnderlineStyle.single), ("4:2", .double), ("4:3", .curly), ("4:4", .dotted), ("4:5", .dashed),
    ])
    func underlineStylesAreRead(sgr: String, underline: UnderlineStyle) throws {
        let vt = try terminal()
        vt.feed(Array("\u{1b}[\(sgr)mX".utf8))
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        #expect(frame.cells[0][0].underline == underline)
        #expect(frame.cells[0][0].underlineColor == nil)
        #expect(frame.cells[0][0].attributes == [])
    }

    /// 下划线单设的颜色按调色板或真彩色解出来，SGR 59 清掉。
    @Test func underlineColorsAreRead() throws {
        let vt = try terminal()
        vt.feed(Array("\u{1b}[4;58:5:1ma\u{1b}[58:2::1:2:3mb\u{1b}[59mc".utf8))
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        #expect(frame.cells[0][..<3].map(\.underlineColor) == [Rgb(hex: 0xFF1261), Rgb(1, 2, 3), nil])
    }

    /// 不带样式的字和空白格不读颜色；只有背景色的格子（带背景色擦掉的）仍读得到背景。
    @Test func plainAndBackgroundOnlyCellsAreRead() throws {
        let vt = try terminal()
        vt.feed(Array("ab\r\n\u{1b}[44m\u{1b}[K\u{1b}[0mc\u{1b}[48;2;1;2;3m\u{1b}[X".utf8))
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        #expect(frame.cells[0][0] == ScreenCell(
            text: "a", foreground: nil, background: nil, attributes: [], underline: .none, width: .narrow))
        #expect(frame.cells[0][2] == .blank)
        #expect(frame.cells[1][0].text == "c")
        #expect(frame.cells[1][0].background == nil)
        #expect(frame.cells[1][1].text == "")
        #expect(frame.cells[1][1].background == Rgb(1, 2, 3))
        #expect(frame.cells[1][5].background == Rgb(hex: 0x2D9AFF))
        #expect(frame.cells[1][5].foreground == nil)
    }

    @Test func onlyChangedRowsAreReported() throws {
        let vt = try terminal()
        var frame = ScreenFrame()
        #expect(vt.refresh(&frame).full)
        vt.feed(Array("\u{1b}[3;1Hthird".utf8))
        let change = vt.refresh(&frame)
        #expect(!change.full)
        #expect(change.rows.contains(2))
        // 光标原来所在的第一行也会标脏，最后一行没动过。
        #expect(!change.rows.contains(4))
        #expect(frame.lines[2] == "third")
    }

    @Test func cursorFollowsOutput() throws {
        let vt = try terminal()
        vt.feed(Array("ab".utf8))
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        #expect(frame.cursor?.column == 2)
        #expect(frame.cursor?.row == 0)
        vt.feed(Array("\u{1b}[?25l".utf8))
        _ = vt.refresh(&frame)
        #expect(frame.cursor == nil)
    }

    @Test func resizeChangesTheGrid() throws {
        let vt = try terminal()
        vt.resize(GridSize(cols: 30, rows: 8, cellWidthPx: 8, cellHeightPx: 16))
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        #expect(frame.columns == 30)
        #expect(frame.rows == 8)
    }

    @Test func resizeHoldsRenderingUntilTheRedrawSettles() async throws {
        let vt = try terminal()
        vt.feed(Array("$ ".utf8))
        #expect(!vt.isRenderHeld)
        vt.resize(GridSize(cols: 30, rows: 8, cellWidthPx: 8, cellHeightPx: 16))
        // 程序的重画还没到。
        #expect(vt.isRenderHeld)
        vt.feed(Array("\r$ ".utf8))
        #expect(vt.isRenderHeld)
        try await Task.sleep(for: .milliseconds(80))
        #expect(!vt.isRenderHeld)
        // 程序不重画时最多等 300 毫秒。
        vt.resize(size)
        try await Task.sleep(for: .milliseconds(350))
        #expect(!vt.isRenderHeld)
    }

    @Test func themeChangesDefaultColors() throws {
        let vt = try terminal()
        var settings = TermSettings.default
        settings.background = Rgb(1, 2, 3)
        settings.palette = [.init(index: 1, color: Rgb(9, 9, 9))]
        vt.applyTheme(settings)
        vt.feed(Array("\u{1b}[31mR\u{1b}[32mG".utf8))
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        #expect(frame.background == Rgb(1, 2, 3))
        #expect(frame.cells[0][0].foreground == Rgb(9, 9, 9))
        // 换主题前先把调色板重置回内置的：没在新主题里的 2 号色不是旧主题的绿。
        #expect(frame.cells[0][1].foreground != Rgb(hex: 0x2AD947))
    }

    @Test func scrollbackKeepsHistory() throws {
        let vt = try terminal()
        for line in 1...20 {
            vt.feed(Array("line \(line)\r\n".utf8))
        }
        #expect(vt.scrollbar.total > 5)
        #expect(vt.scrollbar.atBottom)
        vt.scrollSmoothly(lines: 3)
        #expect(!vt.scrollbar.atBottom)
        // 屏幕最后是 17 到 20 行和光标所在的空行，往上滚三行后顶上是第 14 行。
        #expect(vt.screenLines().first == "line 14")
        vt.scrollToBottom()
        #expect(vt.scrollbar.atBottom)
    }

    /// 回滚的字节上限取宿主给的和 4 MiB 中小的那个，换主题时也一样。
    @Test func scrollbackBytesAreCappedOnThePhone() throws {
        var settings = TermSettings.default
        let vt = try VTerminal(size: size, settings: settings)
        #expect(vt.scrollbackMaxBytes == 4 << 20)
        settings.scrollbackLimit = 1 << 20
        vt.applyTheme(settings)
        #expect(vt.scrollbackMaxBytes == 1 << 20)
        settings.scrollbackLimit = 64 << 20
        vt.applyTheme(settings)
        #expect(vt.scrollbackMaxBytes == 4 << 20)
    }

    @Test func smoothScrollKeepsTheFractionAndTheRowAbove() throws {
        let vt = try terminal()
        for line in 1...20 {
            vt.feed(Array("line \(line)\r\n".utf8))
        }
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        #expect(frame.scrollOffset == 0)
        // 往回看一行半：视口挪一行，再错开半行，露出的是视口上面的第 15 行。
        #expect(vt.scrollSmoothly(lines: 1.5))
        let change = vt.refresh(&frame)
        #expect(change.aboveChanged)
        #expect(frame.lines.first == "line 16")
        #expect(frame.scrollOffset == 0.5)
        #expect(ScreenFrame.text(of: frame.above) == "line 15")
        #expect(!vt.viewportAtBottom)
        // 往下滚过头：回到底部，不会错开成负的；再往下挪不动。
        #expect(vt.scrollSmoothly(lines: -3))
        _ = vt.refresh(&frame)
        #expect(frame.scrollOffset == 0)
        #expect(vt.viewportAtBottom)
        #expect(!vt.scrollSmoothly(lines: -1))
        // 滚到历史最顶上：上面没有行了，也就不错开。
        vt.scrollSmoothly(lines: 100.5)
        _ = vt.refresh(&frame)
        #expect(frame.above.isEmpty)
        #expect(frame.scrollOffset == 0)
        #expect(!vt.scrollSmoothly(lines: 0.5))
    }

    @Test func wheelGoesToProgramsThatTrackTheMouse() throws {
        let vt = try terminal()
        #expect(!vt.programScrolls)
        #expect(vt.encodeWheel(lines: -1, column: 2, row: 3).isEmpty)
        // 开 SGR 格式的鼠标上报：往上滚是 64 号键，往下是 65，坐标从 1 数。
        vt.feed(Array("\u{1b}[?1000h\u{1b}[?1006h".utf8))
        #expect(vt.programScrolls)
        #expect(vt.encodeWheel(lines: -2, column: 2, row: 3) == Array("\u{1b}[<64;3;4M\u{1b}[<64;3;4M".utf8))
        #expect(vt.encodeWheel(lines: 1, column: 99, row: 0) == Array("\u{1b}[<65;20;1M".utf8))
    }

    @Test func clickGoesToProgramsThatTrackTheMouse() throws {
        let vt = try terminal()
        #expect(vt.encodeClick(column: 2, row: 3).isEmpty)
        // SGR 格式：左键按下是 M 结尾，松开是 m 结尾。
        vt.feed(Array("\u{1b}[?1000h\u{1b}[?1006h".utf8))
        #expect(vt.encodeClick(column: 2, row: 3) == Array("\u{1b}[<0;3;4M\u{1b}[<0;3;4m".utf8))
    }

    @Test func wheelOnAlternateScreenSendsArrows() throws {
        let vt = try terminal()
        vt.feed(Array("\u{1b}[?1049h".utf8))
        #expect(vt.programScrolls)
        #expect(vt.encodeWheel(lines: 2, column: 0, row: 0) == Array("\u{1b}[B\u{1b}[B".utf8))
        // 程序关了备用滚动：滚的是 VT 自己的视口，不发东西。
        vt.feed(Array("\u{1b}[?1007l".utf8))
        #expect(!vt.programScrolls)
        #expect(vt.encodeWheel(lines: -1, column: 0, row: 0).isEmpty)
    }

    @Test func keysFollowTerminalModes() throws {
        let vt = try terminal()
        #expect(vt.encode(KeyInput(key: .up)) == Array("\u{1b}[A".utf8))
        // 应用光标键模式（DECCKM）下方向键换成 SS3。
        vt.feed(Array("\u{1b}[?1h".utf8))
        #expect(vt.encode(KeyInput(key: .up)) == Array("\u{1b}OA".utf8))
        #expect(vt.encode(KeyInput(key: .escape)) == [0x1B])
        #expect(vt.encode(KeyInput(key: .enter)) == [0x0D])
        #expect(vt.encode(KeyInput(key: .tab)) == [0x09])
        #expect(vt.encode(KeyInput(key: .backspace)) == [0x7F])
    }

    /// 硬件键盘的 Shift+回车带着 Shift 编码，程序分得出它和回车；开着 Kitty 键盘协议时按协议编。
    @Test func shiftEnterFollowsTheKeyboardProtocol() throws {
        let vt = try terminal()
        let shiftEnter = KeyInput(key: .enter, modifiers: .shift)
        #expect(vt.encode(shiftEnter) != vt.encode(KeyInput(key: .enter)))
        vt.feed(Array("\u{1b}[>1u".utf8))
        #expect(vt.encode(shiftEnter) == Array("\u{1b}[13;2u".utf8))
        #expect(vt.encode(KeyInput(key: .enter)) == [0x0D])
    }

    @Test func controlCharacters() throws {
        let vt = try terminal()
        let ctrlC = try #require(KeyInput.typing("c", modifiers: .control))
        #expect(vt.encode(ctrlC) == [0x03])
        let plain = try #require(KeyInput.typing("|"))
        #expect(vt.encode(plain) == Array("|".utf8))
    }

    @Test func pasteIsBracketedWhenAsked() throws {
        let vt = try terminal()
        #expect(vt.encodePaste("a\nb") == Array("a\rb".utf8))
        vt.feed(Array("\u{1b}[?2004h".utf8))
        #expect(vt.bracketedPaste)
        #expect(vt.encodePaste("a\nb") == Array("\u{1b}[200~a\nb\u{1b}[201~".utf8))
    }

    // MARK: 选区

    @Test func selectWordPicksTheWordUnderTheCell() throws {
        let vt = try terminal()
        vt.feed(Array("hello world".utf8))
        #expect(vt.selectWord(column: 7, row: 0))
        #expect(vt.hasSelection)
        #expect(vt.selectionText() == "world")
        #expect(vt.selectionBounds == SelectionBounds(start: GridCell(column: 6, row: 0), end: GridCell(column: 10, row: 0)))
    }

    /// 按在宽字符的后一格上也选中这个词，选中的列把宽字符的两格都算上。
    @Test func selectWordOnWideCharacters() throws {
        let vt = try terminal()
        vt.feed(Array("中文 ok".utf8))
        #expect(vt.selectWord(column: 1, row: 0))
        #expect(vt.selectionText() == "中文")
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        #expect(frame.selected[0] == 0...3)
        #expect(frame.selected[1] == nil)
    }

    @Test func fullWidthPunctuationEndsAWord() throws {
        let vt = try terminal()
        vt.feed(Array("你好，世界".utf8))
        #expect(vt.selectWord(column: 0, row: 0))
        #expect(vt.selectionText() == "你好")
    }

    @Test func selectWordOnBlankCellFails() throws {
        let vt = try terminal()
        vt.feed(Array("hi".utf8))
        #expect(!vt.selectWord(column: 10, row: 2))
        #expect(!vt.hasSelection)
        #expect(vt.selectionBounds == nil)
    }

    /// 选区跟着内容走：新输出把屏幕往上推时，选中的行跟着上移，改了的行算进 `FrameChange`。
    @Test func selectionFollowsScrollingOutput() throws {
        let vt = try terminal()
        vt.feed(Array("\r\n\r\nhello world".utf8))
        #expect(vt.selectWord(column: 0, row: 2))
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        #expect(frame.selected[2] == 0...4)
        vt.feed(Array("\r\n\r\n\r\n".utf8))
        let change = vt.refresh(&frame)
        #expect(change.full || change.rows.contains(1))
        #expect(frame.selected[1] == 0...4)
        #expect(frame.selected[2] == nil)
        #expect(vt.selectionBounds?.start == GridCell(column: 0, row: 1))
        #expect(vt.selectionText() == "hello")
    }

    /// 起点拖过了终点，挪过去的那一端变成终点，另一端不动。
    @Test func extendingPastTheOtherEndSwapsEnds() throws {
        let vt = try terminal()
        vt.feed(Array("hello world".utf8))
        #expect(vt.selectWord(column: 0, row: 0))
        #expect(vt.extendSelection(moving: .start, column: 8, row: 0) == .end)
        #expect(vt.selectionText() == "o wor")
        #expect(vt.selectionBounds == SelectionBounds(start: GridCell(column: 4, row: 0), end: GridCell(column: 8, row: 0)))
        #expect(vt.extendSelection(moving: .end, column: 10, row: 0) == .end)
        #expect(vt.selectionText() == "o world")
        // 行列越出视口时夹在视口里。
        #expect(vt.extendSelection(moving: .start, column: -3, row: -1) == .start)
        #expect(vt.selectionText() == "hello world")
    }

    @Test func copyingASoftWrappedLineHasNoNewline() throws {
        let vt = try terminal()
        let long = String(repeating: "abcdefghij", count: 3)
        vt.feed(Array(long.utf8))
        #expect(vt.selectWord(column: 0, row: 0))
        #expect(vt.selectionText() == long)
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        #expect(frame.selected[0] == 0...19)
        #expect(frame.selected[1] == 0...9)
    }

    @Test func selectAllIncludesScrollback() throws {
        let vt = try terminal()
        let lines = (0..<10).map { "line\($0)" }
        vt.feed(Array(lines.joined(separator: "\r\n").utf8))
        #expect(vt.scrollbar.total > vt.scrollbar.length)
        #expect(vt.selectAll())
        #expect(vt.selectionText() == lines.joined(separator: "\n"))
        // 起点在回滚历史里，不在视口里。
        #expect(vt.selectionBounds == SelectionBounds(start: nil, end: GridCell(column: 4, row: 4)))
    }

    @Test func clearSelectionClearsEveryRow() throws {
        let vt = try terminal()
        vt.feed(Array("hello world".utf8))
        #expect(vt.selectWord(column: 0, row: 0))
        var frame = ScreenFrame()
        _ = vt.refresh(&frame)
        #expect(frame.selected[0] != nil)
        vt.clearSelection()
        _ = vt.refresh(&frame)
        #expect(!vt.hasSelection)
        #expect(frame.selected.allSatisfy { $0 == nil })
        #expect(vt.selectionBounds == nil)
        #expect(vt.selectionText() == nil)
    }
}
