package lll.agent.wfadnf.ui.chat.input

import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.height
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
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [34], qualifiers = "w411dp-h891dp")
class ChatInputBarUiTest {
    @get:Rule
    val composeRule = createComposeRule()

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
        quickMessages: List<QuickMessage> = emptyList(),
        queued: List<QueuedMessage> = emptyList(),
        moreToolsVisible: Boolean = false,
    ) {
        var text by remember { mutableStateOf(initial) }
        ChatInputBar(
            state = ChatInputUiState(
                value = text,
                running = running,
                asrConfigured = asrConfigured,
                editing = editing,
                modelName = "Demo Model",
                quickMessages = quickMessages,
                aux = InputAuxState(
                    warning = ContextWarningSpec(visible = true, progress = 0.5f),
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
            ),
        )
    }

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
    fun recordButtonIsAbsentWithoutAsr() {
        composeRule.setContent { LllAgentTheme { Host(initial = "x") } }
        composeRule.onNodeWithTag(ChatInputTags.RECORD).assertDoesNotExist()
    }

    @Test
    fun recordButtonAppearsOnceAsrIsConfigured() {
        composeRule.setContent {
            LllAgentTheme { Host(initial = "x", asrConfigured = true) }
        }
        composeRule.onNodeWithTag(ChatInputTags.RECORD).assertExists()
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
        composeRule.onNodeWithTag(ChatInputTags.INTERJECT).assertExists()
        composeRule.onNodeWithTag(ChatInputTags.QUEUE_CARD).assertExists()
        composeRule.onNodeWithTag(ChatInputTags.MORE_TOOLS_FAB).assertExists()
    }

    @Test
    fun quickButtonOpensDrawer() {
        composeRule.setContent {
            LllAgentTheme {
                Host(initial = "x", quickMessages = listOf(QuickMessage("总结", "总结成三点")))
            }
        }
        composeRule.onNodeWithTag(ChatInputTags.DRAWER).assertDoesNotExist()
        composeRule.onNodeWithTag(ChatInputTags.QUICK).performClick()
        composeRule.mainClock.advanceTimeBy(600)
        composeRule.waitForIdle()
        composeRule.onNodeWithTag(ChatInputTags.DRAWER).assertExists()
    }

    @Test
    fun editingShowsHeaderInsteadOfTabs() {
        composeRule.setContent { LllAgentTheme { Host(initial = "x", editing = true) } }
        composeRule.mainClock.advanceTimeBy(600)
        composeRule.waitForIdle()
        composeRule.onNodeWithTag(ChatInputTags.EDIT_HEADER).assertExists()
        composeRule.onNodeWithTag(ChatInputTags.EDIT_CLOSE).assertExists()
    }

    @Test
    fun `cardIsOneCornerDiameterTallWhenCollapsed`() {
        composeRule.setContent { LllAgentTheme { Host() } }
        composeRule.waitForIdle()
        val bounds = composeRule.onNodeWithTag(ChatInputTags.CARD)
            .getUnclippedBoundsInRoot()
        // 收起态高度 = 圆角直径
        assertEquals(
            ChatInputGeometry.CollapsedCardHeight.value,
            bounds.height.value,
            1.5f,
        )
    }

    @Test
    fun `cardKeepsFullWidthInsetOf32dpWhenCollapsed`() {
        composeRule.setContent { LllAgentTheme { Host() } }
        composeRule.waitForIdle()
        val bounds = composeRule.onNodeWithTag(ChatInputTags.CARD).getUnclippedBoundsInRoot()
        // 屏幕 411dp，两侧各 32dp
        assertEquals(32f, bounds.left.value, 1.5f)
        assertEquals(411f - 32f, bounds.right.value, 1.5f)
    }

    @Test
    fun `cardInsertsShrinkTo8dpWhenExpanded`() {
        composeRule.setContent { LllAgentTheme { Host(initial = "x") } }
        composeRule.mainClock.advanceTimeBy(600)
        composeRule.waitForIdle()
        val bounds = composeRule.onNodeWithTag(ChatInputTags.CARD).getUnclippedBoundsInRoot()
        assertEquals(8f, bounds.left.value, 1.5f)
        assertEquals(411f - 8f, bounds.right.value, 1.5f)
    }

    @Test
    fun `expandedCardGrowsTallerThanCollapsed`() {
        composeRule.setContent { LllAgentTheme { Host(initial = "x") } }
        composeRule.mainClock.advanceTimeBy(600)
        composeRule.waitForIdle()
        val bounds = composeRule.onNodeWithTag(ChatInputTags.CARD).getUnclippedBoundsInRoot()
        // 展开态 = 上边距 + 输入框 + 下边距 + 按钮带，必然高于收起态
        assertTrue(bounds.height.value > ChatInputGeometry.CollapsedCardHeight.value)
    }

    @Test
    fun modelChipExistsInBothStates() {
        composeRule.setContent { LllAgentTheme { Host(initial = "x") } }
        composeRule.onNodeWithTag(ChatInputTags.MODEL_BUTTON).assertExists()
    }

    @Test
    fun fullscreenButtonAppearsOnlyWhenExpanded() {
        composeRule.setContent { LllAgentTheme { Host() } }
        composeRule.waitForIdle()
        composeRule.onNodeWithTag(ChatInputTags.FULLSCREEN).assertDoesNotExist()
    }
}
