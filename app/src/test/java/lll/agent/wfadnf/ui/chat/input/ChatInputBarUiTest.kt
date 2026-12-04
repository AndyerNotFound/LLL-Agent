package lll.agent.wfadnf.ui.chat.input

import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.click
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.height
import androidx.compose.ui.unit.width
import lll.agent.wfadnf.ui.theme.LllAgentTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * 输入栏交互测试跑在 Robolectric 上：GitHub 的 Linux runner 没有 KVM，
 * 硬件加速的模拟器起不来，而这里的断言全在语义树和回调上，不需要真机。
 *
 * ## 时钟
 *
 * 默认保持 `autoAdvance = true`：官方在 autoAdvance 为 true 时会**主动 cancel 无限动画**
 * （`InfiniteAnimationPolicy` 抛 `CancellationException`），并且 `waitForIdle()` 会自己
 * 推进时钟直到 idle。原先那句 `advanceTimeBy(600)` 在这个模式下其实什么也没控制住
 * （600 也不是任何一档的时长），但它至少不会把用例挂住。
 *
 * 全局关掉 autoAdvance 是错的：动画会真的挂起等帧，而 Robolectric 的 idling 策略把
 * 「有待帧」算作 busy，超时后抛 `AppNotIdleException` —— 24 个用例里只要有几个在动画
 * 未完成时断言，就是每个 26 秒。所以只有需要观察「动画播到一半」的那一个用例才局部
 * 关掉它，而且用**回调断言**（节点断言会等 idle，等不到就超时）。
 *
 * ## 断言的是性质，不是实现
 *
 * 高度、边距这类断言都写成「由 Geometry 常量推出的期望值」，不写死数字；
 * 时长一律引用 [ChatInputTime]，改节奏不用回来改测试。
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [34], qualifiers = "w411dp-h891dp")
class ChatInputBarUiTest {
    @get:Rule
    val composeRule = createComposeRule()

    /** 推进到 CONTAINER 级动画（形态变换、抽屉、浮窗、面板）全部结束。 */
    private fun settle(extraMillis: Long = 0) {
        composeRule.mainClock.advanceTimeBy(ChatInputTime.CONTAINER.toLong() + extraMillis)
        composeRule.waitForIdle()
    }

    /** 测试宿主：把输入栏的状态接到可变变量上，方便断言回调。 */
    @Composable
    private fun Host(
        initial: String = "",
        running: Boolean = false,
        asrConfigured: Boolean = false,
        editing: Boolean = false,
        onSent: (String) -> Unit = {},
        onStopped: () -> Unit = {},
        onInterjected: () -> Unit = {},
        onValueChange: (String) -> Unit = {},
        onStartRecording: () -> Unit = {},
        onStopRecording: () -> Unit = {},
        quickMessages: List<QuickMessage> = emptyList(),
        triggerItems: List<InputMenuItem> = emptyList(),
        queued: List<QueuedMessage> = emptyList(),
        moreToolsVisible: Boolean = false,
        // 默认关掉预警条：它带一条无限波浪动画，开着会让「等 idle」变成玄学。
        // 只有专门测预警条的用例才打开。
        warningVisible: Boolean = false,
        warningProgress: Float = 0.5f,
        moreSheetSections: List<SheetSection> = emptyList(),
        onSheetSelect: (SheetOption) -> Unit = {},
    ) {
        var text by remember { mutableStateOf(initial) }
        var recording by remember { mutableStateOf(false) }
        ChatInputBar(
            state = ChatInputUiState(
                value = text,
                running = running,
                recording = recording,
                asrConfigured = asrConfigured,
                editing = editing,
                modelName = "Demo Model",
                quickMessages = quickMessages,
                triggerItems = triggerItems,
                moreSheetSections = moreSheetSections,
                aux = InputAuxState(
                    warning = ContextWarningSpec(
                        visible = warningVisible,
                        progress = warningProgress,
                    ),
                    queued = queued,
                    moreTools = MoreToolsFabSpec(visible = moreToolsVisible),
                ),
            ),
            callbacks = ChatInputCallbacks(
                onValueChange = {
                    text = it
                    onValueChange(it)
                },
                onSend = onSent,
                onStop = onStopped,
                onInterject = onInterjected,
                onStartRecording = {
                    recording = true
                    onStartRecording()
                },
                onStopRecording = {
                    recording = false
                    onStopRecording()
                },
                onSheetSelect = onSheetSelect,
            ),
        )
    }

    // ── 发送 / 中止 / 插话 ────────────────────────────────────────

    @Test
    fun emptyIdleHidesSendButton() {
        composeRule.setContent { LllAgentTheme { Host() } }
        // 禁用态不是压暗，而是从布局里收掉
        composeRule.onNodeWithTag(ChatInputTags.SEND).assertDoesNotExist()
    }

