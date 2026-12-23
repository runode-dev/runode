#if os(iOS)
    import CoreText
    import RunodeProtocol
    import UIKit

    /// 终端用的等宽字体和由它算出的单元格尺寸。
    struct TerminalFont {
        let size: CGFloat
        let regular: CTFont
        let bold: CTFont
        let italic: CTFont
        let boldItalic: CTFont
        let cellWidth: CGFloat
        let cellHeight: CGFloat
        let ascent: CGFloat
        /// 主字体里没有的私用区图标（Powerline、Nerd Font）退到的符号字体。
        let symbols: CTFont?

        init(size: CGFloat) {
            self.size = size
            symbols = SymbolFont.font(size: size)
            let regularFont = UIFont.monospacedSystemFont(ofSize: size, weight: .regular)
            let boldFont = UIFont.monospacedSystemFont(ofSize: size, weight: .bold)
            regular = regularFont as CTFont
            bold = boldFont as CTFont
            func italicized(_ font: UIFont) -> CTFont {
                guard let descriptor = font.fontDescriptor.withSymbolicTraits(font.fontDescriptor.symbolicTraits.union(.traitItalic))
                else { return font as CTFont }
                return UIFont(descriptor: descriptor, size: size) as CTFont
            }
            italic = italicized(regularFont)
            boldItalic = italicized(boldFont)
            var character: UniChar = 0x4D  // "M"
            var glyph = CGGlyph()
            CTFontGetGlyphsForCharacters(regular, &character, &glyph, 1)
            var advance = CGSize.zero
            CTFontGetAdvancesForGlyphs(regular, .horizontal, &glyph, &advance, 1)
            cellWidth = advance.width
            ascent = CTFontGetAscent(regular)
            cellHeight = ceil(ascent + CTFontGetDescent(regular) + CTFontGetLeading(regular))
        }

        /// 细线（下划线、删除线、Powerline 的细折线）的粗细。
        var thickness: CGFloat { max(1, size / 14) }

        func font(bold isBold: Bool, italic isItalic: Bool) -> CTFont {
            switch (isBold, isItalic) {
            case (true, true): boldItalic
            case (true, false): bold
            case (false, true): italic
            case (false, false): regular
            }
        }
    }

    /// 用 CoreText 画一屏 `ScreenFrame`：背景、文字、下划线和删除线、光标。只重画脏了的行（调用方按行
    /// `setNeedsDisplay(in:)`），整屏的位图由 UIKit 留着。
    final class TerminalGridView: UIView {
        var font = TerminalFont(size: 13)
        var screen = ScreenFrame()
        var settings = TermSettings.default
        /// 视图没有键盘焦点时光标画成空心的。
        var hasKeyboardFocus = false {
            didSet { if hasKeyboardFocus != oldValue { invalidateCursor() } }
        }
        /// 上次刷新以来 `draw` 一共花的时间，`TerminalView.scheduleRefresh` 按它拉开两次刷新、取走后清零。
        var drawTime: Duration = .zero
        /// 按 `ScreenImage` 的 id 和版本取图片的像素，由持有 VT 的一方给（`VTerminal.image`）。
        var imageSource: ((UInt32, UInt64) -> CGImage?)?
        /// 画过的图片，按版本存，`pruneImages` 丢掉帧里没有了的。
        private var imageCache: [UInt64: CGImage] = [:]
        private var colorCache: [Rgb: CGColor] = [:]
        /// 要找后备字体排版的多码位字素簇（emoji 序列、组合字符）排好的 CTLine 和宽度，按文字和字体缓存：
        /// 整屏重画时（全屏 agent 界面每滚一下都是）不再逐字重新排版。颜色从上下文取，不进缓存键。
        private var lineCache: [LineKey: (line: CTLine, advance: CGFloat)] = [:]
        /// `plainGlyph` 查过的字形，没有的也记下（`nil`）。
        private var glyphCache: [LineKey: PlainGlyph?] = [:]
        private struct LineKey: Hashable {
            let text: String
            let font: CTFont
        }

        override init(frame: CGRect) {
            super.init(frame: frame)
            isOpaque = true
            contentMode = .topLeft
            layer.drawsAsynchronously = false
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) {
            fatalError("init(coder:) is not supported")
        }

        /// 网格在字体尺寸下占的大小（点）。
        var gridSize: CGSize {
            CGSize(width: CGFloat(screen.columns) * font.cellWidth, height: CGFloat(screen.rows) * font.cellHeight)
        }

        func rect(forRow row: Int) -> CGRect {
            CGRect(x: 0, y: CGFloat(row) * font.cellHeight, width: bounds.width, height: font.cellHeight)
        }

        /// 光标所在格子（宽字符占两格）的矩形；没有光标时为空。
        var cursorRect: CGRect? {
            guard let cursor = screen.cursor else { return nil }
            let column = cursor.onWideTail ? max(cursor.column - 1, 0) : cursor.column
            let wide = cellAt(row: cursor.row, column: column)?.width == .wide
            return CGRect(
                x: CGFloat(column) * font.cellWidth, y: CGFloat(cursor.row) * font.cellHeight,
                width: font.cellWidth * (wide ? 2 : 1), height: font.cellHeight)
        }

        func invalidateCursor() {
            if let cursor = screen.cursor {
                setNeedsDisplay(rect(forRow: cursor.row))
            }
        }

        private func cellAt(row: Int, column: Int) -> ScreenCell? {
            guard row >= 0, row < screen.cells.count, column >= 0, column < screen.cells[row].count else { return nil }
            return screen.cells[row][column]
        }

        private func color(_ rgb: Rgb, alpha: CGFloat = 1) -> CGColor {
            if alpha == 1, let cached = colorCache[rgb] { return cached }
            let color = CGColor(
                srgbRed: CGFloat(rgb.r) / 255, green: CGFloat(rgb.g) / 255, blue: CGFloat(rgb.b) / 255, alpha: alpha)
            if alpha == 1 {
                // 真彩色渐变一屏就能有上万种颜色，不设上限会一直涨。
                if colorCache.count > 20_000 { colorCache.removeAll() }
                colorCache[rgb] = color
            }
            return color
        }

        /// 单元格实际的前景、背景色：没设的用默认色，反显时对调。
        private func colors(of cell: ScreenCell) -> (foreground: Rgb, background: Rgb) {
            let foreground = cell.foreground ?? screen.foreground
            let background = cell.background ?? screen.background
            return cell.attributes.contains(.inverse) ? (background, foreground) : (foreground, background)
        }

        /// 第 `row` 行第 `column` 列格子画出来的颜色：落在选区里时换成选区的配色。
        private func colors(of cell: ScreenCell, row: Int, column: Int) -> (foreground: Rgb, background: Rgb) {
            let plain = colors(of: cell)
            guard screen.selected.indices.contains(row), let range = screen.selected[row], range.contains(column)
            else { return plain }
            return SelectionGeometry.selectionColors(
                foreground: plain.foreground, background: plain.background, settings: settings,
                screenBackground: screen.background)
        }

        override func draw(_ rect: CGRect) {
            let started = ContinuousClock.now
            defer { drawTime += .now - started }
            guard let context = UIGraphicsGetCurrentContext() else { return }
            context.setFillColor(color(screen.background))
            context.fill(rect)
            guard screen.rows > 0, font.cellHeight > 0 else { return }
            let first = max(0, Int(rect.minY / font.cellHeight))
            let last = min(screen.rows - 1, Int((rect.maxY - 0.01) / font.cellHeight))
            guard first <= last else { return }
            drawImages(.belowBackground)
            for row in first...last {
                drawBackgrounds(row: row, in: context)
            }
            drawImages(.belowText)
            for row in first...last {
                drawText(row: row, in: context)
            }
            drawImages(.aboveText)
            if let cursor = screen.cursor, (first...last).contains(cursor.row) {
                drawCursor(cursor, in: context)
            }
        }

        /// 画一层图片。整张画、靠上下文裁到要重画的那几行，跨几行的图片只重画一行时也对得上。
        private func drawImages(_ layer: ImageLayer) {
            for image in screen.images where image.layer == layer {
                guard let pixels = cachedImage(image),
                    let part = pixels.cropping(
                        to: CGRect(
                            x: Int(image.sourceX), y: Int(image.sourceY), width: Int(image.sourceWidth),
                            height: Int(image.sourceHeight)))
                else { continue }
                let shown = CGRect(
                    x: image.x * font.cellWidth, y: image.y * font.cellHeight, width: image.width * font.cellWidth,
                    height: image.height * font.cellHeight)
                UIImage(cgImage: part).draw(in: shown)
            }
        }

        private func cachedImage(_ image: ScreenImage) -> CGImage? {
            if let cached = imageCache[image.generation] { return cached }
            guard let pixels = imageSource?(image.id, image.generation) else { return nil }
            imageCache[image.generation] = pixels
            return pixels
        }

        /// 丢掉帧里已经没有了的图片。
        func pruneImages() {
            let shown = Set(screen.images.map(\.generation))
            imageCache = imageCache.filter { shown.contains($0.key) }
        }

        /// 背景按同色的一段一起填：格子宽度不是整像素，一格一格填时同色的相邻格子之间会露出细缝。
        private func drawBackgrounds(row: Int, in context: CGContext) {
            let top = CGFloat(row) * font.cellHeight
            var run: (start: Int, end: Int, color: Rgb)?
            func flush() {
                guard let current = run else { return }
                context.setFillColor(color(current.color))
                context.fill(
                    CGRect(
                        x: CGFloat(current.start) * font.cellWidth, y: top,
                        width: CGFloat(current.end - current.start) * font.cellWidth, height: font.cellHeight))
                run = nil
            }
            for (column, cell) in screen.cells[row].enumerated() {
                // 宽字符的后一格跟着前一格的背景走。
                let background =
                    cell.width == .spacerTail && column > 0
                    ? colors(of: screen.cells[row][column - 1], row: row, column: column - 1).background
                    : colors(of: cell, row: row, column: column).background
                if let current = run, current.color == background, current.end == column {
                    run?.end = column + 1
                    continue
                }
                flush()
                if background != screen.background {
                    run = (column, column + 1, background)
                }
            }
            flush()
        }

        /// 这一格后面紧跟着一个空格子：图标可以占两格宽，和 Ghostty 处理 Nerd Font 图标的做法一样。
        private func followedByBlank(row: Int, column: Int) -> Bool {
            guard let next = cellAt(row: row, column: column + 1) else { return false }
            return next.width == .narrow && (next.text.isEmpty || next.text == " ")
        }

        private func drawText(row: Int, in context: CGContext) {
            let top = CGFloat(row) * font.cellHeight
            let baseline = top + font.ascent
            drawPlainGlyphs(row: row, baseline: baseline, in: context)
            for (column, cell) in screen.cells[row].enumerated() {
                guard cell.width != .spacerTail, cell.width != .spacerHead else { continue }
                let x = CGFloat(column) * font.cellWidth
                let width = font.cellWidth * (cell.width == .wide ? 2 : 1)
                let ink = ink(of: cell, row: row, column: column)
                let ctFont = font.font(bold: cell.attributes.contains(.bold), italic: cell.attributes.contains(.italic))
                if hasText(cell), plainGlyph(cell.text, font: ctFont) == nil {
                    let cellRect = CGRect(x: x, y: top, width: width, height: font.cellHeight)
                    if !drawPowerline(cell.text, in: cellRect, color: ink, context: context) {
                        let iconWidth =
                            cell.width == .narrow && followedByBlank(row: row, column: column) ? width * 2 : width
                        drawGlyphs(
                            cell.text, font: ctFont, color: ink, at: CGPoint(x: x, y: baseline), width: width,
                            iconWidth: iconWidth, in: context)
                    }
                }
                if cell.underline != .none {
                    drawUnderline(
                        cell.underline, x: x, baseline: baseline, bottom: top + font.cellHeight, width: width,
                        color: cell.underlineColor.map { color($0, alpha: alpha(of: cell)) } ?? ink, in: context)
                }
                if cell.attributes.contains(.strikethrough) {
                    context.setFillColor(ink)
                    context.fill(CGRect(x: x, y: top + font.cellHeight / 2, width: width, height: font.thickness))
                }
            }
        }

        /// 画在基线下面，不越过这一行的底边 `bottom`：一行变了只重画这一行，画到下一行里的部分会缺掉或残留。
        private func drawUnderline(
            _ style: UnderlineStyle, x: CGFloat, baseline: CGFloat, bottom: CGFloat, width: CGFloat, color: CGColor,
            in context: CGContext
        ) {
            let thickness = font.thickness
            let height =
                switch style {
                case .double: thickness * 3
                case .curly: thickness * 2
                case .none, .single, .dotted, .dashed: thickness
                }
            let y = min(baseline + max(1, font.size * 0.12), bottom - height)
            context.setFillColor(color)
            func line(_ start: CGFloat, _ length: CGFloat, y: CGFloat) {
                context.fill(CGRect(x: x + start, y: y, width: length, height: thickness))
            }
            switch style {
            case .none: break
            case .single: line(0, width, y: y)
            case .double:
                line(0, width, y: y)
                line(0, width, y: y + thickness * 2)
            case .curly:
                // 一格一个整波，从波峰画到波峰，相邻格子接得上。
                let (crest, trough) = (y - thickness / 2, y + thickness * 1.5)
                context.move(to: CGPoint(x: x, y: crest))
                context.addCurve(
                    to: CGPoint(x: x + width / 2, y: trough), control1: CGPoint(x: x + width / 4, y: crest),
                    control2: CGPoint(x: x + width / 4, y: trough))
                context.addCurve(
                    to: CGPoint(x: x + width, y: crest), control1: CGPoint(x: x + width * 3 / 4, y: trough),
                    control2: CGPoint(x: x + width * 3 / 4, y: crest))
                context.setStrokeColor(color)
                context.setLineWidth(thickness)
                context.strokePath()
            case .dotted:
                let dots = max(1, (width / (thickness * 2)).rounded(.down))
                for dot in 0..<Int(dots) { line(CGFloat(dot) * width / dots, thickness, y: y) }
            case .dashed:
                // 两头各三分之一，和邻格的连成一段。
                line(0, width / 3, y: y)
                line(width * 2 / 3, width / 3, y: y)
            }
        }

        private func hasText(_ cell: ScreenCell) -> Bool {
            !cell.text.isEmpty && cell.text != " " && !cell.attributes.contains(.invisible)
        }

        private func ink(of cell: ScreenCell, row: Int, column: Int) -> CGColor {
            color(colors(of: cell, row: row, column: column).foreground, alpha: alpha(of: cell))
        }

        /// 淡色（SGR 2）的字和下划线画得半透明。
        private func alpha(of cell: ScreenCell) -> CGFloat {
            cell.attributes.contains(.faint) ? 0.6 : 1
        }

        /// 有直接字形的格子按同字体、同颜色攒成一段，一次 `CTFontDrawGlyphs` 画完，省掉逐格的状态保存、
        /// 字形查找和排版。`plainGlyph` 给不出字形的格子由 `drawText` 逐格画。
        private func drawPlainGlyphs(row: Int, baseline: CGFloat, in context: CGContext) {
            context.saveGState()
            defer { context.restoreGState() }
            context.textMatrix = .identity
            context.translateBy(x: 0, y: baseline)
            context.scaleBy(x: 1, y: -1)
            var run: (font: CTFont, color: CGColor)?
            var glyphs: [CGGlyph] = []
            var positions: [CGPoint] = []
            func flush() {
                guard let current = run, !glyphs.isEmpty else { return }
                context.setFillColor(current.color)
                CTFontDrawGlyphs(current.font, glyphs, positions, glyphs.count, context)
                glyphs.removeAll(keepingCapacity: true)
                positions.removeAll(keepingCapacity: true)
            }
            for (column, cell) in screen.cells[row].enumerated() {
                guard cell.width == .narrow || cell.width == .wide, hasText(cell) else { continue }
                let ctFont = font.font(bold: cell.attributes.contains(.bold), italic: cell.attributes.contains(.italic))
                guard let plain = plainGlyph(cell.text, font: ctFont) else { continue }
                let ink = ink(of: cell, row: row, column: column)
                if run?.font != plain.font || run?.color != ink {
                    flush()
                    run = (plain.font, ink)
                }
                var x = CGFloat(column) * font.cellWidth
                if let advance = plain.centeredAdvance {
                    x += max(0, (font.cellWidth * (cell.width == .wide ? 2 : 1) - advance) / 2)
                }
                glyphs.append(plain.glyph)
                positions.append(CGPoint(x: x, y: 0))
            }
            flush()
        }

        /// 一个能直接画的字形：等宽字体里的画在格子左边；后备字体里的（中文等）带着宽度，在格子里居中。
        private struct PlainGlyph {
            let font: CTFont
            let glyph: CGGlyph
            let centeredAdvance: CGFloat?
        }

        /// 只有一个码位、又不是自己画的制表符、Powerline 符号和私用区图标时，它在等宽字体或系统后备字体
        /// 里的字形；否则（组合字符、emoji 序列这些多码位的字素簇）为空，交给 CTLine。
        private func plainGlyph(_ text: String, font ctFont: CTFont) -> PlainGlyph? {
            let key = LineKey(text: text, font: ctFont)
            if let cached = glyphCache[key] { return cached }
            var plain: PlainGlyph?
            if let scalar = text.unicodeScalars.first, text.unicodeScalars.count == 1,
                !BoxDrawing.handles(scalar), !BlockElement.handles(scalar), !PowerlineGlyph.handles(scalar)
            {
                var units = Array(text.utf16)
                var glyphs = [CGGlyph](repeating: 0, count: units.count)
                if CTFontGetGlyphsForCharacters(ctFont, &units, &glyphs, units.count), glyphs[0] != 0 {
                    plain = PlainGlyph(font: ctFont, glyph: glyphs[0], centeredAdvance: nil)
                } else if !SymbolFont.isPrivateUse(scalar) {
                    // 默认按文字画的字带上文字样式选择符去找，免得挑中彩色 emoji 字体。
                    let query = TextPresentation.prefersText(scalar) ? text + String(TextPresentation.selector) : text
                    let fallback = CTFontCreateForString(
                        ctFont, query as CFString, CFRange(location: 0, length: query.utf16.count))
                    if CTFontGetGlyphsForCharacters(fallback, &units, &glyphs, units.count), glyphs[0] != 0 {
                        let advance = CTFontGetAdvancesForGlyphs(fallback, .horizontal, &glyphs, nil, 1)
                        plain = PlainGlyph(font: fallback, glyph: glyphs[0], centeredAdvance: CGFloat(advance))
                    }
                }
            }
            if glyphCache.count > 20_000 { glyphCache.removeAll() }
            glyphCache[key] = plain
            return plain
        }

        /// 制表符、块元素和 Powerline 的几何分隔符按格子自己画（`BoxDrawing`、`BlockElement`、
        /// `PowerlineGlyph`）；不是这类字符时返回 false。Powerline 的形状左右各多画半个像素，盖住格子宽度
        /// 不是整像素时和相邻格子背景之间露出的缝。
        private func drawPowerline(_ text: String, in rect: CGRect, color: CGColor, context: CGContext) -> Bool {
            guard let scalar = text.unicodeScalars.first, text.unicodeScalars.count == 1 else { return false }
            if BoxDrawing.handles(scalar) {
                let scale = max(contentScaleFactor, 1)
                guard let path = BoxDrawing.path(for: scalar, in: rect, thickness: font.thickness, scale: scale)
                else { return false }
                context.saveGState()
                defer { context.restoreGState() }
                context.addPath(path)
                context.setFillColor(color)
                context.fillPath()
                return true
            }
            if let (path, alpha) = BlockElement.shape(for: scalar, in: rect, scale: max(contentScaleFactor, 1)) {
                context.saveGState()
                defer { context.restoreGState() }
                context.addPath(path)
                context.setFillColor(color.copy(alpha: color.alpha * alpha) ?? color)
                context.fillPath()
                return true
            }
            guard PowerlineGlyph.handles(scalar) else { return false }
            let hair = 0.5 / max(contentScaleFactor, 1)
            let padded = rect.insetBy(dx: -hair, dy: 0)
            guard let (path, paint) = PowerlineGlyph.path(for: scalar, in: padded, thickness: font.thickness) else {
                return false
            }
            context.saveGState()
            defer { context.restoreGState() }
            context.clip(to: padded)
            context.addPath(path)
            switch paint {
            case .fill:
                context.setFillColor(color)
                context.fillPath()
            case .stroke(let width):
                context.setStrokeColor(color)
                context.setLineWidth(width)
                context.setLineCap(.butt)
                context.strokePath()
            }
            return true
        }

        /// 画一个字素簇：等宽字体里有的字直接画字形；私用区的图标主字体缺字时退到打包的符号字体，缩放到
        /// `iconWidth` 宽、在格子里居中；其余（中文、emoji、组合字符）交给 CTLine 找系统的后备字体，比格子
        /// 窄时在格子里居中（宽字符占的两格比中文字形宽一点）。
        private func drawGlyphs(
            _ text: String, font ctFont: CTFont, color: CGColor, at origin: CGPoint, width: CGFloat,
            iconWidth: CGFloat, in context: CGContext
        ) {
            context.saveGState()
            defer { context.restoreGState() }
            context.textMatrix = .identity
            context.translateBy(x: origin.x, y: origin.y)
            context.scaleBy(x: 1, y: -1)
            if let scalar = text.unicodeScalars.first, text.unicodeScalars.count == 1 {
                var units = Array(text.utf16)
                var glyphs = [CGGlyph](repeating: 0, count: units.count)
                if CTFontGetGlyphsForCharacters(ctFont, &units, &glyphs, units.count), glyphs[0] != 0 {
                    context.setFillColor(color)
                    var position = CGPoint.zero
                    CTFontDrawGlyphs(ctFont, &glyphs, &position, 1, context)
                    return
                }
                if SymbolFont.isPrivateUse(scalar), let symbols = font.symbols,
                    CTFontGetGlyphsForCharacters(symbols, &units, &glyphs, units.count), glyphs[0] != 0
                {
                    drawSymbol(glyphs[0], from: symbols, color: color, width: iconWidth, in: context)
                    return
                }
            }
            let (line, advance) = cachedLine(text, font: ctFont)
            context.setFillColor(color)
            context.textPosition = CGPoint(x: max(0, (width - advance) / 2), y: 0)
            CTLineDraw(line, context)
        }

        private func cachedLine(_ text: String, font ctFont: CTFont) -> (line: CTLine, advance: CGFloat) {
            let key = LineKey(text: text, font: ctFont)
            if let cached = lineCache[key] { return cached }
            // shortcut: 不按冷热淘汰，满了整个清掉，一屏能出现的字有限；真常常清空时换 LRU
            if lineCache.count > 20_000 { lineCache.removeAll() }
            let attributed = NSAttributedString(
                string: text,
                attributes: [
                    NSAttributedString.Key(kCTFontAttributeName as String): ctFont,
                    NSAttributedString.Key(kCTForegroundColorFromContextAttributeName as String): true,
                ])
            let line = CTLineCreateWithAttributedString(attributed)
            let entry = (line, CGFloat(CTLineGetTypographicBounds(line, nil, nil, nil)))
            lineCache[key] = entry
            return entry
        }

        /// 在已经平移到基线、翻转成 y 向上的坐标系里画一个符号字体的字形：按字形的外框缩到 `width` 宽、
        /// 不超过格子高，水平居中，竖直方向以格子中线居中。
        private func drawSymbol(_ glyph: CGGlyph, from symbols: CTFont, color: CGColor, width: CGFloat, in context: CGContext) {
            var glyph = glyph
            let natural = CTFontGetBoundingRectsForGlyphs(symbols, .horizontal, &glyph, nil, 1)
            guard natural.width > 0, natural.height > 0 else { return }
            let scale = min(1, width * 0.96 / natural.width, font.cellHeight * 0.96 / natural.height)
            let scaled = CTFontCreateCopyWithAttributes(symbols, CTFontGetSize(symbols) * scale, nil, nil)
            let bounds = CTFontGetBoundingRectsForGlyphs(scaled, .horizontal, &glyph, nil, 1)
            let center = font.ascent - font.cellHeight / 2
            var position = CGPoint(x: (width - bounds.width) / 2 - bounds.minX, y: center - bounds.midY)
            context.setFillColor(color)
            CTFontDrawGlyphs(scaled, &glyph, &position, 1, context)
        }

        private func drawCursor(_ cursor: ScreenCursor, in context: CGContext) {
            guard let rect = cursorRect else { return }
            let column = cursor.onWideTail ? max(cursor.column - 1, 0) : cursor.column
            let cell = cellAt(row: cursor.row, column: column) ?? .blank
            let (cellForeground, cellBackground) = colors(of: cell)
            let cursorColor =
                settings.cursorColor?.resolved(foreground: cellForeground, background: cellBackground)
                ?? screen.cursorColor ?? screen.foreground
            let shape: CursorShape = hasKeyboardFocus ? cursor.shape : .blockHollow
            context.setFillColor(color(cursorColor))
            context.setStrokeColor(color(cursorColor))
            switch shape {
            case .block:
                context.fill(rect)
                // 隐藏的字（SGR 8）光标压在上面也不露出来。
                guard hasText(cell) else { return }
                let textColor =
                    settings.cursorText?.resolved(foreground: cellForeground, background: cellBackground)
                    ?? cellBackground
                let textInk = color(textColor)
                if drawPowerline(cell.text, in: rect, color: textInk, context: context) { return }
                let ctFont = font.font(bold: cell.attributes.contains(.bold), italic: cell.attributes.contains(.italic))
                drawGlyphs(
                    cell.text, font: ctFont, color: textInk, at: CGPoint(x: rect.minX, y: rect.minY + font.ascent),
                    width: rect.width, iconWidth: rect.width, in: context)
            case .blockHollow:
                context.setLineWidth(1)
                context.stroke(rect.insetBy(dx: 0.5, dy: 0.5))
            case .bar:
                context.fill(CGRect(x: rect.minX, y: rect.minY, width: max(1.5, font.size / 8), height: rect.height))
            case .underline:
                let height = max(1.5, font.size / 8)
                context.fill(CGRect(x: rect.minX, y: rect.maxY - height, width: rect.width, height: height))
            }
        }
    }
#endif
