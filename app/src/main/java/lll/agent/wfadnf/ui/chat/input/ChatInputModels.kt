package lll.agent.wfadnf.ui.chat.input

import androidx.compose.runtime.Immutable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/** 输入栏唯一需要知道的快捷消息结构；助手和引导业务不进入这一层。 */
@Immutable
data class QuickMessage(
    val title: String,
    val content: String,
)

/** 菜单选项；快捷消息、@ 引用、/ 指令都归一成这个结构。 */
@Immutable
data class InputMenuItem(
    val title: String,
    val subtitle: String,
)

/** 触发菜单的特殊符号。 */
internal enum class MenuTrigger(val symbol: Char) {
    /** @ 文件引用。 */
    FILE('@'),

    /** / 快捷指令。 */
    COMMAND('/'),
}

/** 当前生效的菜单来源。三者互斥。 */
internal enum class MenuState { None, Quick, Trigger }



/**
 * 把选中的候选项写回输入框。
 *
 * 保留触发符号本身：`帮我看 @src` 里选完 `src/Main.kt` 之后
 * 应当变成 `帮我看 @src/Main.kt`，而不是把 `@` 一起吃掉。
 * 只替换掉符号后面那段临时词。
 */
internal fun insertTriggerSelection(text: String, selection: String): String {
    val tokenStart = text.indexOfLast { it.isWhitespace() } + 1
    val head = text.substring(0, tokenStart)
    val token = text.substring(tokenStart)
    // token 形如 @src 或 /su，保留首字符（触发符号）
    val symbol = token.firstOrNull()?.takeIf { ch -> MenuTrigger.entries.any { it.symbol == ch } }
    return if (symbol == null) head + selection else head + symbol + selection
}

/**
 * 查看光标前的词是否由特殊符号触发。
 *
 * 只认「词首符号 + 其后没有空白」的情况，
 * 这样正文里的 @ 或 / 不会误触，输入 @abc 时也不会一直闪菜单。
 */
internal fun menuTriggerFor(text: String): MenuTrigger? {
    val token = text.takeLastWhile { !it.isWhitespace() }
    if (token.isEmpty()) return null
    return MenuTrigger.entries.firstOrNull { it.symbol == token.first() && token.length >= 1 }
}

/**
 * 输入栏的几何尺寸，按同心圆推导。
 *
 * 外圆角半径 24dp（直径 48dp），按钮到卡片边缘 8dp，
 * 于是内圆角半径 = 24 − 8 = 16dp，按钮直径 32dp。
 * 卡片高度 = 8 + 32 + 8 = 48dp，正好等于圆角直径，收起时是一条胶囊，
 * 同时 48dp 也是 Android 推荐的触控尺寸。
 *
 * 这些值都是 dp，已经随屏幕密度换算过，不需要再按 DPI 缩放。
 */
internal object ChatInputMetrics {
    /** 卡片圆角半径：直径 48dp 的一半。 */
    val CardRadius = 24.dp

    /** 按钮到卡片边缘的距离。 */
    val EdgePadding = 8.dp

    /**
     * 按钮圆角半径，由同心圆得出：外半径减去两者的间距。
     * 24 − 8 = 16dp，因此按钮直径 32dp。
     */
    val ButtonRadius: Dp = CardRadius - EdgePadding

    /** 图标按钮直径。 */
    val ButtonSize: Dp = ButtonRadius * 2

    /** 按钮内图标边长；留出余量，避免图标顶满圆形。 */
    val IconSize = 18.dp

    /** 按钮中心到卡片边缘：8dp 边距 + 16dp 半径。 */
    val ButtonCenterInset: Dp = EdgePadding + ButtonRadius

    /** 文字与按钮之间的横向间隔。 */
    val ContentGap = 8.dp

    /** 按钮之间的最小边距。 */
    val SegmentGap = 2.dp

    /** 拼接组内朝向相邻按钮的圆角；外缘仍用 [ButtonRadius]。 */
    val SegmentInnerRadius = 4.dp

    /** 小于这个间距的按钮并成一组，共用一块 Standard 背景。 */
    val GroupGapThreshold = 2.dp

    /** 收起态卡片高度：上下边距加内容带。 */
    val CardHeight: Dp = EdgePadding * 2 + ButtonSize

    /** 未聚焦时，卡片距离屏幕左右边缘的距离。 */
    val RestingScreenInset = 24.dp

