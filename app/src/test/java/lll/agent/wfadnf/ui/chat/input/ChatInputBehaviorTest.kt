package lll.agent.wfadnf.ui.chat.input

import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 行为判定与尺寸推导的纯逻辑测试，不依赖 Compose 运行时。
 *
 * 这里**不抄定义式**：`assertEquals(cardWidth - edge*2 - (btn+gap) - gap - rightWidth,
 * modelChipMaxWidth(...))` 这样的断言就是实现本身，改实现的人会在同一个 commit 里
 * 把断言一起改掉，等于什么也锁不住。
 *
 * 所以只断言「换一种写法也必须成立」的性质：不重叠、单调、夹取、光标之后的文本不变。
 */
class ChatInputBehaviorTest {

    private val btn = ChatInputGeometry.ButtonSize
    private val gap = ChatInputGeometry.ButtonGap
    private val edge = ChatInputGeometry.CardEdgePadding

    /** 0.01dp 容差比较：Dp 是浮点，算式顺序不同会差一点点。 */
    private fun assertDp(expected: Dp, actual: Dp, message: String = "") {
        assertEquals(message, expected.value.toDouble(), actual.value.toDouble(), 0.01)
    }

    private fun tv(text: String, caret: Int = text.length): TextFieldValue =
        TextFieldValue(text, TextRange(caret))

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
        assertDp(btn, rightGroupWidth(rightGroupRevealFor(InputActionState())))
    }

    @Test
    fun `right group never exceeds four buttons and three gaps`() {
        val widest = rightGroupWidth(
            rightGroupRevealFor(
                InputActionState(
                    hasContent = true,
                    running = true,
                    asrConfigured = true,
                    queuedCount = 1,
                ),
            ),
        )
        assertDp(btn * 4 + gap * 3, widest)
        // 全隐藏时也还留着一颗按钮：快捷消息永远在
        assertDp(btn, rightGroupWidth(RightGroupReveal(0f, 0f, 0f)))
    }

    @Test
    fun `out of range reveal is clamped instead of going negative`() {
        val extreme = rightGroupWidth(RightGroupReveal(interject = 9f, record = -9f, send = 1f))
        val clamped = rightGroupWidth(RightGroupReveal(interject = 1f, record = 0f, send = 1f))
        assertDp(clamped, extreme)
        // 负进度只当作隐藏，不会把宽度算到一颗按钮以下
        assertTrue(
            "负 reveal 让宽度掉到 ${rightGroupWidth(RightGroupReveal(-5f, -5f, -5f))}",
            rightGroupWidth(RightGroupReveal(-5f, -5f, -5f)) >= btn,
        )
    }

    @Test
    fun `nan reveal is treated as hidden`() {
        val nan = rightGroupWidth(RightGroupReveal(Float.NaN, Float.NaN, Float.NaN))
        assertDp(btn, nan)
    }

    @Test
    fun `right group width grows monotonically with reveal`() {
        var previous = rightGroupWidth(RightGroupReveal(0f, 0f, 0f))
        listOf(0.25f, 0.5f, 0.75f, 1f).forEach { step ->
            val current = rightGroupWidth(RightGroupReveal(step, step, step))
            assertTrue("$step 步反而变窄了：$previous → $current", current > previous)
            previous = current
        }
    }

    // ── 模型 chip ────────────────────────────────────────────────

    @Test
    fun `model chip never overlaps the right group`() {
        // 性质：chip 与左右两组加上它们的间隔必须一起装进卡片内宽，否则 chip 是 0
        val widths = listOf(80.dp, 120.dp, 240.dp, 320.dp, 360.dp, 411.dp, 600.dp)
        val reveals = listOf(
            RightGroupReveal(0f, 0f, 0f),
            RightGroupReveal(0f, 0f, 1f),
            RightGroupReveal(0.5f, 1f, 1f),
            RightGroupReveal(1f, 1f, 1f),
        )
        widths.forEach { cardWidth ->
            reveals.forEach { reveal ->
                val rightWidth = rightGroupWidth(reveal)
                val chip = modelChipMaxWidth(cardWidth, rightWidth)
                val inner = cardWidth - edge * 2
                val leftGroup = btn + gap + chip
                assertTrue(
                    "chip=$chip 越界：card=$cardWidth right=$rightWidth",
                    chip >= 0.dp,
                )
                if (chip > 0.dp) {
                    assertTrue(
                        "chip=$chip 压到右组：card=$cardWidth right=$rightWidth",
                        leftGroup + gap + rightWidth <= inner + 0.01.dp,
                    )
                }
            }
        }
    }

    @Test
    fun `narrow window hides the chip instead of overflowing`() {
        // 80dp 卡宽 + 4 颗按钮：可用宽度是负数，必须是 0dp（调用方据此隐藏 chip）
        assertDp(0.dp, modelChipMaxWidth(80.dp, btn * 4 + gap * 3))
    }

    @Test
    fun `model chip is either wide enough for one button or absent`() {
        // 没有「比一颗圆还窄」的中间态：要么给出可用宽度，要么 0（调用方隐藏 chip）
        listOf(80.dp, 100.dp, 160.dp, 200.dp, 280.dp, 313.dp, 360.dp).forEach { cardWidth ->
            val chip = modelChipMaxWidth(cardWidth, btn * 4 + gap * 3)
            assertTrue(
                "card=$cardWidth 给出了夹在 0 与一颗按钮之间的宽度 $chip",
                chip == 0.dp || chip >= btn,
            )
        }
    }

    @Test
    fun `chip stays a circle when the label would only be a sliver`() {
        // 放得下一颗圆、但展开后文字区不足 ModelChipMinLabelWidth：
        // 保持圆形，不展开成「两个 dp 文字 + 省略号」的一条缝。
        val rightWidth = btn * 4 + gap * 3
        val sliver = btn + ChatInputGeometry.ModelChipTextEndInset +
            ChatInputGeometry.ModelChipMinLabelWidth / 2
        val cardWidth = edge * 2 + (btn + gap) + gap + rightWidth + sliver
        assertDp(btn, modelChipMaxWidth(cardWidth, rightWidth))
        // 再宽出一个最小文字区，就正常展开
        val roomy = cardWidth + ChatInputGeometry.ModelChipMinLabelWidth
        assertTrue(
            "宽出最小文字区后仍然没展开：${modelChipMaxWidth(roomy, rightWidth)}",
            modelChipMaxWidth(roomy, rightWidth) > btn,
        )
    }

    @Test
    fun `model chip gives up only when a collapsed chip would overflow`() {
        // 边界性质：相邻两档卡宽里，前者的 chip 为 0 时后者必然放得下（宽度是连续的）
        val rightWidth = btn * 4 + gap * 3
        val widths = (240..340 step 10).map { it.dp }
        widths.zipWithNext { narrower, wider ->
            val a = modelChipMaxWidth(narrower, rightWidth)
            val b = modelChipMaxWidth(wider, rightWidth)
            assertTrue("卡宽 $narrower → $wider 时 chip 反而变窄：$a → $b", b >= a)
        }
    }

    @Test
    fun `model chip never widens as the right group grows`() {
        val cardWidth = 360.dp
        val narrow = modelChipMaxWidth(cardWidth, btn)
        val wide = modelChipMaxWidth(cardWidth, btn * 4 + gap * 3)
        assertTrue("右组变宽时 chip 反而变宽了", wide <= narrow)
        // 宽屏上右组只占一颗按钮时，chip 有空间可展开
        assertTrue(narrow > btn)
    }

    // ── 形态与卡片高度 ────────────────────────────────────────────

    @Test
    fun `collapsed chrome is the two edge paddings`() {
        assertDp(edge * 2, cardChrome(0f))
    }

    @Test
    fun `expanded chrome is the expanded chrome constant`() {
        assertDp(ChatInputGeometry.ExpandedChromeHeight, cardChrome(1f))
    }

    @Test
    fun `chrome grows monotonically with morph`() {
        var previous = cardChrome(0f)
        listOf(0.25f, 0.5f, 0.75f, 1f).forEach { morph ->
            val current = cardChrome(morph)
            assertTrue("morph=$morph 反而变矮了：$previous → $current", current >= previous)
            previous = current
        }
    }

    @Test
    fun `chrome clamps out of range morph`() {
        assertDp(cardChrome(0f), cardChrome(-3f))
        assertDp(cardChrome(1f), cardChrome(4f))
        assertDp(cardChrome(0f), cardChrome(Float.NaN))
    }

    @Test
    fun `card height is chrome plus the field`() {
        val field = 96.dp
        assertDp(cardChrome(0f) + field, cardHeight(0f, field))
        assertDp(cardChrome(1f) + field, cardHeight(1f, field))
        // 输入框长高 1dp，卡片就长高 1dp
        assertDp(
            1.dp,
            cardHeight(0.5f, field + 40.dp) - cardHeight(0.5f, field + 39.dp),
        )
    }

    @Test
    fun `card height never drops below the field it holds`() {
        listOf(0f, 0.5f, 1f).forEach { morph ->
            val field = ChatInputGeometry.FieldMinHeight
            assertTrue("morph=$morph 装不下输入框", cardHeight(morph, field) > field)
        }
    }

    @Test
    fun `field max height stays below the status bar`() {
        // 上限必须留出状态栏 + 安全距 + chrome，否则卡片顶边会顶进状态栏
        val limit = fieldMaxHeight(891.dp, 24.dp, 0.dp)
        assertTrue(
            "卡片顶边越界：$limit",
            limit + ChatInputGeometry.ExpandedChromeHeight <=
                891.dp - 24.dp - ChatInputGeometry.StatusBarGap,
        )
    }

    @Test
    fun `field max height shrinks one dp per dp of bottom occupancy`() {
        val withoutIme = fieldMaxHeight(891.dp, 24.dp, 0.dp).value.toDouble()
        val withIme = fieldMaxHeight(891.dp, 24.dp, 300.dp).value.toDouble()
        assertEquals(300.0, withoutIme - withIme, 0.01)
    }

    @Test
    fun `field max height keeps the minimum on a cramped screen`() {
        // 屏幕比 chrome 还矮时也不能给出负高度
        assertDp(ChatInputGeometry.FieldMinHeight, fieldMaxHeight(60.dp, 24.dp, 400.dp))
    }

    // ── 抽屉 ──────────────────────────────────────────────────────

    @Test
    fun `drawer top stops below the status bar`() {
        assertDp(24.dp + ChatInputGeometry.StatusBarGap, drawerTopLimit(24.dp))
    }

    @Test
    fun `available space above the card fills the rest of the screen`() {
        val card = 64.dp
        val available = drawerAvailableAboveCard(
            screenHeight = 891.dp,
            cardBottomFromScreen = 32.dp,
            cardHeight = card,
            ceiling = drawerTopLimit(24.dp),
        )
        // 卡片 + 可用空间正好铺满「屏幕减底部占用减顶边上限」
        assertDp(891.dp - 32.dp - drawerTopLimit(24.dp), available + card)
    }

    @Test
    fun `available space above the card never goes negative`() {
        // 卡片比整屏可用高度还高（展开态 + 键盘）：没有空间，而不是负空间
        val available = drawerAvailableAboveCard(
            screenHeight = 600.dp,
            cardBottomFromScreen = 300.dp,
            cardHeight = 400.dp,
            ceiling = 32.dp,
        )
        assertEquals(0.dp, available)
    }

    @Test
    fun `editing drawer always reveals just its header`() {
        // 编辑中与屏幕高低无关：空间再大也只露一条标题
        assertDp(
            ChatInputGeometry.editDrawerReveal(fontScale = 1f),
            drawerReveal(availableAboveCard = 2000.dp, editing = true),
        )
        assertDp(
            ChatInputGeometry.editDrawerReveal(fontScale = 1f),
            drawerReveal(availableAboveCard = 0.dp, editing = true),
        )
        // 字号放大时露出高度必须跟着长：1.5× 标题行高 30dp → 16 + 30 + 16 = 62dp。
        // 写死 52dp 时标题底边会被后画的输入栏卡片盖住。
        assertDp(
            62.dp,
            drawerReveal(availableAboveCard = 2000.dp, editing = true, fontScale = 1.5f),
        )
    }

    @Test
    fun `plain drawer reveal is capped by space and by the max reveal`() {
        assertDp(
            ChatInputGeometry.DrawerMaxReveal,
            drawerReveal(availableAboveCard = 2000.dp, editing = false),
        )
        assertDp(200.dp, drawerReveal(availableAboveCard = 200.dp, editing = false))
        // 负空间只当作没空间
        assertEquals(0.dp, drawerReveal(availableAboveCard = (-40).dp, editing = false))
    }

    @Test
    fun `drawer stack collapses to the card and opens by the reveal`() {
        val card = 96.dp
        val reveal = 320.dp
        assertDp(card, drawerStackHeight(card, reveal, 0f))
        assertDp(card + reveal, drawerStackHeight(card, reveal, 1f))
    }

    @Test
    fun `drawer stack height grows monotonically with progress`() {
        val card = 96.dp
        val reveal = 320.dp
        var previous = drawerStackHeight(card, reveal, 0f)
        listOf(0.25f, 0.5f, 0.75f, 1f).forEach { progress ->
            val current = drawerStackHeight(card, reveal, progress)
            assertTrue("progress=$progress 反而变矮了", current >= previous)
            previous = current
        }
    }

    @Test
    fun `drawer stack clamps out of range progress`() {
        val card = 96.dp
        val reveal = 320.dp
        assertDp(card, drawerStackHeight(card, reveal, -1f))
        assertDp(card + reveal, drawerStackHeight(card, reveal, 2f))
        assertDp(card, drawerStackHeight(card, reveal, Float.NaN))
    }

    @Test
    fun `drawer tab text stops before the button edge`() {
        val cardWidth = 360.dp
        val noIcon = drawerTabTextMaxWidth(cardWidth, hasIcon = false)
        val withIcon = drawerTabTextMaxWidth(cardWidth, hasIcon = true)
        // 性质：图标那一版一定更窄，且两者都不超出卡片内宽
        assertTrue("有图标时应当更窄：$noIcon → $withIcon", withIcon < noIcon)
        assertDp(noIcon - withIcon, ChatInputGeometry.DrawerTabIconSize +
            ChatInputGeometry.DrawerTabIconGap)
        assertTrue(noIcon < cardWidth - ChatInputGeometry.DrawerPadding * 2)
        // 极窄卡片不给负宽度
        assertEquals(0.dp, drawerTabTextMaxWidth(20.dp, hasIcon = true))
    }

    // ── 抽屉来源 ──────────────────────────────────────────────────

    @Test
    fun `editing wins over trigger and manual`() {
        assertEquals(
            DrawerSource.Editing,
            resolveDrawerSource(editing = true, trigger = MenuTrigger.FILE, manual = DrawerSource.Quick),
        )
    }

    @Test
    fun `trigger wins over manual quick messages`() {
        assertEquals(
            DrawerSource.Trigger,
            resolveDrawerSource(editing = false, trigger = MenuTrigger.COMMAND, manual = DrawerSource.Quick),
        )
    }

    @Test
    fun `manual quick messages open the drawer on their own`() {
        assertEquals(
            DrawerSource.Quick,
            resolveDrawerSource(editing = false, trigger = null, manual = DrawerSource.Quick),
        )
    }

    @Test
    fun `nothing resolved means the drawer is closed`() {
        assertEquals(
            DrawerSource.None,
            resolveDrawerSource(editing = false, trigger = null, manual = DrawerSource.None),
        )
        // manual 只认 Quick：传别的枚举不能凭空打开抽屉
        assertEquals(
            DrawerSource.None,
            resolveDrawerSource(editing = false, trigger = null, manual = DrawerSource.Editing),
        )
        assertEquals(
            DrawerSource.None,
            resolveDrawerSource(editing = false, trigger = null, manual = DrawerSource.Trigger),
        )
    }

    @Test
    fun `closing animation keeps the previous source`() {
        // 收起途中（progress > 0 且这一帧没有新来源）内容不能瞬跳
        assertEquals(
            DrawerSource.Editing,
            stickyDrawerSource(DrawerSource.None, DrawerSource.Editing, 0.6f),
        )
        assertEquals(
            DrawerSource.Quick,
            stickyDrawerSource(DrawerSource.None, DrawerSource.Quick, 0.1f),
        )
    }

    @Test
    fun `opening a new source is not held back by the sticky value`() {
        // 从快捷消息切到触发词：新来源这一帧就要显示
        assertEquals(
            DrawerSource.Trigger,
            stickyDrawerSource(DrawerSource.Trigger, DrawerSource.Quick, 0.4f),
        )
    }

    @Test
    fun `sticky source follows the resolved value once collapsed`() {
        assertEquals(
            DrawerSource.None,
            stickyDrawerSource(DrawerSource.None, DrawerSource.Editing, 0f),
        )
        assertEquals(
            DrawerSource.Trigger,
            stickyDrawerSource(DrawerSource.Trigger, DrawerSource.Quick, 0f),
        )
    }

    @Test
    fun `sticky source has nothing to stick to when last is none`() {
        assertEquals(
            DrawerSource.Trigger,
            stickyDrawerSource(DrawerSource.Trigger, DrawerSource.None, 0.8f),
        )
    }

    // ── 触发词 ────────────────────────────────────────────────────

    @Test
    fun `trigger token is the word before the caret`() {
        val text = "帮我看 @src 然後"
        // 光标在 @src 之后、空格之前
        assertEquals("@src", triggerTokenBeforeCaret(tv(text, caret = 8)))
        assertEquals(MenuTrigger.FILE, menuTriggerFor(tv(text, caret = 8)))
    }

    @Test
    fun `trigger ignores the text after the caret`() {
        // 光标在中间、后面还有别的触发词：只看光标前那一个
        assertEquals("/cmd", triggerTokenBeforeCaret(tv("a /cmd b @src", caret = 6)))
        assertEquals(MenuTrigger.COMMAND, menuTriggerFor(tv("a /cmd b @src", caret = 6)))
    }

    @Test
    fun `trigger token stops at a full width space`() {
        // U+3000 也是空白，不能把前一个词并进来
        assertEquals("@src", triggerTokenBeforeCaret(tv("看\u3000@src", caret = 6)))
        assertNull(menuTriggerFor(tv("\u3000", caret = 1)))
    }

    @Test
    fun `trigger only fires on the first character of the token`() {
        assertEquals(MenuTrigger.FILE, menuTriggerFor(tv("看一下 @src")))
        assertEquals(MenuTrigger.COMMAND, menuTriggerFor(tv("/su")))
        assertNull(menuTriggerFor(tv("a@b")))
        assertNull(menuTriggerFor(tv("a / b")))
    }

    @Test
    fun `trigger fires on the bare symbol`() {
        assertEquals(MenuTrigger.FILE, menuTriggerFor(tv("@")))
        assertEquals(MenuTrigger.COMMAND, menuTriggerFor(tv("/")))
    }

    @Test
    fun `completed selection still reports its trigger`() {
        // 「选完不重开」由 Bar 的 dismissedToken 负责，纯函数这里照常返回触发器
        assertEquals(MenuTrigger.FILE, menuTriggerFor(tv("@src/Main.kt")))
    }

    @Test
    fun `blank text has no trigger`() {
        assertNull(menuTriggerFor(tv("   ", caret = 3)))
        assertNull(menuTriggerFor(tv("")))
        assertTrue(triggerTokenBeforeCaret(tv("")).isEmpty())
    }

    // ── 文本回填 ──────────────────────────────────────────────────

    @Test
    fun `trigger symbol survives selection`() {
        val result = insertTriggerSelection(tv("帮我看 @src"), "src/Main.kt")
        assertEquals("帮我看 @src/Main.kt", result.text)
    }

    @Test
    fun `text after the caret is preserved`() {
        // 光标在 @src 之后、空格之前：「然後」一个字都不许丢
        val result = insertTriggerSelection(tv("帮我看 @src 然後", caret = 8), "src/Main.kt")
        assertEquals("帮我看 @src/Main.kt 然後", result.text)
        // 光标落在插入内容末尾，正好在空格之前
        assertEquals(16, result.selection.start)
        assertEquals(result.selection.start, result.selection.end)
    }

    @Test
    fun `selection at the end appends without touching the head`() {
        val result = insertTriggerSelection(tv("/su"), "summarize")
        assertEquals("/summarize", result.text)
        assertEquals(result.text.length, result.selection.start)
    }

    @Test
    fun `only the token at the caret is replaced`() {
        // 多个 token：只换光标前那一个，前面的 @a 与后面的 @c 都留着
        val result = insertTriggerSelection(tv("@a @b @c", caret = 5), "Bee")
        assertEquals("@a @Bee @c", result.text)
        assertEquals(7, result.selection.start)
    }

    @Test
    fun `token without a symbol keeps the user text`() {
        // 抽屉收起与文本变化有竞态：没有触发符号时只插入，不吞掉用户打的词
        val result = insertTriggerSelection(tv("hello wor", caret = 9), "ld")
        assertEquals("hello world", result.text)
        assertEquals(11, result.selection.start)
    }

    @Test
    fun `empty text gets the selection as is`() {
        val result = insertTriggerSelection(tv(""), "前缀")
        assertEquals("前缀", result.text)
        assertEquals(2, result.selection.start)
    }

    @Test
    fun `reversed selection keeps the text on its right`() {
        // 反向选区（选中方向从右往左）以左端为界，右侧文本仍然保留
        val value = TextFieldValue("x @src 尾", TextRange(6, 2))
        val result = insertTriggerSelection(value, "src/A.kt")
        assertEquals("x @src/A.kt 尾", result.text)
    }

    @Test
    fun `quick message append keeps a newline boundary`() {
        assertEquals("a\nb", appendQuickMessage(tv("a"), "b").text)
        assertEquals("a\nb", appendQuickMessage(tv("a\n"), "b").text)
        assertEquals("b", appendQuickMessage(tv(""), "b").text)
    }

    @Test
    fun `quick message append does not eat the user whitespace`() {
        // 判空用 isEmpty 而不是 isBlank：用户手打的空白是他写的内容
        assertEquals("  \nb", appendQuickMessage(tv("  "), "b").text)
        assertEquals("a\nb", appendQuickMessage(tv("a"), "b").text)
    }

    @Test
    fun `quick message append puts the caret at the end`() {
        val result = appendQuickMessage(tv("a", caret = 0), "b")
        assertEquals("a\nb", result.text)
        assertEquals(3, result.selection.start)
        assertEquals(3, result.selection.end)
    }

    @Test
    fun `empty addition still leaves the caret at the end`() {
        val result = appendQuickMessage(tv("a"), "")
        assertEquals("a\n", result.text)
        assertEquals(result.text.length, result.selection.start)
    }

    // ── 预警文字 ──────────────────────────────────────────────────

    @Test
    fun `warning label defaults to percent`() {
        assertEquals("82%", warningPercentLabel(0.82f))
        assertEquals("100%", warningPercentLabel(1f))
        assertEquals("0%", warningPercentLabel(0f))
    }

    @Test
    fun `warning label truncates instead of rounding up`() {
        assertEquals("69%", warningPercentLabel(0.699f))
        assertEquals("99%", warningPercentLabel(0.999f))
    }

    @Test
    fun `warning label clamps out of range progress`() {
        assertEquals("100%", warningPercentLabel(1.4f))
        assertEquals("0%", warningPercentLabel(-1f))
    }

    @Test
    fun `warning label admits it does not know instead of showing zero`() {
        // NaN 不能显示成 0%：那是谎报
        assertEquals("—", warningPercentLabel(Float.NaN))
    }

    // ── tag ──────────────────────────────────────────────────────

    @Test
    fun `fab tabs do not share tags with drawer tabs`() {
        assertEquals("chat_fab_tab_0", ChatInputTags.fabTab(0))
        assertTrue(ChatInputTags.fabTab(1) != ChatInputTags.drawerTab(1))
    }
}
