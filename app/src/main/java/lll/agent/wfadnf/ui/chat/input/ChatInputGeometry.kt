package lll.agent.wfadnf.ui.chat.input

import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * 输入栏的全部几何常量，是整个组件的单一事实源。
 *
 * 基准设计（100%）：
 * ```
 * 卡片圆角半径 32dp
 * 卡片内边距   8dp
 * 按钮边长     48dp  ← 半径 32 − 8 = 24，直径即 48（同心圆）
 * ```
 *
 * 实际尺寸按 [Scale] 收到 64%：屏幕边距保持原值不动，
 * 卡片、按钮、圆角、间距、抽屉、预警条全部等比缩小，
 * 圆角仍按同心圆重新推导，所以比例关系不变。
 *
 * 文字不跟着等比缩：10.24sp 已经读不清了。标题类保底 13sp、辅助类保底 10sp，
 * 容器高度按「边距 + 实际文字高度」重算，因此比严格的 64% 略高几 dp。
 */
internal object ChatInputGeometry {

    /** 整体缩放比例。屏幕边距不受影响，见下方的 [CollapsedScreenInset] 等。 */
    const val Scale = 0.64f

    // ── 卡片 ──────────────────────────────────────────────────────

    /** 卡片圆角半径；收起态直径即收起态高度。 */
    val CardRadius: Dp = 32.dp * Scale

    /** 卡片内边距：边缘到内部组件（按钮）的距离。 */
    val CardEdgePadding: Dp = 8.dp * Scale

    /** 描边粗细，向外画（不占内边距）。 */
    val CardStrokeWidth: Dp = 2.dp * Scale

    /** 收起态卡片高度：圆角直径，也是「内边距 × 2 + 按钮」。 */
    val CollapsedCardHeight: Dp = CardRadius * 2

    // ── 按钮 ──────────────────────────────────────────────────────

    /** 按钮边长；同心圆推导：2 × (圆角半径 − 内边距)。 */
    val ButtonSize: Dp = (CardRadius - CardEdgePadding) * 2

    /** 按钮朝外那侧的圆角半径，与卡片同心。 */
    val ButtonOuterRadius: Dp = CardRadius - CardEdgePadding

    /** 按钮朝内那侧的圆角半径（方角）。 */
    val ButtonInnerRadius: Dp = 4.dp * Scale

    /** 同一组内相邻按钮之间的边距。 */
    val ButtonGap: Dp = 2.dp * Scale

    /** 按钮内图标边长。 */
    val ButtonIconSize: Dp = 24.dp * Scale

    /** 模型 chip 展开后，文字右侧到按钮边缘的距离。 */
    val ModelChipTextEndInset: Dp = 8.dp * Scale

    /** 按下时图标的缩放比例。 */
    const val PressIconScale = 0.92f

    /** Toggle 态容器混入主色的比例。 */
    const val ToggleTintAlpha = 0.16f

    // ── 屏幕边距（不缩放）────────────────────────────────────────

    /** 收起态：左 / 右 / 下三边到屏幕的距离。 */
    val CollapsedScreenInset = 32.dp

    /** 展开且键盘唤起：左 / 右 / 下缩到 8dp。 */
    val ExpandedScreenInset = 8.dp

    /** 全屏态四周统一 8dp。 */

    /** 抽屉卡片顶端与状态栏下沿之间必须保留的距离。 */
    val StatusBarGap = 8.dp

    // ── 输入框 ────────────────────────────────────────────────────

    /** 输入框最小高度：一行文字也撑成一颗按钮高。 */
    val FieldMinHeight: Dp = ButtonSize

    /**
     * 输入框文字区最大高度的**兜底值**。
     *
     * 实际运行时用 [fieldMaxHeight]，按屏幕高、状态栏、底部占用算出来
     * （卡片顶边不能越过状态栏下 8dp）。这里只给测试与无窗口环境兜底。
     *
     * 取消了「全屏输入」这个独立状态机，把它的高度并进展开态上限：
     * 形态只剩「收起 ↔ 展开」两种，过渡路径从 N² 降到 1 条。
     */
    val FieldMaxHeight: Dp = 700.dp