    /** 聚焦时收拢到屏幕边缘的距离；比 [RestingScreenInset] 小，形成容器变换。 */
    val FocusedScreenInset = 8.dp

    /** 键盘收起时，卡片底部距屏幕边缘的距离。 */
    val RestingBottomInset = 24.dp

    /** 键盘弹起时，卡片底部距键盘顶部的距离。 */
    val FocusedBottomInset = 8.dp

    /** 输入框文字区域的最高高度；超出后内部滚动。 */
    val FieldMaxHeight = 128.dp

    // 输入框与下方按钮行之间的垂直间距。
    val FieldToActionsGap = 8.dp

    /** 输入框左右两侧额外留出的边距，避免文字贴着两侧按钮。 */
    val FieldSideInset = 4.dp

    /** Toggle 状态下按钮的容器色混合比例。 */
    const val ToggleTintAlpha = 0.16f

    /** Toggle 态颜色渐变的时长，与 Material Catalog 的过渡节奏一致。 */
    const val ToggleMorphMillis = 200

    /** 发送按钮三态切换的时长：颜色与图标滚动都走这一段。 */
    const val SendMorphMillis = 256

    /** 按下时圆角向外圆角插值的时长；与容器变换同频，形变才看得出来。 */
    const val PressMorphMillis = 256

    /** 按下时图标的缩放比例；只改圆角太不明显，配一点缩小。 */
    const val PressIconScale = 0.88f

    /**
     * 展开态输入框距卡片边缘的距离。
     *
     * 卡片自身已有 [EdgePadding] 8dp 内边距，这里再给 8dp，合计 16dp。
     */
    val ExpandedFieldInset = 8.dp

    /** 形态过渡总时长：外边距、内边距、按钮行进出共用同一条曲线。 */
    const val MorphMillis = 260

    /** 卡片高度容器变换节流时长：用 graphicsLayer 插值高度。 */
    const val HeightMorphMillis = 256

    /** 全屏按钮占位从 0 展开到 [FullscreenSlotWidth] 的时长。 */
    const val FullscreenMorphMillis = 180

    /** 全屏按钮占位的目标宽度：与按钮直径一致，保证圆形不被压扁。 */
    val FullscreenSlotWidth: Dp = ButtonSize

    /** 全屏态下卡片四周的边距；顶部还要额外让出状态栏。 */
    val FullscreenInset = 8.dp

    /** 全屏态空内容且失焦时，等多久自动退回收起形态。 */
    const val FullscreenAutoExitMillis = 320

    /** 全屏态下为选单卡片让出的最大高度。 */
    val FullscreenMenuReserve = 256.dp

    // ── 通用样式 A（底部面板）──────────────────────────────────────
    /** 面板顶端与状态栏之间至少保留的距离。 */
    val SheetTopGap = 128.dp

    /** 面板圆角：四角一致。 */
    val SheetRadius = 32.dp

    /** 面板内部左右与底部留白；与输入栏滑出卡片一致。 */
    val SheetPadding = 8.dp

    /** 选项之间的间距；与输入栏滑出卡片一致。 */
    val SheetItemGap = 4.dp

    /** 选项内部留白。 */
    val SheetItemPadding = 10.dp

    /** 选项最小高度，保证图标不被压扁。 */
    val SheetItemMinHeight = 56.dp

    /** 选项图标底片尺寸与圆角。 */
    val SheetIconSize = 32.dp
    val SheetIconRadius = 10.dp
    val SheetIconGlyphSize = 18.dp

    /** 图标与文字之间的间距。 */
    val SheetIconGap = 10.dp

    /** 分组标题：字号、与上一组末项的间距、与本组首项的间距。 */
    val SheetSectionTitleSize = 12.sp
    val SheetSectionGap = 12.dp
    val SheetSectionTitleGap = 4.dp

    /** 面板弹出/收起的时长。 */
    const val SheetMorphMillis = 260

    /** 录音按钮从隐藏恢复的时长；与发送按钮同一套节奏。 */
    const val RecordRevealMillis = 260

    /**
     * 形态切换拆成两段：容器先动，内部组件后展开。
     * 收起时顺序反过来 —— 内部先合拢，容器再移动。
     */
    const val ContainerMorphMillis = 180
    const val ContentMorphMillis = 180

