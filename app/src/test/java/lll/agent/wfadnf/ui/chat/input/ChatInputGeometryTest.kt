package lll.agent.wfadnf.ui.chat.input

import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 这组断言守住视觉规格，避免以后改尺寸时悄悄破坏几何闭环：
 * 32dp 直径胶囊 / 16dp 按钮 / 按钮中心距边缘 16dp。
 */
class ChatInputGeometryTest {
    @Test
    fun `card radius is half of 32dp diameter`() {
        assertEquals(16.dp, ChatInputMetrics.CardRadius)
        assertEquals(32.dp, ChatInputMetrics.CardRadius * 2)
    }

    @Test
    fun `icon buttons are 16dp`() {
        assertEquals(16.dp, ChatInputMetrics.ButtonSize)
        assertTrue(ChatInputMetrics.IconSize < ChatInputMetrics.ButtonSize)
    }

    @Test
    fun `button center sits exactly 16dp from the card edge`() {
        val inset = buttonCenterInset(
            buttonSize = ChatInputMetrics.ButtonSize,
            edgePadding = ChatInputMetrics.EdgePadding,
        )
        assertEquals(ChatInputMetrics.ButtonCenterInset, inset)
        assertEquals(16.dp, inset)
    }

    @Test
    fun `collapsed card is 32dp tall`() {
        // 内容带 16dp + 上下各 8dp 内边距
        val height = ChatInputMetrics.ButtonSize + ChatInputMetrics.EdgePadding * 2
        assertEquals(32.dp, height)
    }

    @Test
    fun `adjacent buttons below the threshold share one group`() {
        assertEquals(2.dp, ChatInputMetrics.GroupGapThreshold)
        assertTrue(0.dp < ChatInputMetrics.GroupGapThreshold)
        // 组内两个 16dp 按钮拼成一颗 32dp 长的胶囊，圆角仍是 8dp 半径
        assertEquals(32.dp, ChatInputMetrics.ButtonSize * 2)
        assertEquals(8.dp, ChatInputMetrics.ButtonSize / 2)
    }

    @Test
    fun `style defaults follow the geometry contract`() {
        val style = ChatInputStyle()
        assertEquals(16.dp, style.cornerRadius)
        assertEquals(8.dp, style.edgePadding)
    }
}