    /** 展开态输入框左边距（相对卡片外边缘）。 */
    val FieldExpandedStart: Dp = 16.dp * Scale

    /** 展开态输入框上边距（相对卡片外边缘）。 */
    val FieldExpandedTop: Dp = 12.dp * Scale

    /** 展开态输入框右边距（相对卡片外边缘），与左边距对称。 */
    val FieldExpandedEnd: Dp = FieldExpandedStart

    /** 展开态输入框下边距底部按钮的距离。 */
    val FieldExpandedBottom: Dp = 12.dp * Scale

    /** 收起态输入框与左右按钮组各留的边距。 */
    val FieldCollapsedGap: Dp = 4.dp * Scale

    /**
     * 输入文字字号与行高。
     *
     * 16sp 等比缩到 10.24sp 读不清，这里保底 14sp；
     * 行高按 1.4 倍给，收起态一行正好落在按钮高度里。
     */
    val FieldTextSize: TextUnit = 14.sp
    val FieldLineHeight: TextUnit = 20.sp

    /**
     * 展开态输入框右边缘到卡片右边缘的距离：按钮带 + 边距。
     *
     * 按钮行横跨整个卡片宽度，所以右侧必须留出按钮带，
     * 否则输入框会压到发送按钮上。全屏按钮移除后不再多留一个按钮位。
     */
    val FieldExpandedEndTotal: Dp = CardEdgePadding + ButtonSize + FieldExpandedEnd

    /** 展开态输入框下边缘到卡片下边缘的距离：底边距 + 按钮带。 */
    val FieldExpandedBottomTotal: Dp = CardEdgePadding + ButtonSize + FieldExpandedBottom

    /** 卡片高度里除去输入框之外的那一截。 */
    val ExpandedChromeHeight: Dp = FieldExpandedTop + FieldExpandedBottomTotal

    /** 展开态卡片高度上限：chrome + 输入框上限。 */
    val ExpandedCardMaxHeight: Dp = ExpandedChromeHeight + FieldMaxHeight

    // ── 抽屉卡片 ──────────────────────────────────────────────────

    /** 抽屉内边距。 */
    val DrawerPadding: Dp = 8.dp * Scale

    /** 抽屉内选项卡之间的间距。 */
    val DrawerTabGap: Dp = 8.dp * Scale

    /** 选项卡圆角：与卡片同心。 */
    val DrawerTabRadius: Dp = CardRadius - DrawerPadding

    /** 选项卡图标边长（无背景）。 */
    val DrawerTabIconSize: Dp = 24.dp * Scale

    /** 主标题距选项卡上边距。 */
    val DrawerTabTitleTop: Dp = 16.dp * Scale

    /** 主标题字号与高度。 */
    val DrawerTabTitleSize: TextUnit = 13.sp
    val DrawerTabTitleHeight: Dp = 13.dp

    /** 主标题与副标题之间的上下边距。 */
    val DrawerTabSubtitleGap: Dp = 4.dp * Scale

    /** 副标题字号与高度。 */
    val DrawerTabSubtitleSize: TextUnit = 10.sp
    val DrawerTabSubtitleHeight: Dp = 10.dp

    /** 选项卡高度：上边距 + 两行 + 下边距。 */
    val DrawerTabHeight: Dp =
        DrawerTabTitleTop + DrawerTabTitleHeight + DrawerTabSubtitleGap +
            DrawerTabSubtitleHeight + DrawerTabTitleTop

    /** 两行文字右侧必须留出的空白。 */
    val DrawerTabTextEndInset: Dp = 16.dp * Scale

    /** 有图标时，主标题左边距图标右边的距离。 */
    val DrawerTabIconGap: Dp = 8.dp * Scale

    /** 抽屉滚动区底边与卡片顶边之间的距离。 */
    val DrawerContentGapToCard: Dp = 8.dp * Scale

    /** 抽屉在卡片顶边之上最多露出的高度。 */
    val DrawerMaxReveal: Dp = 512.dp * Scale