    /** sheet 拉起时，输入栏与 sheet 顶部之间保留的距离。 */
    val SheetLiftGap = 8.dp

    // ── 卡片上方附属区 ─────────────────────────────────────────────
    /** 预警轨道厚度与上下留白；高度 = 轨道 + 留白 × 2。 */
    val WarningTrackThickness = 4.dp
    val WarningVerticalPadding = 2.dp

    /** 预警轨道与卡片顶边之间的距离。 */
    val WarningGapToCard = 8.dp

    /** 占用比例超过这两个阈值时，轨道换色。 */
    const val WarningCautionThreshold = 0.7f
    const val WarningCriticalThreshold = 0.9f

    /** 附属区整体展开/收起的时长。 */
    const val WarningMorphMillis = 220

    /** 队列消息占位符。 */
    val QueueChipMaxWidth = 260.dp
    val QueueChipHorizontalPadding = 8.dp
    val QueueChipVerticalPadding = 4.dp
    val QueueChipRadius = 12.dp
    val QueueChipIconSize = 14.dp
    val QueueChipIconGap = 6.dp
    val QueueChipTextSize = 12.sp

    /** 队列消息与下方进度条之间的距离。 */
    val QueueChipGap = 8.dp

    /** 更多工具 FAB：高度与宽度相等。 */
    val MoreToolsFabSize = 32.dp
    val MoreToolsFabRadius = 12.dp
    val MoreToolsFabIconSize = 18.dp
    val MoreToolsFabGap = 8.dp

    /**
     * 输入框在展开态额外抬高的距离。
     *
     * 输入框下边缘原本贴着按钮行顶部，视觉上偏挤；抬高 4dp 后呼吸感更好。
     */
    val ExpandedFieldLift = 4.dp

    /** 焦点切换时外边距过渡的时长。 */
    const val FocusTransitionMillis = MorphMillis

    /**
     * 高度变化的动画时长。
     *
     * 打字时行数会频繁变化，直接跟随会让整条输入栏逐帧抖动；
     * 用一段短动画吸收这些变化，观感上是连续长高而不是跳变。
     * 这里既做平滑，也起到节流作用：动画在跑时新目标会被合并。
     */
    const val HeightThrottleMillis = 256

    /** 快捷消息面板在卡片顶部之上最多露出的高度。 */
    val QuickPanelMaxHeight = 512.dp

    /** 面板顶端与状态栏底部之间必须保留的距离。 */
    val StatusBarGap = 8.dp

    /** 面板标题「快捷消息」的高度。 */
    val QuickPanelTitleHeight = 16.dp

    /** 面板标题字号。 */
    val QuickPanelTitleSize = 16.sp

    /** 标题左上角距面板左上角的偏移：落在卡片圆角圆心后再左上各 2dp。 */
    val QuickPanelTitleInset: Dp = CardRadius - 2.dp

    /** 标题下边缘到滚动区上边缘的间距。 */
    val QuickPanelTitleGap = 8.dp

    /** 滚动列表的左右与底部外边距。 */
    val QuickPanelListPadding = 8.dp

    /** 快捷选项按钮高度；容纳 16sp 主标题与 12sp 副标题两行。 */
    val QuickItemHeight = 58.dp

    /** 主标题距按钮边缘的距离：圆角圆心再向左上 2dp。 */
    val QuickItemTitleInset: Dp = CardRadius - QuickPanelListPadding - 2.dp

    /** 主标题字号。 */
    val QuickItemTitleSize = 16.sp

    /** 副标题字号。 */
    val QuickItemSubtitleSize = 12.sp

    /** 副标题与主标题之间的上边距。 */
    val QuickItemSubtitleGap = 2.dp

    /** 副标题相对主标题铅垂线的右移距离。 */
    val QuickItemSubtitleIndent = 4.dp

    /** 模型选择按钮的左右内边距。 */
    val ModelChipHorizontalPadding = 2.dp

    /** 模型选择按钮的上下内边距。 */
    val ModelChipVerticalPadding = 1.dp

    /** 模型选择按钮与右侧按钮组之间的间距；与按钮之间的边距一致。 */
    val ModelChipGap: Dp = SegmentGap

    /**
     * 面板最窄时的宽度。
     *
     * 文本可用宽度按这个宽度测算，屏幕变宽时不再跟着变，
     * 否则字数临界的内容会在宽度变化时来回换行/截断。
     */
    val QuickPanelMinWidth = 320.dp

