package lll.agent.wfadnf.ui.chat.input

import androidx.compose.runtime.Immutable
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.lerp
import androidx.compose.ui.unit.sp

/**
 * 进度量统一夹到 0..1，NaN 视为 0。
 *
 * `Float.coerceIn` 对 NaN 两个比较都是 false，会原样把 NaN 返回；
 * 一个 NaN 传进 Dp 乘法会把整条尺寸链污染成 NaN，布局直接塌掉。
 * 所有吃「进度」的函数都过这一道，防御策略保持一致。
 */
private fun progress01(value: Float): Float =
    if (value.isNaN()) 0f else value.coerceIn(0f, 1f)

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
    /** 有图标时，主标题与它左侧图标之间留 8dp；为 null 时主标题直接贴左内边距。 */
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

/**
 * 右组当前宽度：可见按钮 + 它们之间的 [ChatInputGeometry.ButtonGap]，按进度连续缩放。
 *
 * 三个 reveal 各自夹在 0..1：传进越界或 NaN 的进度只当作「全隐藏 / 全显现」，
 * 不会算出负宽度（邻居 `outerEdgeFactors` 也是这么夹的，两处防御策略一致）。
 * 结果因此恒在「一颗按钮」到「四颗按钮 + 三个间隔」之间。
 */
internal fun rightGroupWidth(reveal: RightGroupReveal): Dp {
    val interject = progress01(reveal.interject)
    val record = progress01(reveal.record)
    val send = progress01(reveal.send)
    val visible = 1f + interject + record + send
    val gaps = interject + record + send
    return ChatInputGeometry.ButtonSize * visible +
        ChatInputGeometry.ButtonGap * gaps
}

/**
 * 输入框左右边距向展开态收拢的进度：整体推迟到 [ChatInputGeometry.FieldSlideStart] 之后。
 *
 * 文字带与按钮带要到 morph ≥ 0.615 才垂直分离（算式在 `ChatInputBar` 的 `LeftButtonGroup` 处）。
 * 在那之前输入框左沿不能往左走 —— 收起态那颗 40dp 的 chip 圆正压在文字带的高度上，
 * 文字左沿一往左走就钻到圆的底下被盖住（实测约 90ms、最多 40dp）。
 *
 * 纯函数，夹到 0..1；morph 为 NaN 时当 0（与其它进度函数一致）。
 */
internal fun fieldSlideProgress(morph: Float): Float {
    val start = ChatInputGeometry.FieldSlideStart
    return progress01((morph - start) / (1f - start))
}

/**
 * 模型 chip 展开后的最大宽度。
 *
 * 左组是「更多 + 模型 chip」，右组是若干按钮；chip 展开到距右组左边缘
 * 一个 [ChatInputGeometry.ButtonGap] 处停下，右组变宽（录音、插话、发送出现）时
 * chip 实时收窄，永不重叠。
 *
 * 三档返回值：
 * - **0dp**：连一颗圆都放不下，调用方据此把 chip 隐藏掉。
 *   这里以前是 `coerceAtLeast(ButtonSize)`：窄窗口下剩余宽度算出来是负数
 *   （例：80dp 卡宽 + 4 颗按钮 → −90.24dp），被抬成 30.72dp 后 chip 反而比可用空间还宽，
 *   压到右组上。0dp 才是「没地方」的正确答案。
 * - **[ChatInputGeometry.ButtonSize]**：放得下圆、但展开后文字区不足
 *   [ChatInputGeometry.ModelChipMinLabelWidth]。保持圆形 —— 之前只有 0 / 可用宽度两档，
 *   窄窗口下模型入口会整颗消失，而右组最宽（正在跑 + 录音 + 排队）的时候
 *   恰恰最想看模型名。
 * - **可用宽度**：正常展开。
 *
 * @param cardWidth 卡片外宽（已扣屏幕边距）。
 * @param rightWidth 右组当前实际宽度。
 */
internal fun modelChipMaxWidth(cardWidth: Dp, rightWidth: Dp): Dp {
    val inner = cardWidth - ChatInputGeometry.CardEdgePadding * 2
    val leftFixed = ChatInputGeometry.ButtonSize + ChatInputGeometry.ButtonGap
    val reserved = leftFixed + ChatInputGeometry.ButtonGap + rightWidth
    val available = inner - reserved
    // 展开后文字区至少要有这么宽，否则只是一条「两个 dp 文字 + 省略号」的缝。
    val minLabeled = ChatInputGeometry.ButtonSize +
        ChatInputGeometry.ModelChipTextEndInset +
        ChatInputGeometry.ModelChipMinLabelWidth
    return when {
        // 连一颗按钮（chip 收起态就是一颗圆）都放不下时按「没地方」处理。
        available < ChatInputGeometry.ButtonSize -> 0.dp
        // 放得下圆、但展开后文字不够宽：保持圆形。
        // 返回 ButtonSize 而不是 0 —— 之前二值化，窄窗口下模型入口会整颗消失，
        // 而「正在跑、最想看模型名」的时候恰好就是右组最宽的时候。
        available < minLabeled -> ChatInputGeometry.ButtonSize
        else -> available
    }
}

