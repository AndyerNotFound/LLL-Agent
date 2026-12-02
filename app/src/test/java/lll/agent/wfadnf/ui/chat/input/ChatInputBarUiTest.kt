package lll.agent.wfadnf.ui.chat.input

import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performImeAction
import androidx.compose.ui.test.performTextClearance
import androidx.compose.ui.test.performTextInput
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

    @Test
    fun emptyInputHidesSend() {
        // 禁用态不再把自己压暗，而是从布局里收掉，因此节点不应存在
        var text by mutableStateOf("")
        composeRule.setContent {
            TestInput(text, { text = it }, {})
        }

        composeRule.onNodeWithTag(ChatInputTags.SEND).assertDoesNotExist()
    }

    @Test
    fun submitForwardsOriginalTextWithoutTrimming() {
        var text by mutableStateOf("")
        var sent: String? = null
        composeRule.setContent {
            TestInput(text, { text = it }, { sent = it })
        }

        composeRule.onNodeWithTag(ChatInputTags.FIELD).performTextInput("  hello  ")
        composeRule.onNodeWithTag(ChatInputTags.SEND).assertIsEnabled().performClick()
        composeRule.waitForIdle()
        assertEquals("  hello  ", sent)
    }

    @Test
    fun runningWithBlankInputStopsInsteadOfSending() {
        var text by mutableStateOf("")
        var sent: String? = null
        var stopped = false
        composeRule.setContent {
            TestInput(
                value = text,
                onValueChange = { text = it },
                onSend = { sent = it },
                running = true,
                onStop = { stopped = true },
            )
        }

        composeRule.onNodeWithTag(ChatInputTags.SEND).assertIsEnabled().performClick()
        composeRule.waitForIdle()
        assertTrue(stopped)
        assertNull(sent)
    }

    @Test
    fun singleLineShowsModelButtonAndForwardsClick() {
        var text by mutableStateOf("draft")
        var modelClicked = false
        composeRule.setContent {
            TestInput(
                value = text,
                onValueChange = { text = it },
                onSend = {},
                onModelClick = { modelClicked = true },
            )
        }

        composeRule.onNodeWithTag(ChatInputTags.MODEL_BUTTON).assertExists().performClick()
        composeRule.waitForIdle()
        assertTrue(modelClicked)
    }

    @Test
    fun quickMessageClickAppends() {
        // 初始就带文字：卡片一开始处于展开态，点快捷消息不会因为
        // 「文本从空变非空」而改变输入栏布局，面板坐标保持稳定。
        var text by mutableStateOf("draft")
        composeRule.setContent {
            TestInput(
                value = text,
                onValueChange = { text = it },
                onSend = {},
                quickMessages = listOf(QuickMessage("Quick", "quick")),
            )
        }

        // 面板是卡片式展开：高度从 0 长到 512dp，动画没跑完时选项高度仍是 0，
        // 点上去没有命中区域。这里先等动画播完再点。
        composeRule.onNodeWithTag(ChatInputTags.QUICK).performClick()
        composeRule.mainClock.advanceTimeBy(900)
        composeRule.waitForIdle()
        composeRule.onNodeWithTag(ChatInputTags.quickItem(0)).performClick()
        composeRule.waitForIdle()
        assertEquals("draft\nquick", text)
    }

    @Test
    fun fullscreenButtonTogglesTheSameCard() {
        var text by mutableStateOf("draft")
        composeRule.setContent {
            TestInput(text, { text = it }, {})
        }

        // 全屏态顶部让出状态栏、四周 8dp，卡片高度明显大于收起态
        composeRule.waitUntil(timeoutMillis = 5_000) {
            composeRule.onAllNodesWithTag(ChatInputTags.FULLSCREEN)
                .fetchSemanticsNodes().isNotEmpty()
        }
        val collapsedHeight = composeRule.onNodeWithTag(ChatInputTags.FIELD)
            .fetchSemanticsNode().size.height

        composeRule.onNodeWithTag(ChatInputTags.FULLSCREEN).performClick()
        composeRule.mainClock.advanceTimeBy(900)
        composeRule.waitForIdle()

        // 同一个输入框实例仍在，文字没有丢
        composeRule.onNodeWithTag(ChatInputTags.FIELD).assertExists()
        assertEquals("draft", text)
        // 卡片被拉高：输入框可获得的高度随之变大
        val fullscreenHeight = composeRule.onNodeWithTag(ChatInputTags.FIELD)
            .fetchSemanticsNode().size.height
        assertTrue(fullscreenHeight >= collapsedHeight)

        // 再点一次退出全屏，回到原形态
        composeRule.onNodeWithTag(ChatInputTags.FULLSCREEN).performClick()
        composeRule.mainClock.advanceTimeBy(900)
        composeRule.waitForIdle()
        composeRule.onNodeWithTag(ChatInputTags.FIELD).assertExists()
        assertEquals("draft", text)
    }

    @Test
    fun expandedCardGrowsInsteadOfStayingCollapsed() {
        // 回归：曾经把卡片高度钉在「卡片自己量到的高度」上，形成自反馈，
        // 量到 48dp 就锁 48dp，卡片永远展不开，文字被裁掉一半。
        // 这里直接量输入框在屏幕上的位置：展开后卡片长高 44dp，输入框必须整体上移。
        var text by mutableStateOf("")
        composeRule.setContent {
            TestInput(text, { text = it }, {})
        }
        val collapsedTop = composeRule.onNodeWithTag(ChatInputTags.FIELD)
            .getUnclippedBoundsInRoot().top

        composeRule.onNodeWithTag(ChatInputTags.FIELD).performTextInput("hello")
        composeRule.mainClock.advanceTimeBy(800)
        composeRule.waitForIdle()

        val expandedTop = composeRule.onNodeWithTag(ChatInputTags.FIELD)
            .getUnclippedBoundsInRoot().top
        assertTrue(
            "输入框没有上移，卡片没长开：collapsed=${collapsedTop.value}dp, " +
                "expanded=${expandedTop.value}dp",
            collapsedTop.value - expandedTop.value >= 24f,
        )
    }

    @Test
    fun inputFieldSurvivesLayoutSwitch() {
        // 回归：收起/展开若用两个不同的 Composable 分支，TextField 会被销毁重建，
        // 焦点丢失导致键盘立刻收起。这里验证切换前后是同一个输入框节点。
        var text by mutableStateOf("")
        composeRule.setContent {
            TestInput(text, { text = it }, {})
        }

        // 收起态：输入框存在
        composeRule.onNodeWithTag(ChatInputTags.FIELD).assertExists()

        // 输入内容后切到展开态
        composeRule.onNodeWithTag(ChatInputTags.FIELD).performTextInput("hello")
        composeRule.waitForIdle()

        // 展开态：仍是同一个 tag 的输入框，且内容保留
        composeRule.onNodeWithTag(ChatInputTags.FIELD).assertExists()
        assertEquals("hello", text)
    }

    @Test
    fun expandedLayoutKeepsTextAfterClear() {
        // 清空文字会让布局切回收起态，输入框不能因此丢焦点或丢实例
        var text by mutableStateOf("draft")
        composeRule.setContent {
            TestInput(text, { text = it }, {})
        }

        composeRule.onNodeWithTag(ChatInputTags.FIELD).performTextClearance()
        composeRule.waitForIdle()
        assertEquals("", text)
        composeRule.onNodeWithTag(ChatInputTags.FIELD).assertExists()
    }

    @Test
    fun imeSendForwardsTextWhenEnabled() {
        var text by mutableStateOf("")
        var sent: String? = null
        composeRule.setContent {
            TestInput(
                value = text,
                onValueChange = { text = it },
                onSend = { sent = it },
                sendOnEnter = true,
            )
        }

        composeRule.onNodeWithTag(ChatInputTags.FIELD).performTextInput("from keyboard")
        composeRule.onNodeWithTag(ChatInputTags.FIELD).performImeAction()
        composeRule.waitForIdle()
        assertEquals("from keyboard", sent)
    }
}

@Composable
private fun TestInput(
    value: String,
    onValueChange: (String) -> Unit,
    onSend: (String) -> Unit,
    running: Boolean = false,
    quickMessages: List<QuickMessage> = emptyList(),
    sendOnEnter: Boolean = false,
    onModelClick: () -> Unit = {},
    onStop: () -> Unit = {},
) {
    LllAgentTheme(dynamicColor = false) {
        ChatInputBar(
            value = value,
            onValueChange = onValueChange,
            onSend = onSend,
            running = running,
            modelName = "Test model",
            quickMessages = quickMessages,
            style = ChatInputStyle(sendOnEnter = sendOnEnter),
            applyWindowInsets = false,
            onModelClick = onModelClick,
            onStop = onStop,
        )
    }
}
