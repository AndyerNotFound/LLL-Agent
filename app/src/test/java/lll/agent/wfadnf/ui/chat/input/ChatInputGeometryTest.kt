package lll.agent.wfadnf.ui.chat.input

import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 几何推导的回归测试。
 *
 * 这里的断言不看「写的是不是这个数」，而看「这个数是不是由那几条设定推出来的」。
 * 改 [ChatInputGeometry.Scale] 或圆角、内边距时，这些用例仍然成立，
 * 但任何一处脱离推导、写死数字的地方都会被它们抓出来。
 */
class ChatInputGeometryTest {

    private val scale = ChatInputGeometry.Scale

    @Test
    fun `collapsed card height equals corner diameter`() {
        // 圆角直径，同时等于「内边距 × 2 + 按钮」
        assertEquals(
            (ChatInputGeometry.CardRadius * 2).value,
            ChatInputGeometry.CollapsedCardHeight.value,
            0.01f,
        )
        assertEquals(
            ChatInputGeometry.CollapsedCardHeight.value,
            (ChatInputGeometry.CardEdgePadding * 2 + ChatInputGeometry.ButtonSize).value,
            0.01f,
        )
    }

    @Test
    fun `button size follows concentric circle rule`() {
        assertEquals(
            (ChatInputGeometry.CardRadius - ChatInputGeometry.CardEdgePadding).value,
            ChatInputGeometry.ButtonOuterRadius.value,
            0.01f,
        )
        assertEquals(
            (ChatInputGeometry.ButtonOuterRadius * 2).value,
            ChatInputGeometry.ButtonSize.value,
            0.01f,
        )
    }

    @Test
    fun `design tokens scale down but keep proportions`() {
        // 32dp / 8dp / 48dp 是 100% 基准，实际值按 Scale 缩
        assertEquals((32.dp * scale).value, ChatInputGeometry.CardRadius.value, 0.01f)
        assertEquals((8.dp * scale).value, ChatInputGeometry.CardEdgePadding.value, 0.01f)
        assertEquals((48.dp * scale).value, ChatInputGeometry.ButtonSize.value, 0.01f)
    }

    @Test
    fun `screen insets do not scale`() {
        // 屏幕边距是版面骨架，不跟着组件缩
        assertEquals(32.dp, ChatInputGeometry.CollapsedScreenInset)
        assertEquals(8.dp, ChatInputGeometry.ExpandedScreenInset)
        assertEquals(8.dp, ChatInputGeometry.FullscreenScreenInset)
    }

    @Test
    fun `expanded card max height is chrome plus field`() {
        assertEquals(
            (ChatInputGeometry.ExpandedChromeHeight + ChatInputGeometry.FieldMaxHeight).value,
            ChatInputGeometry.ExpandedCardMaxHeight.value,
            0.01f,
        )
        assertEquals(
            (ChatInputGeometry.FieldExpandedTop +
                ChatInputGeometry.FieldExpandedBottomTotal).value,
            ChatInputGeometry.ExpandedChromeHeight.value,
            0.01f,
        )
    }

    @Test
    fun `expanded field end reserves the fullscreen button`() {
        assertEquals(
            (ChatInputGeometry.CardEdgePadding + ChatInputGeometry.ButtonSize +
                ChatInputGeometry.FieldExpandedEnd).value,
            ChatInputGeometry.FieldExpandedEndTotal.value,
            0.01f,
        )
    }

    @Test
    fun `drawer tab height fits both lines`() {
        assertEquals(
            ChatInputGeometry.DrawerTabHeight.value,
            (ChatInputGeometry.DrawerTabTitleTop +
                ChatInputGeometry.DrawerTabTitleHeight +
                ChatInputGeometry.DrawerTabSubtitleGap +
                ChatInputGeometry.DrawerTabSubtitleHeight +
                ChatInputGeometry.DrawerTabTitleTop).value,
            0.01f,
        )
    }

    @Test
    fun `drawer tab radius is concentric with the card`() {
        assertEquals(
            (ChatInputGeometry.CardRadius - ChatInputGeometry.DrawerPadding).value,
            ChatInputGeometry.DrawerTabRadius.value,
            0.01f,
        )
    }

    @Test
    fun `edit drawer reveal is header plus gaps`() {
        assertEquals(
            (ChatInputGeometry.EditHeaderInset + ChatInputGeometry.EditHeaderHeight +
                ChatInputGeometry.EditHeaderGapToCard).value,
            ChatInputGeometry.EditDrawerReveal.value,
            0.01f,
        )
    }

    @Test
    fun `warning row height wraps the text with padding`() {
        assertEquals(
            (ChatInputGeometry.WarningTextHeight + ChatInputGeometry.WarningPadding * 2).value,
            ChatInputGeometry.WarningRowHeight.value,
            0.01f,
        )
    }

    @Test
    fun `aux area keeps its original size`() {
        // 附属区（预警条 / 队列卡片 / FAB）不跟随输入栏缩放
        assertEquals(8.dp, ChatInputGeometry.QueueCardRadius)
        assertEquals(8.dp, ChatInputGeometry.QueueCardPadding)
        assertEquals(4.dp, ChatInputGeometry.WarningTrackThickness)
        assertEquals(8.dp, ChatInputGeometry.WarningGapToCard)
        assertEquals(8.dp, ChatInputGeometry.QueueCardGapToFab)
        assertEquals(12.dp, ChatInputGeometry.FabRadius)
        assertEquals(48.dp, MoreToolsFabSize.Small.size)
        assertEquals(60.dp, MoreToolsFabSize.Medium.size)
        assertEquals(72.dp, MoreToolsFabSize.Big.size)
        assertEquals(384.dp, ChatInputGeometry.FloatingCardMaxHeight)
    }

    @Test
    fun `model chip text keeps an 8dp right inset`() {
        assertEquals((8.dp * scale).value, ChatInputGeometry.ModelChipTextEndInset.value, 0.01f)
    }

    @Test
    fun `concentric radius never goes negative`() {
        assertEquals(0.dp, concentricInnerRadius(4.dp, 8.dp))
    }

    @Test
    fun `fab presets keep the specified icon sizes`() {
        assertEquals(24.dp, MoreToolsFabSize.Small.iconSize)
        assertEquals(32.dp, MoreToolsFabSize.Medium.iconSize)
        assertEquals(48.dp, MoreToolsFabSize.Big.iconSize)
        // 图标始终小于容器，留得出边距
        MoreToolsFabSize.entries.forEach { preset ->
            assertTrue(preset.iconSize < preset.size)
        }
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
        assertEquals(1f, outerEdgeFactors(emptyList(), listOf(0f, 0f)).second, 0.001f)
        assertEquals(0f, outerEdgeFactors(emptyList(), listOf(1f, 1f)).second, 0.001f)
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
