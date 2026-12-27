package dev.runode.mobile.terminal

import kotlin.math.abs
import kotlin.math.ceil

/**
 * 程序自己管滚动时（[VTerminal.programScrolls]）一次挪好几行，画面一格一格地跳。这里比较前后两屏，认出整块挪动的
 * 那些行，让它们从原来的位置匀速滑到新位置；没挪的行（标题、输入框）不动。只算位置，不画。
 */
internal class ScrollGlide private constructor(
    /** 在滑的那一块占屏幕的哪些行，滑的时候只画在这一块里。 */
    val rows: IntRange,
    /** 滑出 [rows]、已经不在屏幕上的旧行，按它们接在 [rows] 上面或下面的行号存（可以是负的，或者超出屏幕）。 */
    val trail: Map<Int, Array<ScreenCell>>,
    private val start: Double,
    private val startedAt: Long,
) {
    fun isOver(now: Long): Boolean = now - startedAt >= DURATION_MS

    /** 时刻 [now]（毫秒）时 [rows] 和 [trail] 往下错开几行，往上为负。 */
    fun offset(now: Long): Double = start * (1 - ((now - startedAt) / DURATION_MS.toDouble()).coerceIn(0.0, 1.0))

    private class Shift(val rows: IntRange, val lines: Int)

    companion object {
        /** 比两批滚轮的间隔长一些：连着滚时下一批在滑完之前就到，剩下的并进去接着滑，速度才匀。 */
        const val DURATION_MS = 90L

        /** 至少这么多行有字的对得上才算整块挪动。 */
        private const val MIN_MATCHES = 3

        /**
         * 屏幕从 [old] 变成 [new] 以后该怎么滑，不用滑时为空。[current] 是正在滑的，没滑完的接着滑；内容没有整块挪动、
         * 也没有大变时照旧滑完。
         */
        fun next(
            current: ScrollGlide?, old: Array<Array<ScreenCell>>, new: Array<Array<ScreenCell>>, now: Long,
        ): ScrollGlide? {
            if (old.size != new.size || old.firstOrNull()?.size != new.firstOrNull()?.size) return null
            val active = current?.takeUnless { it.isOver(now) }
            val shift = shift(old, new) ?: return active?.takeIf { glide ->
                glide.rows.count { !old[it].contentEquals(new[it]) } * 2 < glide.rows.count()
            }
            // 换屏之前看得到的那一行：正在滑时连着滑出去的旧行一起算。
            fun shown(row: Int): Array<ScreenCell>? = when {
                active != null && row !in active.rows && row in active.trail -> active.trail[row]
                row in shift.rows || (active != null && row in active.rows) -> old[row]
                else -> null
            }
            var offset = (active?.offset(now) ?: 0.0) - shift.lines
            val trail = HashMap<Int, Array<ScreenCell>>()
            for (distance in 1..ceil(abs(offset)).toInt()) {
                val row = if (offset < 0) shift.rows.last + distance else shift.rows.first - distance
                trail[row] = shown(row - shift.lines) ?: break
            }
            offset = offset.coerceIn(-trail.size.toDouble(), trail.size.toDouble())
            return if (offset == 0.0) null else ScrollGlide(shift.rows, trail, offset, now)
        }

        /** 哪些行整块挪了几行（往下为正）；认不出时为空。 */
        private fun shift(old: Array<Array<ScreenCell>>, new: Array<Array<ScreenCell>>): Shift? {
            val from = IntArray(old.size) { key(old[it]) }
            val to = IntArray(new.size) { key(new[it]) }
            fun changed(row: Int) = from[row] != to[row]
            fun moved(row: Int, lines: Int) = row - lines in from.indices && to[row] == from[row - lines]
            // 只看原地变了的、有字的行：没动的行和空行挪到哪都可能碰巧对得上。
            val candidates = to.indices.filter { changed(it) && to[it] != BLANK }
            var lines = 0
            var matches = 0
            for (distance in 1 until to.size) {
                for (signed in intArrayOf(-distance, distance)) {
                    val count = candidates.count { moved(it, signed) }
                    if (count > matches) {
                        matches = count
                        lines = signed
                    }
                }
            }
            // 刚露出来的那几行本来就对不上。
            if (matches < MIN_MATCHES || matches * 2 < candidates.size - abs(lines)) return null
            var first = candidates.first { moved(it, lines) }
            var last = candidates.last { moved(it, lines) }
            // 紧挨着的空行也算进来，再加上刚露出来的行。
            while (first > 0 && moved(first - 1, lines)) first--
            while (last < to.lastIndex && moved(last + 1, lines)) last++
            return Shift(minOf(first, first - lines)..maxOf(last, last - lines), lines)
        }

        private const val BLANK = 0

        /** 两行画出来一样时相同；空行是 [BLANK]。 */
        private fun key(row: Array<ScreenCell>): Int = if (row.all(::isBlank)) BLANK else row.contentHashCode()

        private fun isBlank(cell: ScreenCell): Boolean =
            (cell.text.isEmpty() || cell.text == " ") && cell.background == null &&
                cell.underline == UnderlineStyle.None && CellAttributes.inverse !in cell.attributes
    }
}
