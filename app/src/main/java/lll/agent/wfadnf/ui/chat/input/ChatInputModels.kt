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
    /** 单行胶囊：文字夹在左右两组按钮之间，随内容折行长高。 */
    SINGLE,

    /** L3Hub 当前默认布局：文字行在上，动作行固定在下。 */
    DOUBLE,
}

/**
 * 输入栏的几何尺寸。
 *
 * 这组数字是一条闭环：按钮半径 8dp + 内边距 8dp = 按钮中心距卡片边缘 16dp；
 * 收起态内容带 16dp + 上下各 8dp = 卡片 32dp，正好等于圆角直径，所以收起时是一条胶囊。
 */
internal object ChatInputMetrics {
    /** 卡片圆角半径：直径 32dp 的一半。 */
    val CardRadius = 16.dp

    /** 图标按钮直径。 */
    val ButtonSize = 16.dp

    /** 按钮内图标边长；留出余量，避免图标顶满圆形。 */
    val IconSize = 10.dp

    /** 卡片内边距：按钮中心到卡片边缘 = ButtonSize / 2 + EdgePadding。 */
    val EdgePadding = 8.dp

    /** 按钮中心到卡片边缘的固定距离。 */
    val ButtonCenterInset = 16.dp

    /** 文字与按钮之间的横向间隔。 */
    val ContentGap = 8.dp

    /** 小于这个间距的按钮并成一组，共用一块 Standard 背景。 */
    val GroupGapThreshold = 2.dp
}

@Immutable
data class ChatInputStyle(
    /**
     * 默认单行：卡片 8 + 16 + 8 = 32dp，16dp 按钮正好填满内容带，
     * 与 16dp 圆角半径构成一条胶囊。双行会自然更高，按需显式选择。
     */
    val layout: ChatInputLayout = ChatInputLayout.SINGLE,
    /** 卡片圆角；默认 16dp，即 32dp 直径。 */
    val cornerRadius: Dp = ChatInputMetrics.CardRadius,
    /** 卡片内边距；默认 8dp，配合 16dp 按钮得到 16dp 的中心距。 */
    val edgePadding: Dp = ChatInputMetrics.EdgePadding,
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

/** 按钮中心到卡片边缘的实际距离，用来守住 16dp 这条线。 */
internal fun buttonCenterInset(buttonSize: Dp, edgePadding: Dp): Dp = buttonSize / 2 + edgePadding

internal object ChatInputTags {
    const val FIELD = "chat_input"
    const val SEND = "chat_send_button"
    const val MORE = "chat_more_button"
    const val QUICK = "chat_quick_message_button"
    const val MODEL_BUTTON = "chat_model_button"
    const val FULLSCREEN = "chat_fullscreen_button"
    const val FULLSCREEN_EDITOR = "chat_fullscreen_editor"
    const val FULLSCREEN_DONE = "chat_fullscreen_done"

    fun quickItem(index: Int): String = "chat_quick_message_$index"
}
