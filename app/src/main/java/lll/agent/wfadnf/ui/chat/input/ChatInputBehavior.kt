package lll.agent.wfadnf.ui.chat.input

import androidx.compose.runtime.Immutable
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/** 一条快捷消息。 */
@Immutable
data class QuickMessage(
    val title: String,
    val content: String,
)

/** 抽屉里的一行：快捷消息、@ 引用、/ 指令都归一成这个结构。 */
@Immutable
data class InputMenuItem(
    val title: String,
    val subtitle: String,
    /** 有图标时主标题右边距图标 8dp；为 null 时主标题直接贴左内边距。 */
    val icon: ImageVector? = null,
)

/** 触发抽屉的特殊符号。 */
internal enum class MenuTrigger(val symbol: Char) {
    /** @ 文件引用。 */
    FILE('@'),

    /** / 快捷指令。 */
    COMMAND('/'),
}

/** 当前唤起抽屉的来源。四者互斥，同时只可能有一个。 */
internal enum class DrawerSource {
    /** 收起。 */
    None,

    /** 点「快捷消息」。 */
    Quick,

    /** 输入 @ 或 /。 */
    Trigger,

    /** 编辑中。 */
    Editing,
}

/**
 * 输入栏这一帧的行为状态。
 *
 * 只描述「该不该显示、显示成什么」，不持有任何动画值；
 * 动画由调用方按这里的布尔量驱动，判定逻辑可以单独测。
 */
@Immutable
internal data class InputActionState(
    val hasContent: Boolean = false,
    val running: Boolean = false,
    val asrConfigured: Boolean = false,
    val queuedCount: Int = 0,
) {
    /** 发送位：有内容或有会话在跑，它就有位置。 */
    val sendVisible: Boolean get() = hasContent || running

    /** 运行时无论有没有内容都是中止。 */
    val sendIsStop: Boolean get() = running

    /** 录音位只在配置了 ASR 之后才存在。 */
    val recordVisible: Boolean get() = asrConfigured

    /** 插话位：运行中且有内容，或者队列里有待发消息。 */
    val interjectVisible: Boolean get() = (running && hasContent) || queuedCount > 0

    /** 有队列消息时插话按钮常亮，覆盖「运行中」那个普通态。 */
    val interjectToggled: Boolean get() = queuedCount > 0
}

/** 发送位的三种视觉状态。 */
internal enum class SendVisual {
    /** 无内容且未运行：从布局里收掉，宽度 0dp。 */
    Hidden,

    /** 有内容、未运行：待发送。 */
    Ready,

    /** 运行中：中止。 */
    Stop,
}

internal fun sendVisualFor(state: InputActionState): SendVisual = when {
    !state.sendVisible -> SendVisual.Hidden
    state.sendIsStop -> SendVisual.Stop
    else -> SendVisual.Ready
}

/**
 * 右组四个按钮的可见进度（0..1），顺序与布局一致：
 * 快捷消息、插话、录音、发送。
 *
 * 快捷消息永远在，所以它恒为 1。
 */
@Immutable
internal data class RightGroupReveal(
    val interject: Float,
    val record: Float,
    val send: Float,
)

internal fun rightGroupRevealFor(state: InputActionState): RightGroupReveal = RightGroupReveal(
    interject = if (state.interjectVisible) 1f else 0f,
    record = if (state.recordVisible) 1f else 0f,
    send = if (state.sendVisible) 1f else 0f,
)

/** 右组当前宽度：可见按钮 + 它们之间的 2dp 间隔，按进度连续缩放。 */
internal fun rightGroupWidth(reveal: RightGroupReveal): Dp {
    val visible = 1f + reveal.interject + reveal.record + reveal.send
    val gaps = reveal.interject + reveal.record + reveal.send
    return ChatInputGeometry.ButtonSize * visible +
        ChatInputGeometry.ButtonGap * gaps
}

/**
 * 模型 chip 展开后的最大宽度。
 *
 * 左组是「更多 + 模型 chip」，右组是若干按钮；chip 展开到距右组左边缘 2dp 处停下，
 * 右组变宽（录音、插话、发送出现）时 chip 实时收窄，永不重叠。
 *
 * @param cardWidth 卡片外宽（已扣屏幕边距）。
 * @param rightWidth 右组当前实际宽度。
 */
internal fun modelChipMaxWidth(cardWidth: Dp, rightWidth: Dp): Dp {
    val inner = cardWidth - ChatInputGeometry.CardEdgePadding * 2
    val leftFixed = ChatInputGeometry.ButtonSize + ChatInputGeometry.ButtonGap
    val reserved = leftFixed + ChatInputGeometry.ButtonGap + rightWidth
    return (inner - reserved).coerceAtLeast(ChatInputGeometry.ButtonSize)
}

