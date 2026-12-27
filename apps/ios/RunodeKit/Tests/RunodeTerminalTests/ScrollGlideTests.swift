import Testing

@testable import RunodeTerminal

/// 程序一次挪好几行时，哪一块跟着滑、滑到哪了。
@Suite struct ScrollGlideTests {
    private func row(_ text: String) -> [ScreenCell] {
        let letters = Array(text)
        return (0..<12).map { column in
            var cell = ScreenCell.blank
            if column < letters.count { cell.text = String(letters[column]) }
            return cell
        }
    }

    /// 顶上一行标题，中间十行内容（从第 `first` 行起，每第四行是空行），底下是分隔线、输入框和状态。
    private func screen(_ first: Int, status: String = "ready") -> [[ScreenCell]] {
        let content = (first..<first + 10).map { $0 % 4 == 0 ? "" : "line \($0)" }
        return (["title"] + content + ["------", "> ", status]).map(row)
    }

    /// 时刻 `now` 时，屏幕第 `y` 行的位置上画的是哪一行（错开整行时）。
    private func shown(_ glide: ScrollGlide, _ screen: [[ScreenCell]], _ y: Int, at now: Double) -> [ScreenCell]? {
        let row = y - Int(glide.offset(at: now).rounded())
        return glide.rows.contains(row) ? screen[row] : glide.trail[row]
    }

    @Test func scrollingUpSlidesTheContentDownFromWhereItWas() throws {
        let old = screen(101)
        let new = screen(98)
        let glide = try #require(ScrollGlide.next(after: nil, from: old, to: new, at: 1))
        #expect(glide.rows == 1...10)
        #expect(glide.offset(at: 1) == -3)
        for y in glide.rows { #expect(shown(glide, new, y, at: 1) == old[y]) }
        #expect(abs(glide.offset(at: 1 + ScrollGlide.duration / 2) + 1.5) < 0.001)
        #expect(glide.isOver(at: 1.001 + ScrollGlide.duration))
    }

    @Test func scrollingDownSlidesTheContentUpFromWhereItWas() throws {
        let old = screen(101)
        let new = screen(105, status: "busy")
        let glide = try #require(ScrollGlide.next(after: nil, from: old, to: new, at: 0))
        #expect(glide.rows == 1...10)
        #expect(glide.offset(at: 0) == 4)
        for y in glide.rows { #expect(shown(glide, new, y, at: 0) == old[y]) }
    }

    /// 盖在内容最后一行上的按钮（「跳到底部」）底下的字变了，它自己不跟着滑。
    @Test func aButtonOverTheLastRowStaysPut() throws {
        func covered(_ first: Int) -> [[ScreenCell]] {
            var rows = screen(first)
            rows[10] = row("\(first % 10) to bottom")
            return rows
        }
        #expect(try #require(ScrollGlide.next(after: nil, from: covered(101), to: covered(103), at: 0)).rows == 1...9)
        #expect(try #require(ScrollGlide.next(after: nil, from: covered(103), to: covered(101), at: 0)).rows == 1...9)
    }

    /// 每 60 毫秒来一批：没滑完的并进下一批，画面不往回跳，滑的速度稳在每批的行数上。
    @Test func steadyBatchesSlideAtASteadySpeed() throws {
        var glide: ScrollGlide?
        var first = 1_000
        var position = Double(first)
        var speeds: [Double] = []
        for batch in 0..<12 {
            let now = Double(batch) * 0.06
            let next = try #require(
                ScrollGlide.next(after: glide, from: screen(first), to: screen(first + 3), at: now))
            glide = next
            first += 3
            #expect(abs(Double(first) - next.offset(at: now) - position) < 0.001, "第 \(batch) 批接不上")
            position = Double(first) - next.offset(at: now + 0.06)
            speeds.append(position - (Double(first) - next.offset(at: now)))
        }
        for speed in speeds.dropFirst(6) { #expect(abs(speed - 3) < 0.05) }
    }

    /// 滑到一半折回：从现在画着的位置接着滑。
    @Test func turningBackContinuesFromWhereItIs() throws {
        let down = try #require(ScrollGlide.next(after: nil, from: screen(101), to: screen(105), at: 0))
        let back = try #require(ScrollGlide.next(after: down, from: screen(105), to: screen(102), at: 0.045))
        #expect(abs((105 - down.offset(at: 0.045)) - (102 - back.offset(at: 0.045))) < 0.001)
    }

    /// 状态行变了不打断正在滑的；内容整个换掉时马上停。
    @Test func onlyABigChangeStopsTheSlide() throws {
        let glide = try #require(ScrollGlide.next(after: nil, from: screen(101), to: screen(104), at: 0))
        let kept = ScrollGlide.next(after: glide, from: screen(104), to: screen(104, status: "busy"), at: 0.03)
        #expect(kept?.offset(at: 0.03) == glide.offset(at: 0.03))
        #expect(ScrollGlide.next(after: glide, from: screen(104), to: screen(500), at: 0.03) == nil)
    }

    @Test func screensThatDidNotMoveDoNotSlide() {
        #expect(ScrollGlide.next(after: nil, from: screen(101), to: screen(101, status: "busy"), at: 0) == nil)
        #expect(ScrollGlide.next(after: nil, from: screen(101), to: screen(500), at: 0) == nil)
        #expect(ScrollGlide.next(after: nil, from: screen(101), to: Array(screen(102).prefix(8)), at: 0) == nil)
    }
}
