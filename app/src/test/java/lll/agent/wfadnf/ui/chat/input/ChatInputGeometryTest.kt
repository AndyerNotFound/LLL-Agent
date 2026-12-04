package lll.agent.wfadnf.ui.chat.input

import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 几何的性质测试。
 *
 * 这里刻意**不抄定义式**：像 `assertEquals(FieldExpandedTop + FieldExpandedBottomTotal,
 * ExpandedChromeHeight)` 这样的断言，就是那个常量的定义本身，
 * 改定义的人会在同一个 commit 里把断言一起改掉，等于什么也锁不住。
 *
 * 所以这里只断言那些「换一种写法也必须成立」的性质：
 * 同心圆比例、触控目标、区块之间不重叠、时间刻度的先后顺序。
 */
class ChatInputGeometryTest {

    // ── 同心圆 ────────────────────────────────────────────────────

    @Test
    fun `button and padding add up to the collapsed card height`() {
        assertEquals(
            ChatInputGeometry.CollapsedCardHeight.value,
            (ChatInputGeometry.ButtonSize + ChatInputGeometry.CardEdgePadding * 2).value,
            0.01f,
        )
    }

    @Test
    fun `collapsed card is one corner diameter tall`() {
        assertEquals(
            (ChatInputGeometry.CardRadius * 2).value,
            ChatInputGeometry.CollapsedCardHeight.value,
            0.01f,
        )
    }

    @Test
    fun `button outer corner is concentric with the card`() {
        assertEquals(
            (ChatInputGeometry.CardRadius - ChatInputGeometry.CardEdgePadding).value,
            ChatInputGeometry.ButtonOuterRadius.value,
            0.01f,
        )
        // 同心圆推出来的边长必须是直径，不是半径
        assertEquals(
            ChatInputGeometry.ButtonSize.value,
            (ChatInputGeometry.ButtonOuterRadius * 2).value,
            0.01f,
        )
    }

    // ── 触控目标 ──────────────────────────────────────────────────

    @Test
    fun `primary button keeps the compact touch target`() {
        // 紧凑档：按钮的视觉与命中区同为 40dp（M3 small FAB / chip 那一档），
        // 故意比 48dp 触控下限小一档，命中区不额外撑大。
        assertTrue(ChatInputGeometry.ButtonSize >= 40.dp)
    }

    @Test
    fun `queue action buttons meet the material touch target`() {
        assertTrue(ChatInputGeometry.QueueActionSize >= 48.dp)
        // 图标必须比按钮小，才留得出边距
        assertTrue(ChatInputGeometry.QueueActionIconSize < ChatInputGeometry.QueueActionSize)
    }

    @Test
    fun `every fab preset is a legal material fab size`() {
        MoreToolsFabSize.entries.forEach { preset ->
            assertTrue("$preset 小于 40dp", preset.size >= 40.dp)
            assertTrue("$preset 的图标不小于容器", preset.iconSize < preset.size)
            assertTrue("$preset 的圆角超过半边长", preset.radius <= preset.size / 2)
        }
    }

    // ── 不重叠 ────────────────────────────────────────────────────

    @Test
    fun `expanded field leaves the button band on the right`() {
        // 按钮行横跨整张卡片宽度，右侧必须整段让出来
        assertTrue(
            ChatInputGeometry.FieldExpandedEndTotal >= ChatInputGeometry.ButtonSize,
        )
    }

    @Test
    fun `expanded field leaves the button band at the bottom`() {
        assertTrue(
            ChatInputGeometry.FieldExpandedBottomTotal >= ChatInputGeometry.ButtonSize,
        )
    }

    @Test
    fun `expanded chrome keeps the field inside the card`() {
        // 展开态最小卡片高度 = chrome + 一行输入框，必须不低于收起态，
        // 否则展开反而会「变矮」
        assertTrue(
            ChatInputGeometry.ExpandedChromeHeight + ChatInputGeometry.FieldMinHeight >=
                ChatInputGeometry.CollapsedCardHeight,
        )
        // 展开态的 chrome 比收起态整张卡片还高：按钮带从一行变成两行
        assertTrue(
            ChatInputGeometry.ExpandedChromeHeight > ChatInputGeometry.CollapsedCardHeight,
        )
    }

    @Test
    fun `warning row can hold the text plus its padding`() {
        assertTrue(ChatInputGeometry.WarningRowHeight > ChatInputGeometry.WarningTextHeight)
        assertTrue(ChatInputGeometry.WarningTrackThickness <= ChatInputGeometry.WarningRowHeight)
    }

    // ── 抽屉 ──────────────────────────────────────────────────────

    @Test
    fun `drawer tab fits inside the card`() {
        assertTrue(ChatInputGeometry.DrawerTabRadius <= ChatInputGeometry.CardRadius)
        assertTrue(ChatInputGeometry.DrawerTabHeight > 0.dp)
        // 选项卡高度要装得下两行文字加两段上边距
        assertTrue(
            ChatInputGeometry.DrawerTabHeight >
                ChatInputGeometry.DrawerTabTitleHeight + ChatInputGeometry.DrawerTabSubtitleHeight,
        )
    }

    // ── 文字 ──────────────────────────────────────────────────────

