package lll.agent.wfadnf.ui.chat.input

import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * 输入栏的全部几何常量，是整个组件的单一事实源。
 *
 * 所有数字都由三条原始设定推导出来，别的地方只准引用这里的名字：
 *
 * ```
 * 卡片圆角半径 32dp
 * 卡片内边距   8dp
 * 按钮边长     48dp  ← 半径 32 − 8 = 24，直径即 48（同心圆）
 * ```
 *
 * 收起态高度 64dp 也是推出来的：圆角直径 = 2 × 32 = 64，
 * 恰好等于 8 + 48 + 8，于是收起时卡片本身就是一段胶囊。
 */
internal object ChatInputGeometry {

    // ── 卡片 ──────────────────────────────────────────────────────

    /** 卡片圆角半径；收起态直径 64dp，正好是收起态高度。 */
    val CardRadius = 32.dp

    /** 卡片内边距：边缘到内部组件（按钮）的距离。 */
    val CardEdgePadding = 8.dp

    /** 描边粗细，向外画（不占内边距）。 */
    val CardStrokeWidth = 2.dp

    /** 收起态卡片高度：圆角直径，也是 8 + 48 + 8。 */
    val CollapsedCardHeight: Dp = CardRadius * 2

    // ── 按钮 ──────────────────────────────────────────────────────

    /** 按钮边长；同心圆推导：2 × (32 − 8) = 48。 */
    val ButtonSize = 48.dp

    /** 按钮朝外那侧的圆角半径，与卡片同心：32 − 8 = 24。 */
    val ButtonOuterRadius: Dp = CardRadius - CardEdgePadding

    /** 按钮朝内那侧的圆角半径（方角）。 */
    val ButtonInnerRadius = 4.dp

    /** 同一组内相邻按钮之间的边距。 */
    val ButtonGap = 2.dp

    /** 按钮内图标边长。 */
    val ButtonIconSize = 24.dp

    /** 按下时图标的缩放比例。 */
    const val PressIconScale = 0.92f

    /** Toggle 态容器混入主色的比例。 */
    const val ToggleTintAlpha = 0.16f

    // ── 屏幕边距 ──────────────────────────────────────────────────

    /** 收起态：左 / 右 / 下三边到屏幕的距离。 */
    val CollapsedScreenInset = 24.dp

    /** 展开且键盘唤起：左 / 右 / 下缩到 8dp。 */
    val ExpandedScreenInset = 8.dp

    /** 全屏态四周统一 8dp。 */
    val FullscreenScreenInset = 8.dp

    /** 抽屉卡片顶端与状态栏下沿之间必须保留的距离。 */
    val StatusBarGap = 8.dp

    // ── 输入框 ────────────────────────────────────────────────────

    /** 输入框最小高度：一行文字也撑成 48dp，与按钮带同高。 */
    val FieldMinHeight = 48.dp

    /** 输入框文字区最大高度，超出后内部滚动。 */
    val FieldMaxHeight = 128.dp

    /** 展开态输入框左边距（相对卡片外边缘）。 */
    val FieldExpandedStart = 16.dp

    /** 展开态输入框上边距（相对卡片外边缘）。 */
    val FieldExpandedTop = 12.dp

    /** 展开态输入框右边距全屏按钮的距离。 */
    val FieldExpandedEnd = 8.dp

    /** 展开态输入框下边距底部按钮的距离。 */
    val FieldExpandedBottom = 12.dp

    /** 收起态输入框与左右按钮组各留的边距。 */
    val FieldCollapsedGap = 4.dp

    /** 输入文字字号与行高。 */
    val FieldTextSize: TextUnit = 16.sp
    val FieldLineHeight: TextUnit = 24.sp

    /** 展开态输入框右边缘到卡片右边缘的距离：全屏按钮 + 两侧 8dp。 */
    val FieldExpandedEndTotal: Dp = CardEdgePadding + ButtonSize + FieldExpandedEnd

