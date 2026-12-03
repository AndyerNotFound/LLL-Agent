package lll.agent.wfadnf.ui.chat.input

import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** 行为判定与尺寸推导的纯逻辑测试，不依赖 Compose 运行时。 */
class ChatInputBehaviorTest {

    // ── 发送位 ────────────────────────────────────────────────────

    @Test
    fun `send is hidden when idle and empty`() {
        val state = InputActionState()
        assertFalse(state.sendVisible)
        assertEquals(SendVisual.Hidden, sendVisualFor(state))
    }

    @Test
    fun `send becomes ready as soon as there is content`() {
        val state = InputActionState(hasContent = true)
        assertTrue(state.sendVisible)
        assertEquals(SendVisual.Ready, sendVisualFor(state))
    }

    @Test
    fun `running alone shows the stop affordance`() {
        val state = InputActionState(running = true)
        assertTrue(state.sendVisible)
        assertEquals(SendVisual.Stop, sendVisualFor(state))
    }

    @Test
    fun `content while running is still a stop`() {
        // 你给的规则：会话在跑，就显示中止，哪怕输入框里有内容
        val state = InputActionState(hasContent = true, running = true)
        assertEquals(SendVisual.Stop, sendVisualFor(state))
    }

    // ── 录音与插话 ────────────────────────────────────────────────

    @Test
    fun `record slot only exists once ASR is configured`() {
        assertFalse(InputActionState().recordVisible)
        assertTrue(InputActionState(asrConfigured = true).recordVisible)
    }

    @Test
    fun `interject needs running plus content`() {
        assertFalse(InputActionState(running = true).interjectVisible)
        assertFalse(InputActionState(hasContent = true).interjectVisible)
        assertTrue(InputActionState(running = true, hasContent = true).interjectVisible)
    }

    @Test
    fun `queued messages keep interject visible and toggled`() {
        val state = InputActionState(queuedCount = 2)
        assertTrue(state.interjectVisible)
        assertTrue(state.interjectToggled)
    }

    @Test
    fun `queued toggle overrides the plain running state`() {
        val state = InputActionState(running = true, hasContent = true, queuedCount = 1)
        assertTrue(state.interjectVisible)
        assertTrue(state.interjectToggled)
    }

    // ── 右组宽度 ──────────────────────────────────────────────────

    @Test
    fun `collapsed right group is a single button`() {
        val reveal = rightGroupRevealFor(InputActionState())
        assertEquals(48.dp, rightGroupWidth(reveal))
    }

    @Test
    fun `each extra visible button adds 48 plus a 2dp gap`() {
        val reveal = rightGroupRevealFor(
            InputActionState(hasContent = true, asrConfigured = true),
        )
        // 快捷消息 48 + 间隔 2 + 录音 48 + 间隔 2 + 发送 48
        assertEquals(148.dp, rightGroupWidth(reveal))
    }

    @Test
    fun `all four buttons fit exactly`() {
        val reveal = rightGroupRevealFor(
            InputActionState(
                hasContent = true,
                running = true,
                asrConfigured = true,
                queuedCount = 1,
            ),
        )
        // 4 × 48 + 3 × 2
        assertEquals(198.dp, rightGroupWidth(reveal))
    }

    @Test
    fun `right group width shrinks continuously with reveal`() {
        val half = RightGroupReveal(interject = 0.5f, record = 0f, send = 1f)
        // 按钮：48 + 0.5×48 + 48；间隔：0.5 + 0 + 1 = 1.5 个 2dp
        assertEquals(48.dp + 24.dp + 48.dp + 3.dp, rightGroupWidth(half))
    }

    // ── 模型 chip ────────────────────────────────────────────────

    @Test
    fun `model chip stops 2dp before the right group`() {
        val cardWidth = 360.dp
        val rightWidth = 48.dp
        val chip = modelChipMaxWidth(cardWidth, rightWidth)
        // 卡片内宽 344，左侧「更多 + 2dp 间隔」= 50，再 2dp 间隔，右侧 48
        assertEquals(344.dp - 50.dp - 2.dp - 48.dp, chip)
    }