    @Test
    fun `each text height equals its line height at font scale one`() {
        // *Height 是 fontScale = 1 的行高假设：dp 值与 sp 行高必须一致，
        // 否则布局按一个数推导、文字按另一个数排版，行会互相压
        assertEquals(
            ChatInputGeometry.DrawerTabTitleLineHeight.value,
            ChatInputGeometry.DrawerTabTitleHeight.value,
            0.01f,
        )
        assertEquals(
            ChatInputGeometry.DrawerTabSubtitleLineHeight.value,
            ChatInputGeometry.DrawerTabSubtitleHeight.value,
            0.01f,
        )
        assertEquals(
            ChatInputGeometry.EditHeaderLineHeight.value,
            ChatInputGeometry.EditHeaderHeight.value,
            0.01f,
        )
        assertEquals(
            ChatInputGeometry.WarningTextLineHeight.value,
            ChatInputGeometry.WarningTextHeight.value,
            0.01f,
        )
        assertEquals(
            ChatInputGeometry.QueueCardTitleLineHeight.value,
            ChatInputGeometry.QueueCardTitleHeight.value,
            0.01f,
        )
    }

    @Test
    fun `field text keeps a comfortable line height`() {
        // 行高必须大于字号，否则多行会挤在一起
        assertTrue(
            ChatInputGeometry.FieldLineHeight.value > ChatInputGeometry.FieldTextSize.value,
        )
        // 一行文字还得装得进最小高度里
        assertTrue(
            ChatInputGeometry.FieldLineHeight.value <= ChatInputGeometry.FieldMinHeight.value,
        )
    }

    @Test
    fun `title text is larger than subtitle text`() {
        assertTrue(ChatInputGeometry.DrawerTabTitleSize > ChatInputGeometry.DrawerTabSubtitleSize)
    }

    // ── 时间刻度 ──────────────────────────────────────────────────

    @Test
    fun `time scale stays ordered from press to container`() {
        // 只断言顺序：具体毫秒数属于调参，不锁
        assertTrue(ChatInputTime.PRESS < ChatInputTime.MORPH)
        // MORPH 与 COLOR 同档是有意的：M3 里按钮级形变与颜色过渡共用 medium2
        assertTrue(ChatInputTime.MORPH <= ChatInputTime.COLOR)
        assertTrue(ChatInputTime.COLOR < ChatInputTime.CONTAINER)
        // 容器变换进场 long2 比退场 medium4 长一档；
        // 退场仍必须慢于按钮级过渡，否则收起时会出现「按钮先落、容器后落」
        assertTrue(ChatInputTime.CONTAINER_EXIT < ChatInputTime.CONTAINER)
        assertTrue(ChatInputTime.CONTAINER_EXIT > ChatInputTime.COLOR)
    }

    // ── 槽位分配 ──────────────────────────────────────────────────

    @Test
    fun `slot assignment keeps ends rounded`() {
        assertEquals(ButtonSlot.SINGLE, slotForIndex(0, 1))
        assertEquals(ButtonSlot.START, slotForIndex(0, 3))
        assertEquals(ButtonSlot.MIDDLE, slotForIndex(1, 3))
        assertEquals(ButtonSlot.END, slotForIndex(2, 3))
    }

    @Test
    fun `empty group falls back to the single slot`() {
        assertEquals(ButtonSlot.SINGLE, slotForIndex(0, 0))
        assertEquals(ButtonSlot.SINGLE, slotForIndex(3, 0))
    }

    @Test
    fun `negative index still lands on the start slot`() {
        assertEquals(ButtonSlot.START, slotForIndex(-1, 3))
        assertEquals(ButtonSlot.START, slotForIndex(-5, 2))
    }

    @Test
    fun `index past the group still lands on the end slot`() {
        assertEquals(ButtonSlot.END, slotForIndex(3, 3))
        assertEquals(ButtonSlot.END, slotForIndex(99, 4))
    }

    // ── 外缘系数 ──────────────────────────────────────────────────

    @Test
    fun `outer edge factors stay open when nobody is visible`() {
        assertEquals(1f, outerEdgeFactors(emptyList(), emptyList()).first, 0.001f)
        assertEquals(1f, outerEdgeFactors(emptyList(), emptyList()).second, 0.001f)
    }

    @Test
    fun `one fully revealed neighbour squares off that edge`() {
        // 生产代码里每个非首颗按钮都会走 before 非空的这条路
        assertEquals(0f, outerEdgeFactors(listOf(1f), emptyList()).first, 0.001f)
        assertEquals(0f, outerEdgeFactors(listOf(0.4f, 1f), emptyList()).first, 0.001f)
        // 另一端不受影响
        assertEquals(1f, outerEdgeFactors(listOf(1f), emptyList()).second, 0.001f)
    }

    @Test
    fun `partially revealed neighbours interpolate instead of switching`() {
        val half = outerEdgeFactors(listOf(0.5f), emptyList()).first
        assertTrue("半程应当介于 0 和 1 之间，实际 $half", half > 0f && half < 1f)
        // 两颗各走一半，比一颗走一半更接近直角
        val two = outerEdgeFactors(listOf(0.5f, 0.5f), emptyList()).first
        assertTrue("两颗应当更小，实际 $two", two < half)
    }

    @Test
    fun `out of range progress is clamped`() {
        // 1.5f 视为完全显现，-0.5f 视为完全隐藏
        assertEquals(0f, outerEdgeFactors(listOf(1.5f), emptyList()).first, 0.001f)
        assertEquals(1f, outerEdgeFactors(listOf(-0.5f), emptyList()).first, 0.001f)
    }

    @Test
    fun `before and after are evaluated independently`() {
        val (start, end) = outerEdgeFactors(listOf(1f), listOf(0.5f))
        assertEquals(0f, start, 0.001f)
        assertEquals(0.5f, end, 0.001f)
    }
}