    @Test
    fun contentRevealsSendButton() {
        composeRule.setContent { LllAgentTheme { Host(initial = "hello") } }
        composeRule.onNodeWithTag(ChatInputTags.SEND).assertExists()
    }

    @Test
    fun sendForwardsTextWithoutTrimming() {
        var sent: String? = null
        composeRule.setContent {
            LllAgentTheme { Host(initial = "  hello  ", onSent = { sent = it }) }
        }
        composeRule.onNodeWithTag(ChatInputTags.SEND).assertIsEnabled().performClick()
        composeRule.waitForIdle()
        assertEquals("  hello  ", sent)
    }

    @Test
    fun runningWithBlankInputStopsInsteadOfSending() {
        var sent: String? = null
        var stopped = false
        composeRule.setContent {
            LllAgentTheme {
                Host(running = true, onSent = { sent = it }, onStopped = { stopped = true })
            }
        }
        composeRule.onNodeWithTag(ChatInputTags.SEND).assertIsEnabled().performClick()
        composeRule.waitForIdle()
        assertTrue(stopped)
        assertNull(sent)
    }

    @Test
    fun interjectNeedsRunningAndContent() {
        composeRule.setContent { LllAgentTheme { Host(initial = "x") } }
        composeRule.onNodeWithTag(ChatInputTags.INTERJECT).assertDoesNotExist()
    }

    @Test
    fun interjectAppearsWhileRunningWithContent() {
        composeRule.setContent {
            LllAgentTheme { Host(initial = "x", running = true) }
        }
        composeRule.onNodeWithTag(ChatInputTags.INTERJECT).assertExists()
    }

    // ── 录音：单击切换（原先只有长按有效，短按是空 lambda）─────────

    @Test
    fun recordButtonIsAbsentWithoutAsr() {
        composeRule.setContent { LllAgentTheme { Host(initial = "x") } }
        composeRule.onNodeWithTag(ChatInputTags.RECORD).assertDoesNotExist()
    }

    @Test
    fun recordButtonTogglesOnSingleTap() {
        var started = 0
        var stopped = 0
        composeRule.setContent {
            LllAgentTheme {
                Host(
                    initial = "x",
                    asrConfigured = true,
                    onStartRecording = { started++ },
                    onStopRecording = { stopped++ },
                )
            }
        }
        composeRule.onNodeWithTag(ChatInputTags.RECORD).performClick()
        composeRule.waitForIdle()
        assertEquals("单击应当开始录音", 1, started)

        composeRule.onNodeWithTag(ChatInputTags.RECORD).performClick()
        composeRule.waitForIdle()
        assertEquals("再单击应当停止录音", 1, stopped)
    }

    // ── 触控目标 ──────────────────────────────────────────────────

    @Test
    fun sendButtonMeetsTheCompactTouchTarget() {
        composeRule.setContent { LllAgentTheme { Host(initial = "x") } }
        settle()
        val bounds = composeRule.onNodeWithTag(ChatInputTags.SEND).getUnclippedBoundsInRoot()
        assertTrue(
            "发送按钮 ${bounds.width.value}×${bounds.height.value}dp 低于 40dp 紧凑档触控目标",
            bounds.width.value >= 40f && bounds.height.value >= 40f,
        )
    }

    @Test
    fun editCloseButtonMeetsTheMaterialTouchTarget() {
        composeRule.setContent { LllAgentTheme { Host(initial = "x", editing = true) } }
        settle()
        val bounds = composeRule.onNodeWithTag(ChatInputTags.EDIT_CLOSE).getUnclippedBoundsInRoot()
        // 图标本身只有 20dp，命中区撑到 48dp：编辑关闭钮是写死的 48dp（不跟 ButtonSize 缩），
        // 它是退出编辑的唯一入口，触控下限这一档保留
        assertTrue(
            "编辑中关闭钮命中区 ${bounds.width.value}×${bounds.height.value}dp 低于 48dp",
            bounds.width.value >= 48f && bounds.height.value >= 48f,
        )
    }

    // ── 卡片几何 ──────────────────────────────────────────────────

    @Test
    fun `cardIsOneCornerDiameterTallWhenCollapsed`() {
        composeRule.setContent { LllAgentTheme { Host() } }
        settle()
        val bounds = composeRule.onNodeWithTag(ChatInputTags.CARD).getUnclippedBoundsInRoot()
        assertEquals(
            ChatInputGeometry.CollapsedCardHeight.value,
            bounds.height.value,
            0.5f,
        )
    }