    @Test
    fun `model chip narrows as the right group grows`() {
        val cardWidth = 360.dp
        val narrow = modelChipMaxWidth(cardWidth, 48.dp)
        val wide = modelChipMaxWidth(cardWidth, 198.dp)
        assertTrue(wide < narrow)
    }

    @Test
    fun `model chip never collapses below one button`() {
        // 极窄屏幕：仍保底一颗按钮的宽度，不会算出负数
        assertEquals(48.dp, modelChipMaxWidth(120.dp, 198.dp))
    }

    // ── 卡片与抽屉高度 ────────────────────────────────────────────

    @Test
    fun `expanded card height clamps to the 208dp ceiling`() {
        // chrome 80 + 输入框 128 = 208，正好是上限
        assertEquals(208.dp, expandedCardHeight(128.dp))
        // 再高也不会超过上限
        assertEquals(ChatInputGeometry.ExpandedCardMaxHeight, expandedCardHeight(400.dp))
        // 空内容时是 chrome 本身，不再往下压
        assertEquals(ChatInputGeometry.ExpandedChromeHeight, expandedCardHeight(0.dp))
    }

    @Test
    fun `drawer reveals up to 512dp above the card`() {
        val cardHeight = 64.dp
        assertEquals(512.dp + cardHeight, drawerHeight(cardHeight, 800.dp))
        // 空间不够时按实际可用高度收
        assertEquals(200.dp + cardHeight, drawerHeight(cardHeight, 200.dp))
    }

    @Test
    fun `drawer top stops 8dp below the status bar`() {
        assertEquals(32.dp, drawerTopLimit(24.dp))
    }

    @Test
    fun `drawer tab text stops 16dp before the button edge`() {
        val cardWidth = 360.dp
        val noIcon = drawerTabTextMaxWidth(cardWidth, hasIcon = false)
        val withIcon = drawerTabTextMaxWidth(cardWidth, hasIcon = true)
        // 内宽 344，左内边距 8，右留 16
        assertEquals(344.dp - 8.dp - 16.dp, noIcon)
        // 有图标时再扣图标 24 与间距 8
        assertEquals(noIcon - 24.dp - 8.dp, withIcon)
    }

    @Test
    fun `queue card collapsed height matches the fab top`() {
        assertEquals(60.dp, queueCardCollapsedHeight(60.dp))
        assertEquals(384.dp, queueCardMaxHeight())
    }

    @Test
    fun `fullscreen card avoids the status bar`() {
        // 891 − 24 − 8 − 8
        assertEquals(851.dp, fullscreenCardHeight(891.dp, 24.dp))
    }

    // ── 文本回填 ──────────────────────────────────────────────────

    @Test
    fun `trigger symbol survives selection`() {
        assertEquals("帮我看 @src/Main.kt", insertTriggerSelection("帮我看 @src", "src/Main.kt"))
        assertEquals("/summarize", insertTriggerSelection("/su", "summarize"))
    }

    @Test
    fun `plain text gets the selection appended`() {
        assertEquals("前缀", insertTriggerSelection("", "前缀"))
    }

    @Test
    fun `trigger only fires on the word at the caret`() {
        assertEquals(MenuTrigger.FILE, menuTriggerFor("看一下 @src"))
        assertEquals(MenuTrigger.COMMAND, menuTriggerFor("/su"))
        // 符号不在词首时不触发
        assertEquals(null, menuTriggerFor("a@b"))
        // 已经有空白就说明词结束了
        assertEquals(null, menuTriggerFor("@src "))
    }

    @Test
    fun `quick message append keeps a newline boundary`() {
        assertEquals("a\nb", appendQuickMessage("a", "b"))
        assertEquals("a\nb", appendQuickMessage("a\n", "b"))
        assertEquals("b", appendQuickMessage("", "b"))
    }

    @Test
    fun `warning label defaults to percent`() {
        assertEquals("82%", warningPercentLabel(0.82f))
        assertEquals("100%", warningPercentLabel(1.4f))
        assertEquals("0%", warningPercentLabel(-1f))
    }
}
