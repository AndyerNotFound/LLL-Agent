package lll.agent.wfadnf.ui.chat.input

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performImeAction
import androidx.compose.ui.test.performTextClearance
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.longClick
import androidx.test.ext.junit.runners.AndroidJUnit4
import lll.agent.wfadnf.ui.theme.LllAgentTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class ChatInputBarTest {
    @get:Rule
    val composeRule = createComposeRule()

    @Test
    fun emptyInputDisablesSend_andSubmitPreservesOriginalText() {
        var text by mutableStateOf("")
        var sent: String? = null
        composeRule.setContent {
            TestInput(text, { text = it }, { sent = it })
        }

        composeRule.onNodeWithTag(ChatInputTags.SEND).assertIsNotEnabled()
        composeRule.onNodeWithTag(ChatInputTags.FIELD).performTextInput("  hello  ")
        composeRule.onNodeWithTag(ChatInputTags.SEND).assertIsEnabled().performClick()
        composeRule.waitForIdle()
        assertEquals("  hello  ", sent)
    }

    @Test
    fun runningWithBlankInputSendsStopInstead() {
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
    fun singleLineExpandsModelPillAndForwardsClick() {
        // 初始就有文字：单行态直接展开，避免点击被底部动作行挡住导致焦点不稳定。
        var text by mutableStateOf("draft")
        var modelClicked = false
        composeRule.setContent {
            TestInput(
                value = text,
                onValueChange = { text = it },
                onSend = {},
                layout = ChatInputLayout.SINGLE,
                onModelClick = { modelClicked = true },
            )
        }

        composeRule.onNodeWithTag(ChatInputTags.MODEL_PILL).assertExists().performClick()
        composeRule.waitForIdle()
        assertTrue(modelClicked)
    }

    @Test
    fun quickMessageShortClickAppendsAndLongClickReplaces() {
        var text by mutableStateOf("draft")
        val quickMessages = listOf(QuickMessage("Quick", "quick"))
        composeRule.setContent {
            TestInput(
                value = text,
                onValueChange = { text = it },
                onSend = {},
                layout = ChatInputLayout.SINGLE,
                quickMessages = quickMessages,
            )
        }

        composeRule.onNodeWithTag(ChatInputTags.QUICK).performClick()
        composeRule.onNodeWithTag(ChatInputTags.quickItem(0)).performClick()
        assertEquals("draft\nquick", text)

        composeRule.onNodeWithTag(ChatInputTags.QUICK).performClick()
        composeRule.onNodeWithTag(ChatInputTags.quickItem(0)).performTouchInput { longClick() }
        assertEquals("quick", text)
    }

    @Test
    fun fullScreenEditorSharesTextWithMainField() {
        var text by mutableStateOf("draft")
        composeRule.setContent {
            TestInput(text, { text = it }, {})
        }

        composeRule.onNodeWithTag(ChatInputTags.FULLSCREEN).performClick()
        composeRule.onNodeWithTag(ChatInputTags.FULLSCREEN_EDITOR).assertExists()
        composeRule.onNodeWithTag(ChatInputTags.FULLSCREEN_EDITOR).performTextClearance()
        composeRule.onNodeWithTag(ChatInputTags.FULLSCREEN_EDITOR).performTextInput("expanded")
        composeRule.onNodeWithTag(ChatInputTags.FULLSCREEN_DONE).performClick()
        composeRule.onNodeWithTag(ChatInputTags.FULLSCREEN_EDITOR).assertDoesNotExist()
        composeRule.waitForIdle()
        assertEquals("expanded", text)
    }

    @Test
    fun imeActionSendsOnlyWhenEnabled() {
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

@androidx.compose.runtime.Composable
private fun TestInput(
    value: String,
    onValueChange: (String) -> Unit,
    onSend: (String) -> Unit,
    running: Boolean = false,
    layout: ChatInputLayout = ChatInputLayout.DOUBLE,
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
            style = ChatInputStyle(layout = layout, sendOnEnter = sendOnEnter),
            applyWindowInsets = false,
            onModelClick = onModelClick,
            onStop = onStop,
        )
    }
}
