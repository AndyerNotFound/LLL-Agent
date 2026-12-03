package lll.agent.wfadnf.ui.chat.input

import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 几何推导的回归测试。
 *
 * 这里的断言不看「写的是不是这个数」，而看「这个数是不是由那三条原始设定推出来的」。
 * 改圆角或内边距时，这些用例会跟着一起红，逼着把下游数字重新推一遍，
 * 而不是留下一个和圆角不再同心的按钮。
 */
class ChatInputGeometryTest {

    @Test
    fun `collapsed card height equals corner diameter`() {
        // 32 × 2 = 64，同时等于 8 + 48 + 8
        assertEquals(64.dp, ChatInputGeometry.CollapsedCardHeight)
        assertEquals(
            ChatInputGeometry.CollapsedCardHeight,
            ChatInputGeometry.CardEdgePadding * 2 + ChatInputGeometry.ButtonSize,
        )
    }

    @Test
    fun `button size follows concentric circle rule`() {
        // 外半径 32 − 内边距 8 = 24，直径即 48
        assertEquals(
            ChatInputGeometry.CardRadius - ChatInputGeometry.CardEdgePadding,
            ChatInputGeometry.ButtonOuterRadius,
        )
        assertEquals(ChatInputGeometry.ButtonOuterRadius * 2, ChatInputGeometry.ButtonSize)
        assertEquals(48.dp, ChatInputGeometry.ButtonSize)
    }

    @Test
    fun `collapsed card insets are 24dp`() {
        assertEquals(24.dp, ChatInputGeometry.CollapsedScreenInset)
    }

    @Test
    fun `expanded card insets shrink to 8dp`() {
        assertEquals(8.dp, ChatInputGeometry.ExpandedScreenInset)
    }

    @Test
    fun `expanded card max height is chrome plus field`() {
        // 12 + 12 + 48 + 8 = 80 的 chrome，加上 128 的输入框 = 208
        assertEquals(80.dp, ChatInputGeometry.ExpandedChromeHeight)
        assertEquals(208.dp, ChatInputGeometry.ExpandedCardMaxHeight)
        assertEquals(
            ChatInputGeometry.ExpandedChromeHeight + ChatInputGeometry.FieldMaxHeight,
            ChatInputGeometry.ExpandedCardMaxHeight,
        )
    }

    @Test
    fun `expanded field end reserves the fullscreen button`() {
        // 8 内边距 + 48 按钮 + 8 间距 = 64
        assertEquals(64.dp, ChatInputGeometry.FieldExpandedEndTotal)
    }

    @Test
    fun `drawer tab height fits both lines`() {
        // 16 + 16 + 4 + 12 + 16 = 64
        assertEquals(
            ChatInputGeometry.DrawerTabHeight,
            ChatInputGeometry.DrawerTabTitleTop +
                ChatInputGeometry.DrawerTabTitleHeight +
                ChatInputGeometry.DrawerTabSubtitleGap +
                ChatInputGeometry.DrawerTabSubtitleHeight +
                ChatInputGeometry.DrawerTabTitleTop,
        )
        assertEquals(64.dp, ChatInputGeometry.DrawerTabHeight)
    }

    @Test
    fun `drawer tab radius is concentric with the card`() {
        assertEquals(
            ChatInputGeometry.CardRadius - ChatInputGeometry.DrawerPadding,
            ChatInputGeometry.DrawerTabRadius,
        )
        assertEquals(24.dp, ChatInputGeometry.DrawerTabRadius)
    }

    @Test
    fun `edit drawer reveal is header plus gaps`() {
        // 16 + 16 + 16 = 48
        assertEquals(48.dp, ChatInputGeometry.EditDrawerReveal)
    }

    @Test
    fun `warning row height wraps the text with padding`() {
        assertEquals(
            ChatInputGeometry.WarningTextHeight + ChatInputGeometry.WarningPadding * 2,
            ChatInputGeometry.WarningRowHeight,
        )
        assertEquals(20.dp, ChatInputGeometry.WarningRowHeight)
    }

    @Test
    fun `concentric radius never goes negative`() {
        assertEquals(0.dp, concentricInnerRadius(4.dp, 8.dp))
    }

    @Test
    fun `fab presets scale icon with container`() {
        assertEquals(48.dp, MoreToolsFabSize.Small.size)
        assertEquals(60.dp, MoreToolsFabSize.Medium.size)
        assertEquals(72.dp, MoreToolsFabSize.Big.size)
        assertEquals(24.dp, MoreToolsFabSize.Small.iconSize)
        assertEquals(32.dp, MoreToolsFabSize.Medium.iconSize)
        assertEquals(48.dp, MoreToolsFabSize.Big.iconSize)
        // 圆角恒为 12dp，不随尺寸变
        assertEquals(12.dp, ChatInputGeometry.FabRadius)
    }

    @Test
    fun `slot assignment keeps ends rounded`() {
        assertEquals(ButtonSlot.SINGLE, slotForIndex(0, 1))
        assertEquals(ButtonSlot.START, slotForIndex(0, 3))
        assertEquals(ButtonSlot.MIDDLE, slotForIndex(1, 3))
        assertEquals(ButtonSlot.END, slotForIndex(2, 3))
    }

    @Test
    fun `outer edge factors interpolate instead of switching`() {
        // 右侧全部收起 → 这一端成为组的外缘
        assertEquals(1f, outerEdgeFactors(emptyList(), listOf(0f, 0f)).second, 0.001f)
        // 右侧还有可见按钮 → 这一端不是外缘
        assertEquals(0f, outerEdgeFactors(emptyList(), listOf(1f, 1f)).second, 0.001f)
        // 半途：系数在 0 和 1 之间，圆角因此是插值出来的
        val mid = outerEdgeFactors(emptyList(), listOf(0.5f)).second
        assertTrue(mid > 0f && mid < 1f)
    }

    @Test
    fun `time scale stays in six steps`() {
        assertEquals(90, ChatInputTime.PRESS)
        assertEquals(160, ChatInputTime.MORPH)
        assertEquals(240, ChatInputTime.COLOR)
        assertEquals(384, ChatInputTime.CONTAINER)
        assertEquals(512, ChatInputTime.FULLSCREEN)
        assertTrue(ChatInputTime.WAVE_PERIOD > ChatInputTime.FULLSCREEN)
    }
}