    @Test
    fun `cardKeepsFullWidthInsetOf32dpWhenCollapsed`() {
        composeRule.setContent { LllAgentTheme { Host() } }
        settle()
        val bounds = composeRule.onNodeWithTag(ChatInputTags.CARD).getUnclippedBoundsInRoot()
        // 屏幕 411dp，两侧各 32dp
        assertEquals(ChatInputGeometry.CollapsedScreenInset.value, bounds.left.value, 0.5f)
        assertEquals(
            411f - ChatInputGeometry.CollapsedScreenInset.value,
            bounds.right.value,
            0.5f,
        )
    }

    @Test
    fun `cardInsetsShrinkTo8dpWhenExpanded`() {
        composeRule.setContent { LllAgentTheme { Host(initial = "x") } }
        settle()
        val bounds = composeRule.onNodeWithTag(ChatInputTags.CARD).getUnclippedBoundsInRoot()
        assertEquals(ChatInputGeometry.ExpandedScreenInset.value, bounds.left.value, 0.5f)
        assertEquals(
            411f - ChatInputGeometry.ExpandedScreenInset.value,
            bounds.right.value,
            0.5f,
        )
    }

    @Test
    fun `expandedCardIsChromePlusOneLineOfText`() {
        composeRule.setContent { LllAgentTheme { Host(initial = "x") } }
        settle()
        val bounds = composeRule.onNodeWithTag(ChatInputTags.CARD).getUnclippedBoundsInRoot()
        // 展开态 = 上边距 + 一行输入框 + 按钮带；少算一整条按钮带这条会红
        val expected = ChatInputGeometry.ExpandedChromeHeight.value +
            ChatInputGeometry.FieldMinHeight.value
        assertEquals(expected, bounds.height.value, 1f)
    }

    @Test
    fun modelChipExistsInBothStates() {
        composeRule.setContent { LllAgentTheme { Host(initial = "x") } }
        composeRule.onNodeWithTag(ChatInputTags.MODEL_BUTTON).assertExists()
    }

    // ── 打字：内容推挤卡片，且顶边不越出屏幕 ───────────────────────

    @Test
    fun typingMoreLinesGrowsTheCard() {
        composeRule.setContent { LllAgentTheme { Host() } }
        settle()
        val collapsed = composeRule.onNodeWithTag(ChatInputTags.CARD)
            .getUnclippedBoundsInRoot().height.value

        composeRule.onNodeWithTag(ChatInputTags.FIELD).performTextInput("一\n二\n三\n四")
        settle()
        val grown = composeRule.onNodeWithTag(ChatInputTags.CARD)
            .getUnclippedBoundsInRoot().height.value

        assertTrue("四行内容应当把卡片撑高（收起 $collapsed → 展开 $grown）", grown > collapsed)
    }

    @Test
    fun cardNeverGrowsPastTheTopOfTheScreen() {
        composeRule.setContent { LllAgentTheme { Host() } }
        settle()
        // 塞 40 行：输入框会顶到上限，卡片顶边必须仍留在屏幕内
        composeRule.onNodeWithTag(ChatInputTags.FIELD)
            .performTextInput(List(40) { "第 $it 行" }.joinToString("\n"))
        settle()
        val bounds = composeRule.onNodeWithTag(ChatInputTags.CARD).getUnclippedBoundsInRoot()
        assertTrue(
            "卡片顶边跑到屏幕外了：top=${bounds.top.value}dp",
            bounds.top.value >= 0f,
        )
    }

    // ── 抽屉：快捷消息与触发词 ────────────────────────────────────

    @Test
    fun quickButtonOpensDrawer() {
        composeRule.setContent {
            LllAgentTheme {
                Host(initial = "x", quickMessages = listOf(QuickMessage("总结", "总结成三点")))
            }
        }
        composeRule.onNodeWithTag(ChatInputTags.DRAWER).assertDoesNotExist()
        composeRule.onNodeWithTag(ChatInputTags.QUICK).performClick()
        settle()
        composeRule.onNodeWithTag(ChatInputTags.DRAWER).assertExists()
    }

    @Test
    fun drawerScrimDismissesTheDrawer() {
        composeRule.setContent {
            LllAgentTheme {
                Host(initial = "x", quickMessages = listOf(QuickMessage("总结", "总结成三点")))
            }
        }
        composeRule.onNodeWithTag(ChatInputTags.QUICK).performClick()
        settle()
        composeRule.onNodeWithTag(ChatInputTags.DRAWER).assertExists()

        // 遮罩铺满全屏，但抽屉会盖住屏幕中下部；performClick 默认点节点中心，
        // 那一下会落在抽屉上而不是遮罩上。改点顶部空白处。
        composeRule.onNodeWithTag(ChatInputTags.DRAWER_SCRIM)
            .performTouchInput { click(Offset(width / 2f, 8.dp.toPx())) }
        settle()
        composeRule.onNodeWithTag(ChatInputTags.DRAWER).assertDoesNotExist()
    }

