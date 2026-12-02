package lll.agent.wfadnf.ui.chat.input

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ChatInputLogicTest {
    @Test
    fun `quick message follows L3Hub append rules`() {
        assertEquals("quick", appendQuickMessage("", "quick"))
        assertEquals("quick", appendQuickMessage("   ", "quick"))
        assertEquals("draft\nquick", appendQuickMessage("draft", "quick"))
        assertEquals("draft\nquick", appendQuickMessage("draft\n", "quick"))
    }

    @Test
    fun `primary action distinguishes blank from empty`() {
        assertEquals(PrimaryAction.DISABLED, primaryActionFor(false, ""))
        assertEquals(PrimaryAction.DISABLED, primaryActionFor(false, "  \n"))
        assertEquals(PrimaryAction.SEND, primaryActionFor(false, "message"))
        assertEquals(PrimaryAction.STOP, primaryActionFor(true, ""))
        assertEquals(PrimaryAction.STOP, primaryActionFor(true, " \n"))
        assertEquals(PrimaryAction.SEND, primaryActionFor(true, "queued"))
    }

    @Test
    fun `single line expansion uses content rather than blankness`() {
        assertFalse(shouldExpandSingleLine(false, ""))
        assertTrue(shouldExpandSingleLine(true, ""))
        assertTrue(shouldExpandSingleLine(false, " "))
        assertTrue(shouldExpandSingleLine(false, "message"))
    }

    @Test
    fun sourceDefaultIsSingleLineSoCollapsedCardStays48dp() {
        // 单行收起态 = 8 + 32 + 8 = 48dp，与 24dp 半径构成胶囊；双行会自然更高
        assertEquals(ChatInputLayout.SINGLE, ChatInputStyle().layout)
    }

    @Test
    fun quickMessageButtonKeepsGroupedVariantReachable() {
        // 单行布局把快捷消息并进按钮组，组内按钮仍需保留自己的 tag 与点击语义
        assertEquals("chat_quick_message_button", ChatInputTags.QUICK)
    }
}