/**
 * 输入框高度上限：卡片顶边不能越过状态栏下 [ChatInputGeometry.StatusBarGap]。
 *
 * 卡片高度 = chrome（见 [cardChrome]）+ 输入框高度，
 * 卡片底边距屏幕底 = 底部占用（IME / 导航栏 + inset），
 * 所以输入框上限 = 屏幕高 − 状态栏 − 安全距 − 底部占用 − chrome。
 */
internal fun fieldMaxHeight(
    screenHeight: Dp,
    statusBarHeight: Dp,
    bottomOccupied: Dp,
): Dp = (
    screenHeight - statusBarHeight - ChatInputGeometry.StatusBarGap - bottomOccupied -
        ChatInputGeometry.ExpandedChromeHeight
    ).coerceAtLeast(ChatInputGeometry.FieldMinHeight)

// ── 形态与卡片 ──────────────────────────────────────────────────

/**
 * 卡片高度里除去输入框的那一截（chrome）。
 *
 * 收起态 = 上下各一个 [ChatInputGeometry.CardEdgePadding]；
 * 展开态 = [ChatInputGeometry.ExpandedChromeHeight]；中间按 [morph] 线性插值。
 *
 * 这是「几何是进度的纯函数」的入口：调用方只交出进度，不再自己插值边距。
 *
 * @param morph 0 = 收起，1 = 展开；越界夹取，NaN 视为 0。
 */
internal fun cardChrome(morph: Float): Dp = lerp(
    ChatInputGeometry.CardEdgePadding * 2,
    ChatInputGeometry.ExpandedChromeHeight,
    progress01(morph),
)

/**
 * 卡片高度 = chrome + 输入框高度。
 *
 * 输入框高度是唯一的外部输入（实测高度，已夹在 [fieldMaxHeight] 以内），
 * 卡片高度由它和 [morph] 推导，不反过来约束输入框。
 */
internal fun cardHeight(morph: Float, fieldHeight: Dp): Dp = cardChrome(morph) + fieldHeight

// ── 抽屉 ────────────────────────────────────────────────────────

/** 抽屉顶边能到哪：状态栏下沿再留 [ChatInputGeometry.StatusBarGap]。 */
internal fun drawerTopLimit(statusBarHeight: Dp): Dp =
    statusBarHeight + ChatInputGeometry.StatusBarGap

/**
 * 卡片顶边之上真正可用的空间。
 *
 * 抽屉底边与卡片底边对齐，卡片自己占掉 [cardHeight] 那一段，
 * 所以可用高度 = 屏幕可用总高 − 卡片高。屏幕可用总高以 [ceiling]（[drawerTopLimit]）为上限。
 *
 * 卡片比整屏可用高度还高时返回 0dp 而不是负数——负高度会让抽屉翻到卡片下面去。
 *
 * @param cardBottomFromScreen 卡片底边距屏幕底的距离（IME / 导航栏 + inset）。
 * @param ceiling 卡片顶边能到达的最高位置。
 */
internal fun drawerAvailableAboveCard(
    screenHeight: Dp,
    cardBottomFromScreen: Dp,
    cardHeight: Dp,
    ceiling: Dp,
): Dp {
    val total = (screenHeight - cardBottomFromScreen - ceiling).coerceAtLeast(cardHeight)
    return (total - cardHeight).coerceAtLeast(0.dp)
}

/**
 * 抽屉露在卡片上方的高度。
 *
 * 编辑中恒为一条标题的高度（[ChatInputGeometry.editDrawerReveal]，随字号走：
 * 标题行高会变大，露出的高度必须跟着长，否则标题底边会被后画的卡片盖住），
 * 与屏幕高低无关；普通抽屉取可用空间与 [ChatInputGeometry.DrawerMaxReveal] 的较小值。
 *
 * [fontScale] 由调用点从 `LocalDensity.current.fontScale` 读进来 —— 这一层保持纯函数，
 * 不为了取字号把行为层变回 @Composable（上一轮刚把这里纯函数化，
 * 单测也不用起组合）。默认 1f 就是设计值。
 */