/**
 * 展开态卡片的目标高度。
 *
 * 输入框可用高度被夹在 [ChatInputGeometry.FieldMaxHeight] 以内，
 * 因此卡片最高 208dp；再高也不会超过它。
 */
internal fun expandedCardHeight(fieldHeight: Dp): Dp =
    (ChatInputGeometry.ExpandedChromeHeight + fieldHeight)
        .coerceIn(ChatInputGeometry.CollapsedCardHeight, ChatInputGeometry.ExpandedCardMaxHeight)

/**
 * 抽屉卡片的完整高度。
 *
 * 抽屉底边与输入栏卡片底边对齐，卡片会盖住最下面 [cardHeight] 那一段，
 * 因此露在卡片上方的高度取「可用空间」与 512dp 的较小值。
 *
 * @param availableAboveCard 卡片顶边之上真正可用的空间（已扣状态栏与 8dp 安全距）。
 */
internal fun drawerHeight(cardHeight: Dp, availableAboveCard: Dp): Dp =
    minOf(availableAboveCard, ChatInputGeometry.DrawerMaxReveal) + cardHeight

/** 抽屉顶边能到哪：状态栏下沿再留 8dp。 */
internal fun drawerTopLimit(statusBarHeight: Dp): Dp =
    statusBarHeight + ChatInputGeometry.StatusBarGap

/**
 * 选项卡里文字的可用宽度。
 *
 * 主副标题共用一条右边界：按钮右边缘再向左 16dp。
 * 有图标时再扣掉图标与它右侧的 8dp。
 */
internal fun drawerTabTextMaxWidth(cardWidth: Dp, hasIcon: Boolean): Dp {
    val inner = cardWidth - ChatInputGeometry.DrawerPadding * 2
    val left = ChatInputGeometry.DrawerPadding +
        if (hasIcon) {
            ChatInputGeometry.DrawerTabIconSize + ChatInputGeometry.DrawerTabIconGap
        } else {
            0.dp
        }
    return (inner - left - ChatInputGeometry.DrawerTabTextEndInset).coerceAtLeast(0.dp)
}

/** 队列卡片收起时的高度：与 FAB 顶边齐平。 */
internal fun queueCardCollapsedHeight(fabSize: Dp): Dp = fabSize

/** 队列卡片展开时的高度上限。 */
internal fun queueCardMaxHeight(): Dp = ChatInputGeometry.FloatingCardMaxHeight

/**
 * 全屏态下抽屉唤起时，输入栏要让出的高度。
 *
 * 全屏卡片本身吃满屏幕，抽屉从它上面滑出来；为了给抽屉腾地方，
 * 卡片临时降低 256dp。唤起输入法时忽略这段让位。
 */
internal val FullscreenDrawerReserve: Dp = 256.dp

/**
 * 全屏态卡片高度。
 *
 * 卡片**顶部**固定在状态栏下 [ChatInputGeometry.FullscreenScreenInset] 处，
 * **底部**贴到屏幕底减去 [bottomOccupied]（IME / 导航栏 + 底部 inset）。
 * 因此卡片高度 = 屏幕高 − 顶部留白 − 底部占用。
 *
 * 关键：底部占用必须算进去。之前只减状态栏，IME 唤起时卡片被顶上去，
 * 但高度没跟着减，顶部就超出状态栏了。
 */
internal fun fullscreenCardHeight(
    screenHeight: Dp,
    statusBarHeight: Dp,
    bottomOccupied: Dp,
): Dp =
    (screenHeight - statusBarHeight - ChatInputGeometry.FullscreenScreenInset - bottomOccupied)
        .coerceAtLeast(ChatInputGeometry.CollapsedCardHeight)

/**
 * 把选中的候选项写回输入框。
 *
 * 保留触发符号本身：`帮我看 @src` 里选完 `src/Main.kt` 之后
 * 应当变成 `帮我看 @src/Main.kt`，而不是把 `@` 一起吃掉。
 */
internal fun insertTriggerSelection(text: String, selection: String): String {
    val tokenStart = text.indexOfLast { it.isWhitespace() } + 1
    val head = text.substring(0, tokenStart)
    val token = text.substring(tokenStart)
    val symbol = token.firstOrNull()?.takeIf { ch -> MenuTrigger.entries.any { it.symbol == ch } }
    return if (symbol == null) head + selection else head + symbol + selection
}

