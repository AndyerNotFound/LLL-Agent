package lll.agent.wfadnf.ui.chat.input

import androidx.compose.runtime.Immutable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/** 输入栏唯一需要知道的快捷消息结构；助手和引导业务不进入这一层。 */
@Immutable
data class QuickMessage(
    val title: String,
    val content: String,
)

enum class ChatInputLayout {
    /** 一行收起，聚焦或已有文字时展开为文字行 + 动作行。 */
    SINGLE,

    /** L3Hub 当前默认布局：文字行在上，动作行固定在下。 */
    DOUBLE,
}

@Immutable
data class ChatInputStyle(
    val layout: ChatInputLayout = ChatInputLayout.DOUBLE,
    val cornerRadius: Dp = 24.dp,
    val inputPadding: Dp = 8.dp,
    val sendOnEnter: Boolean = false,
    /** Unspecified 时取 MaterialTheme.colorScheme.surfaceContainerLow。 */
    val containerColor: Color = Color.Unspecified,
)

internal enum class PrimaryAction {
    DISABLED,
    SEND,
    STOP,
}

/** 与 L3Hub ChatInputState.appendText 一致：非空且未以换行结尾时补一个换行。 */
internal fun appendQuickMessage(current: String, addition: String): String = when {
    current.isBlank() -> addition
    current.endsWith('\n') -> current + addition
    else -> current + '\n' + addition
}

/** 运行中空输入是停止；有文字时即使正在运行也仍允许发送（排队语义交给上层）。 */
internal fun primaryActionFor(running: Boolean, text: String): PrimaryAction = when {
    running && text.isBlank() -> PrimaryAction.STOP
    text.isNotBlank() -> PrimaryAction.SEND
    else -> PrimaryAction.DISABLED
}

/** 是否含空白字符决定展开；是否可发送则用 isBlank，两个判据不能混用。 */
internal fun shouldExpandSingleLine(focused: Boolean, text: String): Boolean =
    focused || text.isNotEmpty()

internal object ChatInputTags {
    const val FIELD = "chat_input"
    const val SEND = "chat_send_button"
    const val MORE = "chat_more_button"
    const val QUICK = "chat_quick_message_button"
    const val MODEL_PILL = "chat_model_pill"
    const val MODEL_BUTTON = "chat_model_button"
    const val FULLSCREEN = "chat_fullscreen_button"
    const val FULLSCREEN_EDITOR = "chat_fullscreen_editor"
    const val FULLSCREEN_DONE = "chat_fullscreen_done"

    fun quickItem(index: Int): String = "chat_quick_message_$index"
}