internal fun drawerReveal(
    availableAboveCard: Dp,
    editing: Boolean,
    fontScale: Float = 1f,
): Dp =
    if (editing) {
        ChatInputGeometry.editDrawerReveal(fontScale)
    } else {
        minOf(availableAboveCard.coerceAtLeast(0.dp), ChatInputGeometry.DrawerMaxReveal)
    }

/**
 * 卡片栈高度 = 卡片高 + 露出高度 × 进度。
 *
 * progress = 0 时正好等于卡片高（抽屉完全收在卡片后面），
 * progress = 1 时等于 cardHeight + reveal。越界夹取，NaN 视为 0。
 */
internal fun drawerStackHeight(cardHeight: Dp, reveal: Dp, progress: Float): Dp =
    cardHeight + reveal * progress01(progress)

/**
 * 当前应当显示哪个抽屉。
 *
 * 优先级：编辑中 > 触发词 > 手动（快捷消息）> 收起。
 * 从 composable 里的 `when { }` 搬出来，是为了让这条顺序能单独测。
 *
 * [manual] 只认 [DrawerSource.Quick]：其余值（None / Trigger / Editing）都不算「手动打开」，
 * 否则调用方传错一个枚举就能盖过触发词。
 */
internal fun resolveDrawerSource(
    editing: Boolean,
    trigger: MenuTrigger?,
    manual: DrawerSource,
): DrawerSource = when {
    editing -> DrawerSource.Editing
    trigger != null -> DrawerSource.Trigger
    manual == DrawerSource.Quick -> DrawerSource.Quick
    else -> DrawerSource.None
}

/**
 * 粘性来源：收起动画期间保持上一份来源，进度归零才换成当前值。
 *
 * 没有这一层，关闭编辑中时 `editing` 先变 false、抽屉内容会瞬跳成空列表
 * （「暂无快捷消息」）再收起。
 *
 * 正在打开时（[resolved] 非 None）以 [resolved] 为准：这一帧要显示的就是新内容，
 * 粘住的只可能是「正在关掉的那一份」。上一份来源为 [DrawerSource.None] 时
 * 没有可粘的东西，同样跟随 [resolved]，避免「刚打开却显示空内容」。
 *
 * @param resolved 这一帧解析出来的来源。
 * @param last 上一份非空来源，由调用方在 [resolved] 非 None 时更新。
 * @param progress 抽屉展开进度。
 */
internal fun stickyDrawerSource(
    resolved: DrawerSource,
    last: DrawerSource,
    progress: Float,
): DrawerSource = when {
    progress01(progress) <= 0f -> resolved
    resolved != DrawerSource.None -> resolved
    last != DrawerSource.None -> last
    else -> resolved
}

/**
 * 选项卡里文字的可用宽度。
 *
 * 主副标题共用一条右边界：按钮右边缘再向左 16dp。
 * 有图标时再扣掉图标与它右侧的 8dp。
 *
 * [endReserve] 是文字右侧额外被占掉的宽度（队列行右侧并着两个动作按钮）。
 * 扣减统一放在函数里做并夹到 0：调用方在外面再减一次会算出负数，
 * widthIn(max = 负数) 被 Compose 夹成 0，文字一个字都不画。
 *
 * 左边距取 [ChatInputGeometry.DrawerTabTitleTop]（16dp，选项卡真实的左内边距），
 * 之前用 [ChatInputGeometry.DrawerPadding]（8dp），上限会算宽 8dp。
 */
internal fun drawerTabTextMaxWidth(
    cardWidth: Dp,
    hasIcon: Boolean,
    endReserve: Dp = 0.dp,
): Dp {
    val inner = cardWidth - ChatInputGeometry.DrawerPadding * 2
    val left = ChatInputGeometry.DrawerTabTitleTop +
        if (hasIcon) {
            ChatInputGeometry.DrawerTabIconSize + ChatInputGeometry.DrawerTabIconGap
        } else {
            0.dp
        }
    return (
        inner - left - ChatInputGeometry.DrawerTabTextEndInset - endReserve
        ).coerceAtLeast(0.dp)
}

// ── 触发词（带光标）──────────────────────────────────────────────

/**
 * 光标前 token 的起始下标：从光标往回找到第一个空白为止。
 *
 * 有选区时「光标」取选区右端（[TextRange.max]）：那是用户已经写到的地方，
 * 这样无论从哪个方向选，结果都一样。
 */
private fun triggerTokenStart(text: String, selection: TextRange): Int {
    var start = selection.max.coerceIn(0, text.length)
    while (start > 0 && !text[start - 1].isWhitespace()) start--
    return start
}