    /** 快捷选项按钮之间的间距。 */
    val QuickItemGap = 4.dp

    /** 面板展开与收起的时长；沿用容器变换那套曲线。 */
    const val QuickPanelMorphMillis = MorphMillis

    /** 编辑模式面板在卡片上方露出的高度：上边距 + 标题 + 下边距。 */
    val EditPanelVisibleHeight: Dp = QuickPanelTitleInset * 2 + QuickPanelTitleHeight

    /** 编辑面板关闭按钮直径。 */
    val EditPanelCloseSize = 32.dp
}

@Immutable
data class ChatInputStyle(
    /** 卡片圆角；默认 24dp，即 48dp 直径。 */
    val cornerRadius: Dp = ChatInputMetrics.CardRadius,
    /** 卡片内边距；默认 8dp，与按钮半径一起决定内圆角。 */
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

/**
 * 同心圆内半径：外半径减去间距。间距大于半径时退化为 0（直角）。
 */
internal fun concentricInnerRadius(outerRadius: Dp, gap: Dp): Dp =
    (outerRadius - gap).coerceAtLeast(0.dp)

/** 按钮中心到卡片边缘的实际距离。 */
internal fun buttonCenterInset(buttonSize: Dp, edgePadding: Dp): Dp = buttonSize / 2 + edgePadding

/**
 * 快捷消息面板的完整高度。
 *
 * 面板底边与输入栏卡片底边对齐，卡片会盖住最下方 [cardHeight] 那一段，
 * 因此在卡片顶部之上露出的部分正好是 [ChatInputMetrics.QuickPanelMaxHeight]。
 *
 * [availableAboveCard] 是卡片顶部之上真正可用的空间（已扣掉状态栏与安全间距），
 * 实际露出高度取它与 512dp 的较小值，避免面板顶到状态栏上。
 */
internal fun quickPanelHeight(
    cardHeight: Dp,
    availableAboveCard: Dp = ChatInputMetrics.QuickPanelMaxHeight,
): Dp = minOf(availableAboveCard, ChatInputMetrics.QuickPanelMaxHeight) + cardHeight

/**
 * 模型选择按钮的最大宽度。
 *
 * 以输入栏卡片最窄的情况测算：卡片最窄宽度扣掉两侧边距、
 * 左右按钮组与自身的间距，剩下的空间就是它能占的上限。
 * 这样屏幕变宽时按钮不会无限拉长，文字也不会跟着抖动。
 */
internal fun modelChipMaxWidth(): Dp {
    val reserve = ChatInputMetrics.EdgePadding * 2 +
        ChatInputMetrics.ButtonSize +                       // 左侧快捷消息按钮
        ChatInputMetrics.ButtonSize * 2 + ChatInputMetrics.SegmentGap + // 右侧按钮组
        ChatInputMetrics.ModelChipGap
    return (ChatInputMetrics.QuickPanelMinWidth - reserve).coerceAtLeast(0.dp)
}

/** 滚动区上边缘：标题底部再留 [ChatInputMetrics.QuickPanelTitleGap]。 */
internal fun quickPanelScrollTop(): Dp =
    ChatInputMetrics.QuickPanelTitleInset +
        ChatInputMetrics.QuickPanelTitleHeight +
        ChatInputMetrics.QuickPanelTitleGap

/**
 * 文本可用最大宽度：按面板最窄宽度测算。
 *
 * 面板与卡片等宽，屏幕越宽面板越宽；若不设上限，
 * 长度临界的内容会在宽度变化时反复换行或突然出现省略号，看起来像「乱动」。
 * 这里统一按最窄面板算出一个固定上限，宽度变化只影响右侧留白。
 */
internal fun quickItemTextMaxWidth(): Dp = ChatInputMetrics.QuickPanelMinWidth -
    ChatInputMetrics.QuickPanelListPadding * 2 -
    ChatInputMetrics.QuickItemTitleInset * 2

/** 副标题再让出相对主标题的缩进。 */
internal fun quickItemSubtitleMaxWidth(): Dp =
    quickItemTextMaxWidth() - ChatInputMetrics.QuickItemSubtitleIndent

/**
 * 发送按钮的三种视觉状态。
 *
 * - [Toggled]：输入框有内容，等待发送；容器混入主色，图标转主色。
 * - [Disabled]：无内容且未运行，图标压暗。
 * - [Error]：运行中且无内容，此时点击是中止；容器混入错误色。
 *
 * 状态切换时容器色与图标色都做渐变，图标本身纵向滚动替换。
 */
internal enum class SendVisual { Toggled, Disabled, Error }

/** 视觉状态由行为状态派生。 */
internal fun sendVisualFor(action: PrimaryAction): SendVisual = when (action) {
    PrimaryAction.SEND -> SendVisual.Toggled
    PrimaryAction.STOP -> SendVisual.Error
    PrimaryAction.DISABLED -> SendVisual.Disabled
}

/**
 * 快捷选项按钮的圆角：与面板同心圆，再按按钮高度收敛。
 *
 * 同心圆给出 24 − 8 = 16dp；按钮高 58dp 时高度不再是约束，
 * 因此实际半径就是 16dp。高度若降到 32dp 以下才会被高度截断。
 */
internal fun quickItemRadius(): Dp = concentricInnerRadius(
    ChatInputMetrics.CardRadius,
    ChatInputMetrics.QuickPanelListPadding,
).coerceAtMost(ChatInputMetrics.QuickItemHeight / 2)

internal object ChatInputTags {
    const val FIELD = "chat_input"
    const val SEND = "chat_send_button"
    const val MORE = "chat_more_button"
    const val QUICK = "chat_quick_message_button"
    const val QUICK_PANEL = "chat_quick_message_panel"
    const val QUICK_PANEL_SCRIM = "chat_quick_message_scrim"
    const val EDIT_CLOSE = "chat_edit_close"
    const val EDIT_PANEL = "chat_edit_panel"
    const val MODEL_BUTTON = "chat_model_button"
    const val RECORD = "chat_record_button"
    const val INTERJECT = "chat_interject_button"
    const val FULLSCREEN = "chat_fullscreen_button"
    fun sheetItem(index: String) = "chat_sheet_item_$index"
    const val SHEET_CLOSE = "chat_sheet_close"
    const val SHEET_SCRIM = "chat_sheet_scrim"
    const val SHEET = "chat_sheet_a"
    const val CONTEXT_WARNING = "chat_context_warning"
    const val QUEUE_MESSAGE = "chat_queue_message"
    const val MORE_TOOLS_FAB = "chat_more_tools_fab"

    fun quickItem(index: Int): String = "chat_quick_message_$index"
}

/** 当前打开的 sheet 来源。多套样式按用途区分，同一时刻只开一个。 */
internal enum class SheetKind { None, More, Model }

/**
 * 一套 sheet 的几何规格。
 *
 * 目前只实装了 [SheetStyleA]；B 与 C 是占位，几何暂与 A 相同，
 * 差异留给后续设计稿。把规格抽出来，是为了让「选样式」这件事
 * 从调用点就能表达，而不是将来再改一遍签名。
 */
@Immutable
data class SheetSpec(
    /** 用于区分与测试。 */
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

/** 样式 A：已实装，圆角 32dp、56dp 选项。 */
internal val SheetStyleA = SheetSpec(
    id = "A",
    radius = ChatInputMetrics.SheetRadius,
    padding = ChatInputMetrics.SheetPadding,
    itemGap = ChatInputMetrics.SheetItemGap,
    itemPadding = ChatInputMetrics.SheetItemPadding,
    itemMinHeight = ChatInputMetrics.SheetItemMinHeight,
    iconSize = ChatInputMetrics.SheetIconSize,
    iconRadius = ChatInputMetrics.SheetIconRadius,
    iconGlyphSize = ChatInputMetrics.SheetIconGlyphSize,
    iconGap = ChatInputMetrics.SheetIconGap,
    sectionTitleSize = ChatInputMetrics.SheetSectionTitleSize,
    sectionGap = ChatInputMetrics.SheetSectionGap,
    sectionTitleGap = ChatInputMetrics.SheetSectionTitleGap,
)

/** 样式 B：占位。`更多` 用它，几何先跟 A 一致。 */
internal val SheetStyleB = SheetStyleA.copy(id = "B")

/** 样式 C：占位。`模型选择` 用它，几何先跟 A 一致。 */
internal val SheetStyleC = SheetStyleA.copy(id = "C")