    /** 展开态输入框下边缘到卡片下边缘的距离：底边距 + 按钮带。 */
    val FieldExpandedBottomTotal: Dp = CardEdgePadding + ButtonSize + FieldExpandedBottom

    /** 卡片高度里除去输入框之外的那一截：12 + 12 + 48 + 8 = 80。 */
    val ExpandedChromeHeight: Dp = FieldExpandedTop + FieldExpandedBottomTotal

    /**
     * 展开态卡片高度上限：80 + 128 = 208。
     *
     * 你给的 192 是按「128 + 收起态 64」算的，但那 64 里有 8dp 上下边距
     * 在展开态被 12dp 取代，所以真正的上限是 208。按你的选择取 208。
     */
    val ExpandedCardMaxHeight: Dp = ExpandedChromeHeight + FieldMaxHeight

    // ── 抽屉卡片 ──────────────────────────────────────────────────

    /** 抽屉内边距。 */
    val DrawerPadding = 8.dp

    /** 抽屉内选项卡之间的间距。 */
    val DrawerTabGap = 8.dp

    /** 选项卡高度：16 + 16 + 4 + 12 + 16 = 64。 */
    val DrawerTabHeight = 64.dp

    /** 选项卡圆角：与卡片同心，32 − 8 = 24。 */
    val DrawerTabRadius: Dp = CardRadius - DrawerPadding

    /** 抽屉在卡片顶边之上最多露出的高度。 */
    val DrawerMaxReveal = 512.dp

    /** 选项卡图标边长（无背景）。 */
    val DrawerTabIconSize = 24.dp

    /** 主标题距选项卡上边距。 */
    val DrawerTabTitleTop = 16.dp

    /** 主标题高度（= 字号）。 */
    val DrawerTabTitleHeight = 16.dp

    val DrawerTabTitleSize: TextUnit = 16.sp

    /** 主标题与副标题之间的上下边距。 */
    val DrawerTabSubtitleGap = 4.dp

    /** 副标题高度（= 字号）。 */
    val DrawerTabSubtitleHeight = 12.dp

    val DrawerTabSubtitleSize: TextUnit = 12.sp

    /** 两行文字右侧必须留出的空白：文字最远只能到「按钮右边缘 − 16dp」。 */
    val DrawerTabTextEndInset = 16.dp

    /** 有图标时，主标题左边距图标右边的距离。 */
    val DrawerTabIconGap = 8.dp

    /** 抽屉滚动区底边与卡片顶边之间的距离。 */
    val DrawerContentGapToCard = 8.dp

    /** 浮动卡片（FAB / 队列）最大高度。 */
    val FloatingCardMaxHeight = 384.dp

    // ── 编辑中 ────────────────────────────────────────────────────

    /** 「编辑中」标题距抽屉左上边距。 */
    val EditHeaderInset = 16.dp

    /** 「编辑中」标题高度（= 字号）。 */
    val EditHeaderHeight = 16.dp

    val EditHeaderTitleSize: TextUnit = 16.sp

    /** 标题底边与输入栏卡片顶边之间的距离。 */
    val EditHeaderGapToCard = 16.dp

    /** 关闭按钮的可点区边长，与标题同高。 */
    val EditCloseSize = 16.dp

    /** 「编辑中」抽屉在卡片上方露出的高度：16 + 16 + 16 = 48。 */
    val EditDrawerReveal: Dp = EditHeaderInset + EditHeaderHeight + EditHeaderGapToCard

    // ── 上下文预警 ────────────────────────────────────────────────

    /** 预警条与卡片顶边之间的距离。 */
    val WarningGapToCard = 8.dp

    /** 预警条内边距。 */
    val WarningPadding = 4.dp

    /** 轨道厚度。 */
    val WarningTrackThickness = 4.dp