/**
 * 光标前的那一个 token：从光标往回找到第一个空白为止。
 *
 * 只看光标前，因为光标后面的文字是用户已经写好的内容，
 * 触发词判定与回填都不该碰它。
 */
internal fun triggerTokenBeforeCaret(value: TextFieldValue): String {
    val text = value.text
    val caret = value.selection.max.coerceIn(0, text.length)
    return text.substring(triggerTokenStart(text, value.selection), caret)
}

/**
 * 光标前的 token 是否由触发符号开头；是则返回对应 [MenuTrigger]。
 *
 * 只认 token 首字符，所以正文里的 @ 或 / 不会误触（`a@b` 不是触发词）。
 * 已经选完的 `@src/Main.kt` 仍然返回触发器——「选完不重开」是 Bar 的
 * dismissedToken 职责，这里保持纯函数，不记任何历史。
 */
internal fun menuTriggerFor(value: TextFieldValue): MenuTrigger? {
    val token = triggerTokenBeforeCaret(value)
    if (token.isEmpty()) return null
    return MenuTrigger.entries.firstOrNull { it.symbol == token.first() }
}

/**
 * 用「符号 + 选中的候选项」替换光标前那个 token，光标落在插入内容末尾。
 *
 * 光标之后的文本原样保留：`帮我看 @src 然後` 在 `@src` 后选 `src/Main.kt`
 * 得到 `帮我看 @src/Main.kt 然後`，而不是把「然後」一起吃掉。
 *
 * 有选区时以选区右端为「光标」：被替换的区间从 token 开头一直到光标，
 * 选区方向不影响结果，选区右侧文本仍然原样保留。
 *
 * token 没有触发符号时（抽屉正在收起、文本已经被改掉的竞态）只插入不替换：
 * 那个 token 是用户自己打的字，吞掉它比多打一个字符糟得多。
 */
internal fun insertTriggerSelection(value: TextFieldValue, selection: String): TextFieldValue {
    val text = value.text
    val caret = value.selection.max.coerceIn(0, text.length)
    val tokenStart = triggerTokenStart(text, value.selection)
    val token = text.substring(tokenStart, caret)
    val symbol = token.firstOrNull()
        ?.takeIf { ch -> MenuTrigger.entries.any { it.symbol == ch } }
    val start = if (symbol == null) caret else tokenStart
    val inserted = if (symbol == null) selection else symbol + selection
    val newText = text.substring(0, start) + inserted + text.substring(caret)
    return TextFieldValue(newText, TextRange(start + inserted.length))
}

/**
 * 追加快捷消息：当前为空则直接放，否则保证之间有一个换行；光标落在末尾。
 *
 * 判空用 [String.isEmpty] 而不是 isBlank：用户手打的空白是他写的内容，不能当没写。
 * 已经以换行结尾时不再补第二个，否则连点两条快捷消息会多出一行空白。
 */
internal fun appendQuickMessage(value: TextFieldValue, addition: String): TextFieldValue {
    val current = value.text
    val appended = when {
        current.isEmpty() -> addition
        current.endsWith('\n') -> current + addition
        else -> current + '\n' + addition
    }
    return TextFieldValue(appended, TextRange(appended.length))
}

/**
 * 预警文字：默认显示百分比，调用方也可以直接给一段自定义文字。
 *
 * NaN 显示 `—`：`Float.coerceIn` 对 NaN 两个比较都是 false，会原样返回 NaN，
 * 而 `(NaN).toInt()` 是 0，于是「算不出来」被显示成「0%」——那是谎报，比留白更糟。
 */
internal fun warningPercentLabel(progress: Float): String {
    if (progress.isNaN()) return "—"
    return "${(progress.coerceIn(0f, 1f) * 100).toInt()}%"
}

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
    const val CONTEXT_WARNING = "chat_context_warning"
    const val QUEUE_CARD = "chat_queue_card"
    const val MORE_TOOLS_FAB = "chat_more_tools_fab"
    const val EDIT_SHIELD = "chat_edit_shield"
    const val SHEET = "chat_sheet"
    const val SHEET_CLOSE = "chat_sheet_close"

    fun drawerTab(index: Int): String = "chat_drawer_tab_$index"

    /** FAB 展开菜单里的一行。与 [drawerTab] 分开，否则两处会撞同一个 tag。 */
    fun fabTab(index: Int): String = "chat_fab_tab_$index"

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

/** 一套 Sheet 的内容排版规格。形状统一走 [SheetShape]，这里不再管圆角。 */
@Immutable
internal data class SheetSpec(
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

/** 样式 A：底部面板的内容排版。形状由 [SheetShape] 统一决定（官方 CornerExtraLargeTop）。 */
internal val SheetStyleA = SheetSpec(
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