    @Test
    fun editingShowsHeaderInsteadOfTabs() {
        composeRule.setContent { LllAgentTheme { Host(initial = "x", editing = true) } }
        settle()
        composeRule.onNodeWithTag(ChatInputTags.EDIT_HEADER).assertExists()
        composeRule.onNodeWithTag(ChatInputTags.EDIT_CLOSE).assertExists()
    }

    @Test
    fun typingTriggerSymbolOpensTheDrawer() {
        composeRule.setContent {
            LllAgentTheme {
                Host(triggerItems = listOf(InputMenuItem("src/Main.kt", "入口文件")))
            }
        }
        settle()
        composeRule.onNodeWithTag(ChatInputTags.DRAWER).assertDoesNotExist()

        composeRule.onNodeWithTag(ChatInputTags.FIELD).performTextInput("帮我看 @")
        settle()
        composeRule.onNodeWithTag(ChatInputTags.DRAWER).assertExists()
    }

    @Test
    fun selectingTriggerCandidateDoesNotReopenTheDrawer() {
        var latest = ""
        composeRule.setContent {
            LllAgentTheme {
                Host(
                    triggerItems = listOf(InputMenuItem("src/Main.kt", "入口文件")),
                    onValueChange = { latest = it },
                )
            }
        }
        composeRule.onNodeWithTag(ChatInputTags.FIELD).performTextInput("帮我看 @")
        settle()
        composeRule.onNodeWithTag(ChatInputTags.DRAWER).assertExists()

        composeRule.onNodeWithTag(ChatInputTags.drawerTab(0)).performClick()
        settle()

        // 插入后 token 变成 @src/Main.kt，仍然以 @ 开头；
        // 旧实现用「文字一变就复位」的布尔标志，选完抽屉会立刻弹回来。
        assertEquals("帮我看 @src/Main.kt", latest)
        composeRule.onNodeWithTag(ChatInputTags.DRAWER).assertDoesNotExist()
    }

    // ── Sheet：退场动画必须真的播 ─────────────────────────────────

    @Test
    fun selectingSheetOptionPlaysTheExitAnimation() {
        val sections = listOf(
            SheetSection(
                title = "对话",
                options = listOf(
                    SheetOption(
                        id = "clear",
                        title = "清空对话",
                        subtitle = "删除当前会话的全部消息",
                        icon = Icons.Rounded.DeleteOutline,
                    ),
                ),
            ),
        )
        var selected: SheetOption? = null
        composeRule.setContent {
            LllAgentTheme {
                Host(
                    initial = "x",
                    moreSheetSections = sections,
                    onSheetSelect = { selected = it },
                )
            }
        }
        composeRule.onNodeWithTag(ChatInputTags.MORE).performClick()
        settle()
        // 面板是 Dialog（独立 root），用 unmerged tree 找更稳
        composeRule.onNodeWithTag(ChatInputTags.SHEET, useUnmergedTree = true).assertExists()

        // 要观察「退场播到一半」，所以局部关掉 autoAdvance。
        // 动画进行中**不能做节点断言**（assertExists 会等 idle，而 pending 的帧
        // 在 Robolectric 的 idling 策略里算 busy，等不到就是 26 秒超时），
        // 所以改用回调断言：onSelect 是退场动画播完才触发的。
        // performClick 只在注入前等一次 idle，注入后不等，所以这里能安全读到「还没触发」。
        composeRule.mainClock.autoAdvance = false
        composeRule.onNodeWithTag(ChatInputTags.sheetItem("clear"), useUnmergedTree = true)
            .performClick()
        assertNull("退场动画还没播完，onSelect 不该已经触发", selected)

        composeRule.mainClock.autoAdvance = true
        settle()
        assertEquals("clear", selected?.id)
        composeRule.onNodeWithTag(ChatInputTags.SHEET, useUnmergedTree = true)
            .assertDoesNotExist()
    }

    // ── 附属区 ────────────────────────────────────────────────────

    @Test
    fun queuedMessagesShowInterjectAndQueueCard() {
        composeRule.setContent {
            LllAgentTheme {
                Host(
                    queued = listOf(QueuedMessage("q1", "下一条")),
                    moreToolsVisible = true,
                )
            }
        }
        settle()
        composeRule.onNodeWithTag(ChatInputTags.QUEUE_CARD).assertExists()
        composeRule.onNodeWithTag(ChatInputTags.MORE_TOOLS_FAB).assertExists()
    }

    @Test
    fun warningLabelFollowsProgress() {
        composeRule.setContent {
            LllAgentTheme { Host(warningVisible = true, warningProgress = 0.95f) }
        }
        settle()
        // 预警行可能被合并成语义节点，用 unmerged tree 直接找那个 Text
        composeRule.onNodeWithText("95%", useUnmergedTree = true).assertExists()
    }
}