    /** 进度条与右侧文字之间的边距。 */
    val WarningTextGap = 8.dp

    /** 文字部分高度（= 字号）。 */
    val WarningTextHeight = 12.dp

    val WarningTextSize: TextUnit = 12.sp

    /** 文字部分最大宽度，超出省略。 */
    val WarningTextMaxWidth = 128.dp

    /** 整条预警行的高度：文字 12 + 上下各 4 = 20。 */
    val WarningRowHeight: Dp = WarningTextHeight + WarningPadding * 2

    /** 占用超过这个比例换成警示色。 */
    const val WarningCautionThreshold = 0.7f

    /** 占用超过这个比例换成错误色。 */
    const val WarningCriticalThreshold = 0.9f

    // ── 队列消息卡片 ──────────────────────────────────────────────

    val QueueCardPadding = 4.dp
    val QueueCardRadius = 24.dp

    /** 卡片标题「消息队列」的高度（= 字号）。 */
    val QueueCardTitleHeight = 8.dp

    val QueueCardTitleSize: TextUnit = 8.sp

    /** 队列消息与更多工具 FAB 之间的边距。 */
    val QueueCardGapToFab = 8.dp

    /** 单条消息右侧动作按钮的边长。 */
    val QueueActionSize = 24.dp

    val QueueActionIconSize = 16.dp

    // ── 更多工具 FAB ──────────────────────────────────────────────

    val FabRadius = 12.dp

    /** 图标与文字之间的常规边距，也用于 FAB 与队列卡片。 */
    val ContentGap = 8.dp
}

/** 更多工具 FAB 的预设尺寸。尺寸、图标、圆角半径都跟着一起变。 */
enum class MoreToolsFabSize(val size: Dp, val iconSize: Dp) {
    Small(48.dp, 24.dp),
    Medium(60.dp, 32.dp),
    Big(72.dp, 48.dp),
}

/** 按钮在拼接组里的位置，决定四个角各自用外缘半径还是内缘半径。 */
internal enum class ButtonSlot {
    /** 独占：四角都用外缘半径，也就是一颗完整的圆。 */
    SINGLE,

    /** 组内第一个：左侧圆，右侧收窄。 */
    START,

    /** 组内中间：四角都收窄。 */
    MIDDLE,

    /** 组内最后一个：右侧圆，左侧收窄。 */
    END,
}

internal fun ButtonSlot.outerStart(): Float = when (this) {
    ButtonSlot.SINGLE, ButtonSlot.START -> 1f
    else -> 0f
}

internal fun ButtonSlot.outerEnd(): Float = when (this) {
    ButtonSlot.SINGLE, ButtonSlot.END -> 1f
    else -> 0f
}

/** 按组内可见按钮数量重算槽位；只剩一个时它独占整组。 */
internal fun slotForIndex(index: Int, visibleCount: Int): ButtonSlot = when {
    visibleCount <= 1 -> ButtonSlot.SINGLE
    index <= 0 -> ButtonSlot.START
    index >= visibleCount - 1 -> ButtonSlot.END
    else -> ButtonSlot.MIDDLE
}

/**
 * 按兄弟按钮的可见进度，算出某个按钮两端的外缘系数。
 *
 * 用连续系数而不是槽位枚举，是为了让组尾转移时圆角能插值，
 * 而不是在某一帧突然从内圆角跳成外圆角。
 */
internal fun outerEdgeFactors(before: List<Float>, after: List<Float>): Pair<Float, Float> {
    fun product(list: List<Float>) =
        list.fold(1f) { acc, progress -> acc * (1f - progress.coerceIn(0f, 1f)) }
    return product(before) to product(after)
}

/**
 * 同心圆内半径：外半径减去间距。间距大于半径时退化为 0（直角）。
 */
internal fun concentricInnerRadius(outerRadius: Dp, gap: Dp): Dp =
    (outerRadius - gap).coerceAtLeast(0.dp)
