/// 程序自己管滚动时（`VTerminal.programScrolls`）一次挪好几行，画面一格一格地跳。这里比较前后两屏，认出整块
/// 挪动的那些行，让它们从原来的位置匀速滑到新位置；没挪的行（标题、输入框）不动。只算位置，不画。
struct ScrollGlide {
    /// 在滑的那一块占屏幕的哪些行，滑的时候只画在这一块里。
    let rows: ClosedRange<Int>
    /// 滑出 `rows`、已经不在屏幕上的旧行，按它们接在 `rows` 上面或下面的行号存（可以是负的，或者超出屏幕）。
    let trail: [Int: [ScreenCell]]
    private let start: Double
    private let startedAt: Double

    /// 滑多久（秒）。比两批滚轮的间隔长一些：连着滚时下一批在滑完之前就到，剩下的并进去接着滑，速度才匀。
    static let duration = 0.09

    /// 至少这么多行有字的对得上才算整块挪动。
    private static let minMatches = 3

    func isOver(at now: Double) -> Bool { now - startedAt >= Self.duration }

    /// 时刻 `now`（秒）时 `rows` 和 `trail` 往下错开几行，往上为负。
    func offset(at now: Double) -> Double {
        start * (1 - min(max((now - startedAt) / Self.duration, 0), 1))
    }

    /// 屏幕从 `old` 变成 `new` 以后该怎么滑，不用滑时为空。`current` 是正在滑的，没滑完的接着滑；内容没有整块
    /// 挪动、也没有大变时照旧滑完。
    static func next(
        after current: ScrollGlide?, from old: [[ScreenCell]], to new: [[ScreenCell]], at now: Double
    ) -> ScrollGlide? {
        guard old.count == new.count, old.first?.count == new.first?.count else { return nil }
        let active = current.flatMap { $0.isOver(at: now) ? nil : $0 }
        guard let shift = shift(from: old, to: new) else {
            guard let active, active.rows.count(where: { old[$0] != new[$0] }) * 2 < active.rows.count else {
                return nil
            }
            return active
        }
        // 换屏之前看得到的那一行：正在滑时连着滑出去的旧行一起算。
        func shown(_ row: Int) -> [ScreenCell]? {
            if let active, !active.rows.contains(row), let cells = active.trail[row] { return cells }
            return shift.rows.contains(row) || active?.rows.contains(row) == true ? old[row] : nil
        }
        var offset = (active?.offset(at: now) ?? 0) - Double(shift.lines)
        var trail: [Int: [ScreenCell]] = [:]
        for distance in 0..<Int(abs(offset).rounded(.up)) {
            let row = offset < 0 ? shift.rows.upperBound + 1 + distance : shift.rows.lowerBound - 1 - distance
            guard let cells = shown(row - shift.lines) else { break }
            trail[row] = cells
        }
        offset = min(max(offset, -Double(trail.count)), Double(trail.count))
        return offset == 0 ? nil : ScrollGlide(rows: shift.rows, trail: trail, start: offset, startedAt: now)
    }

    /// 哪些行整块挪了几行（往下为正）；认不出时为空。
    private static func shift(
        from old: [[ScreenCell]], to new: [[ScreenCell]]
    ) -> (rows: ClosedRange<Int>, lines: Int)? {
        let from = old.map(key(of:))
        let to = new.map(key(of:))
        func changed(_ row: Int) -> Bool { from[row] != to[row] }
        func moved(_ row: Int, by lines: Int) -> Bool {
            from.indices.contains(row - lines) && to[row] == from[row - lines]
        }
        // 只看原地变了的、有字的行：没动的行和空行挪到哪都可能碰巧对得上。
        let candidates = to.indices.filter { changed($0) && to[$0] != nil }
        var lines = 0
        var matches = 0
        for distance in to.indices.dropFirst() {
            for signed in [-distance, distance] {
                let count = candidates.count { moved($0, by: signed) }
                if count > matches { (matches, lines) = (count, signed) }
            }
        }
        // 刚露出来的那几行本来就对不上。
        guard matches >= minMatches, matches * 2 >= candidates.count - abs(lines),
            var first = candidates.first(where: { moved($0, by: lines) }),
            var last = candidates.last(where: { moved($0, by: lines) })
        else { return nil }
        // 紧挨着的空行也算进来，再加上刚露出来的行。
        while first > 0, moved(first - 1, by: lines) { first -= 1 }
        while last + 1 < to.count, moved(last + 1, by: lines) { last += 1 }
        return (min(first, first - lines)...max(last, last - lines), lines)
    }

    /// 两行画出来一样时相同；空行是 `nil`。
    private static func key(of row: [ScreenCell]) -> Int? {
        row.allSatisfy(isBlank) ? nil : row.hashValue
    }

    private static func isBlank(_ cell: ScreenCell) -> Bool {
        (cell.text.isEmpty || cell.text == " ") && cell.background == nil && cell.underline == .none
            && !cell.attributes.contains(.inverse)
    }
}
