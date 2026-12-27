package dev.runode.mobile.terminal

import kotlin.math.abs
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import org.junit.Test

/** 程序一次挪好几行时，哪一块跟着滑、滑到哪了。 */
class ScrollGlideTests {
    private fun row(text: String): Array<ScreenCell> =
        Array(12) { ScreenCell.blank.copy(text = text.getOrNull(it)?.toString().orEmpty()) }

    /** 顶上一行标题，中间十行内容（从第 [first] 行起，每第四行是空行），底下是分隔线、输入框和状态。 */
    private fun screen(first: Int, status: String = "ready"): Array<Array<ScreenCell>> {
        val content = (first until first + 10).map { if (it % 4 == 0) "" else "line $it" }
        return (listOf("title") + content + listOf("------", "> ", status)).map(::row).toTypedArray()
    }

    private fun text(cells: Array<ScreenCell>?): String? = cells?.let(ScreenFrame::text)

    /** 时刻 [now] 时，屏幕第 [y] 行的位置上画的是哪一行（错开整行时）。 */
    private fun shown(glide: ScrollGlide, screen: Array<Array<ScreenCell>>, y: Int, now: Long): String? {
        val row = y - Math.round(glide.offset(now)).toInt()
        return text(if (row in glide.rows) screen[row] else glide.trail[row])
    }

    @Test
    fun scrollingUpSlidesTheContentDownFromWhereItWas() {
        val old = screen(101)
        val new = screen(98)
        val glide = assertNotNull(ScrollGlide.next(null, old, new, now = 1_000))
        assertEquals(1..10, glide.rows)
        assertEquals(-3.0, glide.offset(1_000))
        for (y in glide.rows) assertEquals(text(old[y]), shown(glide, new, y, now = 1_000))
        assertEquals(-1.5, glide.offset(1_000 + ScrollGlide.DURATION_MS / 2))
        assertTrue(glide.isOver(1_000 + ScrollGlide.DURATION_MS))
    }

    @Test
    fun scrollingDownSlidesTheContentUpFromWhereItWas() {
        val old = screen(101)
        val new = screen(105, status = "busy")
        val glide = assertNotNull(ScrollGlide.next(null, old, new, now = 0))
        assertEquals(1..10, glide.rows)
        assertEquals(4.0, glide.offset(0))
        for (y in glide.rows) assertEquals(text(old[y]), shown(glide, new, y, now = 0))
    }

    /** 盖在内容最后一行上的按钮（「跳到底部」）底下的字变了，它自己不跟着滑。 */
    @Test
    fun aButtonOverTheLastRowStaysPut() {
        fun covered(first: Int) = screen(first).also { it[10] = row("${first % 10} to bottom") }
        assertEquals(1..9, assertNotNull(ScrollGlide.next(null, covered(101), covered(103), now = 0)).rows)
        assertEquals(1..9, assertNotNull(ScrollGlide.next(null, covered(103), covered(101), now = 0)).rows)
    }

    /** 每 60 毫秒来一批：没滑完的并进下一批，画面不往回跳，滑的速度稳在每批的行数上。 */
    @Test
    fun steadyBatchesSlideAtASteadySpeed() {
        var glide: ScrollGlide? = null
        var first = 1_000
        var position = first.toDouble()
        val speeds = mutableListOf<Double>()
        for (batch in 0 until 12) {
            val now = batch * 60L
            glide = assertNotNull(ScrollGlide.next(glide, screen(first), screen(first + 3), now))
            first += 3
            assertTrue(abs(first - glide.offset(now) - position) < 0.001, "第 $batch 批接不上")
            position = first - glide.offset(now + 60)
            speeds += position - (first - glide.offset(now))
        }
        for (speed in speeds.drop(6)) assertEquals(3.0, speed, 0.05)
    }

    /** 滑到一半折回：从现在画着的位置接着滑。 */
    @Test
    fun turningBackContinuesFromWhereItIs() {
        val down = assertNotNull(ScrollGlide.next(null, screen(101), screen(105), now = 0))
        val back = assertNotNull(ScrollGlide.next(down, screen(105), screen(102), now = 45))
        assertEquals(105 - down.offset(45), 102 - back.offset(45), 0.001)
    }

    /** 状态行变了不打断正在滑的；内容整个换掉时马上停。 */
    @Test
    fun onlyABigChangeStopsTheSlide() {
        val glide = assertNotNull(ScrollGlide.next(null, screen(101), screen(104), now = 0))
        assertEquals(glide, ScrollGlide.next(glide, screen(104), screen(104, status = "busy"), now = 30))
        assertNull(ScrollGlide.next(glide, screen(104), screen(500), now = 30))
    }

    @Test
    fun screensThatDidNotMoveDoNotSlide() {
        assertNull(ScrollGlide.next(null, screen(101), screen(101, status = "busy"), now = 0))
        assertNull(ScrollGlide.next(null, screen(101), screen(500), now = 0))
        assertNull(ScrollGlide.next(null, screen(101), screen(102).copyOf(8).requireNoNulls(), now = 0))
    }
}