    /** 浮动卡片（FAB / 队列）最大高度。 */
    val FloatingCardMaxHeight: Dp = 384.dp


    // ── 编辑中 ────────────────────────────────────────────────────

    /** 「编辑中」标题距抽屉左上边距。 */
    val EditHeaderInset: Dp = 16.dp * Scale

    /** 「编辑中」标题字号与高度。 */
    val EditHeaderTitleSize: TextUnit = 13.sp
    val EditHeaderHeight: Dp = 13.dp

    /** 标题底边与输入栏卡片顶边之间的距离。 */
    val EditHeaderGapToCard: Dp = 16.dp * Scale

    /** 关闭按钮的可点区边长，与标题同高。 */
    val EditCloseSize: Dp = EditHeaderHeight

    /** 「编辑中」抽屉在卡片上方露出的高度。 */
    val EditDrawerReveal: Dp = EditHeaderInset + EditHeaderHeight + EditHeaderGapToCard

    // ── 上下文预警（附属区，不随输入栏缩放）──────────────────────

    /** 预警条与卡片顶边之间的距离。 */
    val WarningGapToCard: Dp = 8.dp

    /** 预警条内边距。 */
    val WarningPadding: Dp = 4.dp

    /** 轨道厚度。 */
    val WarningTrackThickness: Dp = 4.dp

    /** 波浪峰峰值上限（振幅的两倍）。别用满整行高度，否则波浪太夸张。 */
    val WarningWaveAmplitude: Dp = 8.dp

    /** 进度条与右侧文字之间的边距。 */
    val WarningTextGap: Dp = 8.dp

    /** 文字字号与高度。 */
    val WarningTextSize: TextUnit = 12.sp
    val WarningTextHeight: Dp = 12.dp

    /** 文字部分最大宽度，超出省略。 */
    val WarningTextMaxWidth: Dp = 128.dp

    /** 整条预警行的高度：文字 + 上下内边距。 */
    val WarningRowHeight: Dp = WarningTextHeight + WarningPadding * 2

    /** 占用超过这个比例换成警示色。 */
    const val WarningCautionThreshold = 0.7f

    /** 占用超过这个比例换成错误色。 */
    const val WarningCriticalThreshold = 0.9f

    // ── 队列消息卡片（附属区，不随输入栏缩放）────────────────────

    /** 内边距。 */
    val QueueCardPadding = 8.dp

    /** 圆角。 */
    val QueueCardRadius = 8.dp

    /** 卡片标题「消息队列」的字号与高度。 */
    val QueueCardTitleSize: TextUnit = 10.sp
    val QueueCardTitleHeight: Dp = 10.dp

    /** 队列消息与更多工具 FAB 之间的边距。 */
    val QueueCardGapToFab: Dp = 8.dp

    /** 单条消息右侧动作按钮的边长。 */
    val QueueActionSize: Dp = 28.dp

    val QueueActionIconSize: Dp = 16.dp

    /** 联结样式：外侧圆角 4dp，内侧 1dp，两按钮间距 2dp。 */
    val QueueActionOuterRadius: Dp = 4.dp
    val QueueActionInnerRadius: Dp = 1.dp
    val QueueActionGap: Dp = 2.dp

    /** 两个动作按钮合起来占的宽度。 */
    val QueueActionBlockWidth: Dp = QueueActionSize * 2 + QueueActionGap

    // ── 更多工具 FAB（附属区，不随输入栏缩放）────────────────────

    val FabRadius: Dp = 12.dp

    /** 图标与文字之间的常规边距。 */
    val ContentGap: Dp = 8.dp
}

/** 更多工具 FAB 的预设尺寸。圆角恒为 [ChatInputGeometry.FabRadius]。 */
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

/** 同心圆内半径：外半径减去间距。间距大于半径时退化为 0（直角）。 */
internal fun concentricInnerRadius(outerRadius: Dp, gap: Dp): Dp =
    (outerRadius - gap).coerceAtLeast(0.dp)

