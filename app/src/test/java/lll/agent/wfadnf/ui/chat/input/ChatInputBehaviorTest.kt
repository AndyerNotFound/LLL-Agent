package lll.agent.wfadnf.ui.chat.input

import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 行为判定与尺寸推导的纯逻辑测试，不依赖 Compose 运行时。
 *
 * 涉及具体 dp 的地方一律用常量推导，不写死数字：
 * 这样改 [ChatInputGeometry.Scale] 不会让用例变成噪音，
 * 而真正的推导错误仍然会被抓出来。
 */
class ChatInputBehaviorTest {

    private val btn = ChatInputGeometry.ButtonSize
    private val gap = ChatInputGeometry.ButtonGap
    private val edge = ChatInputGeometry.CardEdgePadding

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
        // 会话在跑就显示中止，哪怕输入框里有内容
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
        assertEquals(btn.value, rightGroupWidth(reveal).value, 0.01f)
    }

    @Test
    fun `each extra visible button adds one button plus a gap`() {
        val reveal = rightGroupRevealFor(
            InputActionState(hasContent = true, asrConfigured = true),
        )
        // 快捷消息 + 录音 + 发送，两个间隔
        assertEquals((btn * 3 + gap * 2).value, rightGroupWidth(reveal).value, 0.01f)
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
        assertEquals((btn * 4 + gap * 3).value, rightGroupWidth(reveal).value, 0.01f)
    }

    @Test
    fun `right group width shrinks continuously with reveal`() {
        val half = RightGroupReveal(interject = 0.5f, record = 0f, send = 1f)
        // 按钮：1 + 0.5 + 1；间隔：0.5 + 0 + 1
        assertEquals((btn * 2.5f + gap * 1.5f).value, rightGroupWidth(half).value, 0.01f)
    }

    // ── 模型 chip ────────────────────────────────────────────────

    @Test
    fun `model chip stops a gap before the right group`() {
        val cardWidth = 360.dp
        val rightWidth = btn
        val chip = modelChipMaxWidth(cardWidth, rightWidth)
        // 卡片内宽 − 左侧「更多 + 间隔」− 间隔 − 右组
        assertEquals(
            (cardWidth - edge * 2 - (btn + gap) - gap - rightWidth).value,
            chip.value,
            0.01f,
        )
    }

    @Test
    fun `model chip narrows as the right group grows`() {
        val cardWidth = 360.dp
        val narrow = modelChipMaxWidth(cardWidth, btn)
        val wide = modelChipMaxWidth(cardWidth, btn * 4 + gap * 3)
        assertTrue(wide < narrow)
    }

    @Test
    fun `model chip never collapses below one button`() {
        // 极窄屏幕：保底一颗按钮宽度，不会算出负数
        assertEquals(btn.value, modelChipMaxWidth(80.dp, btn * 4 + gap * 3).value, 0.01f)
    }

    // ── 卡片与抽屉高度 ────────────────────────────────────────────

    @Test
    fun `field max height stays below the status bar`() {
        // 891dp 屏幕、24dp 状态栏、无底部占用：卡片顶边要留在状态栏下 8dp
        val expected = (
            891.dp - 24.dp - ChatInputGeometry.StatusBarGap -
                ChatInputGeometry.ExpandedChromeHeight
            ).value
        assertEquals(
            expected,
            fieldMaxHeight(891.dp, 24.dp, 0.dp).value,
            0.01f,
        )
    }

    @Test
    fun `field max height shrinks when the ime occupies the bottom`() {
        // IME 占 300dp 时上限要再减掉它，否则卡片顶边会顶进状态栏
        val withoutIme = fieldMaxHeight(891.dp, 24.dp, 0.dp).value
        val withIme = fieldMaxHeight(891.dp, 24.dp, 300.dp).value
        assertEquals(300f, withoutIme - withIme, 0.01f)
    }

    @Test
    fun `expanded card height clamps to its ceiling`() {
        // 输入框给足时正好是上限
        assertEquals(
            ChatInputGeometry.ExpandedCardMaxHeight.value,
            expandedCardHeight(ChatInputGeometry.FieldMaxHeight).value,
            0.01f,
        )
        // 再高也不会超过上限（传一个明显超过上限的值）
        assertEquals(
            ChatInputGeometry.ExpandedCardMaxHeight.value,
            expandedCardHeight(ChatInputGeometry.FieldMaxHeight * 2).value,
            0.01f,
        )
        // 空内容时是 chrome 本身
        assertEquals(
            ChatInputGeometry.ExpandedChromeHeight.value,
            expandedCardHeight(0.dp).value,
            0.01f,
        )
    }

    @Test
    fun `drawer reveals up to its cap above the card`() {
        val cardHeight = ChatInputGeometry.CollapsedCardHeight
        assertEquals(
            (ChatInputGeometry.DrawerMaxReveal + cardHeight).value,
            drawerHeight(cardHeight, 2000.dp).value,
            0.01f,
        )
        // 空间不够时按实际可用高度收
        assertEquals((200.dp + cardHeight).value, drawerHeight(cardHeight, 200.dp).value, 0.01f)
    }

    @Test
    fun `drawer top stops below the status bar`() {
        assertEquals(
            (24.dp + ChatInputGeometry.StatusBarGap).value,
            drawerTopLimit(24.dp).value,
            0.01f,
        )
    }

    @Test
    fun `drawer tab text stops before the button edge`() {
        val cardWidth = 360.dp
        val noIcon = drawerTabTextMaxWidth(cardWidth, hasIcon = false)
        val withIcon = drawerTabTextMaxWidth(cardWidth, hasIcon = true)
        // 内宽扣掉左内边距与右侧留白
        val expectedNoIcon = cardWidth - ChatInputGeometry.DrawerPadding * 2 -
            ChatInputGeometry.DrawerPadding - ChatInputGeometry.DrawerTabTextEndInset
        // 有图标时再扣图标与它右侧的间距
        val expectedWithIcon = expectedNoIcon -
            ChatInputGeometry.DrawerTabIconSize - ChatInputGeometry.DrawerTabIconGap
        // Dp 是浮点值，算式顺序不同会差一点点，按 0.01dp 容差比
        assertEquals(expectedNoIcon.value, noIcon.value, 0.01f)
        assertEquals(expectedWithIcon.value, withIcon.value, 0.01f)
    }

    @Test
    fun `queue card collapsed height matches the fab top`() {
        assertEquals(60.dp, queueCardCollapsedHeight(60.dp))
        assertEquals(
            ChatInputGeometry.FloatingCardMaxHeight.value,
            queueCardMaxHeight().value,
            0.01f,
        )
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
        assertEquals(null, menuTriggerFor("a@b"))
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