/**
 * 查看光标前的词是否由特殊符号触发。
 *
 * 只认「词首符号 + 其后没有空白」的情况，正文里的 @ 或 / 不会误触。
 */
internal fun menuTriggerFor(text: String): MenuTrigger? {
    val token = text.takeLastWhile { !it.isWhitespace() }
    if (token.isEmpty()) return null
    return MenuTrigger.entries.firstOrNull { it.symbol == token.first() }
}

/** 追加快捷消息：非空且未以换行结尾时补一个换行。 */
internal fun appendQuickMessage(current: String, addition: String): String = when {
    current.isBlank() -> addition
    current.endsWith('\n') -> current + addition
    else -> current + '\n' + addition
}

/** 预警文字：默认显示百分比，调用方也可以直接给一段自定义文字。 */
internal fun warningPercentLabel(progress: Float): String =
    "${(progress.coerceIn(0f, 1f) * 100).toInt()}%"

internal object ChatInputTags {
    const val FIELD = "chat_input"
    const val CARD = "chat_input_card"
    const val SEND = "chat_send_button"
    const val MORE = "chat_more_button"
    const val QUICK = "chat_quick_message_button"
    const val DRAWER = "chat_input_drawer"
    const val DRAWER_SCRIM = "chat_input_drawer_scrim"
    const val EDIT_CLOSE = "chat_edit_close"
    const val EDIT_HEADER = "chat_edit_header"
    const val MODEL_BUTTON = "chat_model_button"
    const val RECORD = "chat_record_button"
    const val INTERJECT = "chat_interject_button"
    const val FULLSCREEN = "chat_fullscreen_button"
    const val CONTEXT_WARNING = "chat_context_warning"
    const val QUEUE_CARD = "chat_queue_card"
    const val MORE_TOOLS_FAB = "chat_more_tools_fab"
    const val FLOATING_CARD = "chat_floating_card"
    const val EDIT_SHIELD = "chat_edit_shield"
    const val SHEET = "chat_sheet"
    const val SHEET_SCRIM = "chat_sheet_scrim"
    const val SHEET_CLOSE = "chat_sheet_close"

    fun drawerTab(index: Int): String = "chat_drawer_tab_$index"
    fun queueItem(index: Int): String = "chat_queue_item_$index"
    fun sheetItem(index: String): String = "chat_sheet_item_$index"
}

/** 当前打开的 Sheet。多套样式按用途区分，同一时刻只开一个。 */
internal enum class SheetKind { None, More, Model }

/** Sheet 里的一个选项。图标可自带底色，用于区分类别。 */
@Immutable
data class SheetOption(
    val id: String,
    val title: String,
    val subtitle: String,
    val icon: ImageVector,
    val iconTint: androidx.compose.ui.graphics.Color = androidx.compose.ui.graphics.Color.Unspecified,
    val iconBackground: androidx.compose.ui.graphics.Color =
        androidx.compose.ui.graphics.Color.Unspecified,
)

/** 一组选项；[title] 为 null 表示这一组不显示分组标题。 */
@Immutable
data class SheetSection(
    val title: String?,
    val options: List<SheetOption>,
)

/** 一套 Sheet 的几何规格。 */
@Immutable
internal data class SheetSpec(
    val id: String,
    val radius: Dp,
    val padding: Dp,
    val itemGap: Dp,
    val itemPadding: Dp,
    val itemMinHeight: Dp,
    val iconSize: Dp,
    val iconRadius: Dp,
    val iconGlyphSize: Dp,
    val iconGap: Dp,
    val sectionTitleSize: TextUnit,
    val sectionGap: Dp,
    val sectionTitleGap: Dp,
)

/** 样式 A：底部面板，圆角 32dp。 */
internal val SheetStyleA = SheetSpec(
    id = "A",
    radius = ChatInputGeometry.CardRadius,
    padding = ChatInputGeometry.CardEdgePadding,
    itemGap = ChatInputGeometry.ButtonGap * 2,
    itemPadding = 10.dp,
    itemMinHeight = 56.dp,
    iconSize = 32.dp,
    iconRadius = 10.dp,
    iconGlyphSize = 18.dp,
    iconGap = 10.dp,
    sectionTitleSize = 12.sp,
    sectionGap = 12.dp,
    sectionTitleGap = 4.dp,
)

/** 样式 B：`更多` 用，几何先与 A 一致。 */
internal val SheetStyleB = SheetStyleA.copy(id = "B")

/** 样式 C：`模型选择` 用，几何先与 A 一致。 */
internal val SheetStyleC = SheetStyleA.copy(id = "C")
