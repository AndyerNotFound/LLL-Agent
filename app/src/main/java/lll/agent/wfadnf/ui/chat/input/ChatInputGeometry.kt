package lll.agent.wfadnf.ui.chat.input

import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * 输入栏的全部几何常量，是整个组件的单一事实源。
 *
 * ## 基准
 * ```
 * 卡片圆角半径 24dp
 * 卡片内边距   4dp
 * 按钮边长     40dp  ← 半径 24 − 4 = 20，直径即 40（同心圆）
 * ```
 * 所有尺寸都直接用 dp 写在这个基准上，没有任何整体缩放系数：
 * 圆角、内边距、按钮之间靠同心圆推导维持比例，改基准只改这三处。
 *
 * 40dp 是 M3 small FAB / chip 那一档，比 48dp 触控下限小一档：这是「紧凑优先」的取舍，
 * 视觉上明显比 48dp 的输入栏小一圈。要找回 48dp 命中区需要把视觉与命中区分开，
 * 而拼接按钮的设计会让 48 命中区叠在 40 视觉上、相邻按钮之间豁大缝，得重新设计按钮布局。
 *
 * ## 文字
 * 字号与行高走 Material 3 字阶（bodyLarge 16/24、labelLarge 14/20、labelMedium 12/16），
 * 不参与几何推导，也不会跟着卡片尺寸缩。
 *
 * ## `*Height` 的语义
 * 带 `Height` 后缀的 dp 常量是**该行文字在 fontScale = 1 时的行高**，
 * 只用来做布局推导（例如 [DrawerTabHeight]）。
 * 调用方不要用 `Modifier.height(...)` 把文字框死在这个值上，
 * 应使用 `Modifier.heightIn(min = ...)`：系统放大字号时行高会变大，
 * 写死 height 会裁字。
 */
internal object ChatInputGeometry {

    // ── 卡片 ──────────────────────────────────────────────────────

    /** 卡片圆角半径；收起态直径即收起态高度。 */
    val CardRadius: Dp = 24.dp

    /** 卡片内边距：边缘到内部组件（按钮）的距离。 */
    val CardEdgePadding: Dp = 4.dp

    /** 描边粗细，向外画（不占内边距）。 */
    val CardStrokeWidth: Dp = 2.dp

    /**
     * 收起态卡片高度：圆角直径，也是「内边距 × 2 + 按钮」。
     *
     * 仅供测试与推导校验，不参与运行时测量：运行时的高度由
     * [ButtonSize] / [CardEdgePadding] 现算。
     */
    val CollapsedCardHeight: Dp = CardRadius * 2

    // ── 按钮 ──────────────────────────────────────────────────────

    /** 按钮边长；同心圆推导：2 × (圆角半径 − 内边距) = 40dp。 */
    val ButtonSize: Dp = (CardRadius - CardEdgePadding) * 2

    /** 按钮朝外那侧的圆角半径，与卡片同心。 */
    val ButtonOuterRadius: Dp = CardRadius - CardEdgePadding

    /** 按钮朝内那侧的圆角半径（方角）。 */
    val ButtonInnerRadius: Dp = 4.dp

    /** 同一组内相邻按钮之间的边距。 */
    val ButtonGap: Dp = 2.dp

    /** 按钮内图标边长。 */
    val ButtonIconSize: Dp = 24.dp

    /** 模型 chip 展开后，文字右侧到按钮边缘的距离。 */
    val ModelChipTextEndInset: Dp = 8.dp

    /**
     * 模型 chip 展开后，文字区至少要有的宽度。
     *
     * 低于它就不展开：12sp 下 32dp 约两个半全角字，再窄就只剩省略号，
     * 看起来像渲染坏了。调用方（[modelChipMaxWidth]）在这种情况下返回
     * [ButtonSize]，chip 保持一颗圆 —— 圆本身还点得动，模型入口不会消失。
     */
    val ModelChipMinLabelWidth: Dp = 32.dp

    /** 按下时图标的缩放比例。 */
    const val PressIconScale = 0.92f

    /** Toggle 态容器混入主色的比例。 */
    const val ToggleTintAlpha = 0.16f

    // ── 屏幕边距（版面骨架）──────────────────────────────────────

    /** 收起态：左 / 右 / 下三边到屏幕的距离。 */
    val CollapsedScreenInset: Dp = 32.dp

    /** 展开且键盘唤起：左 / 右 / 下缩到 8dp。 */
    val ExpandedScreenInset: Dp = 8.dp

    /** 抽屉卡片顶端与状态栏下沿之间必须保留的距离。 */
    val StatusBarGap: Dp = 8.dp

    // ── 输入框 ────────────────────────────────────────────────────

    /** 输入框最小高度：一行文字也撑成一颗按钮高。 */
    val FieldMinHeight: Dp = ButtonSize

    /**
     * 输入框文字区最大高度的**兜底值**。
     *
     * 实际运行时用 [fieldMaxHeight]，按屏幕高、状态栏、底部占用算出来
     * （卡片顶边不能越过状态栏下 8dp）。这里只给测试与无窗口环境兜底。
     *
     * 输入框没有「撑满整屏」这种独立形态：形态只有「收起 ↔ 展开」两种，
     * 展开态的输入框在这个上限内随内容长高，卡片高度同步推导。
     */
    val FieldMaxHeight: Dp = 700.dp

    /** 展开态输入框左边距（相对卡片外边缘）。 */
    val FieldExpandedStart: Dp = 16.dp

    /** 展开态输入框上边距（相对卡片外边缘）。 */
    val FieldExpandedTop: Dp = 12.dp

    /** 展开态输入框右边距（相对卡片外边缘），与左边距对称。 */
    val FieldExpandedEnd: Dp = FieldExpandedStart

    /** 展开态输入框下边距底部按钮的距离。 */
    val FieldExpandedBottom: Dp = 12.dp

    /** 收起态输入框与左右按钮组各留的边距。 */
    val FieldCollapsedGap: Dp = 4.dp

    /**
     * 输入框左右边距开始向展开态收拢的 morph 阈值。
     *
     * 文字带与按钮带要到 morph ≥ 0.615 才垂直分离（算式写在 `ChatInputBar` 的
     * `LeftButtonGroup` 那里），这里取 0.62 留一点余量。在那之前输入框的左沿不能
     * 往左走：收起态那颗 40dp 的 chip 圆正压在文字带的高度上，文字左沿一往左走
     * 就会钻到圆的底下被盖住。
     *
     * 所以水平滑动整体推迟到这个阈值之后；此前输入框保持收起态的左右边距。
     * 收起方向同理：morph 掉回 0.615 以下时文字已经回到收起态的边距，
     * 圆再压上来也碰不到字。
     */
    val FieldSlideStart: Float = 0.62f

    /**
     * 输入文字字号与行高：M3 bodyLarge（16sp / 24sp）。
     *
     * 24sp 行高正好落在一颗按钮（40dp）里还能留出上下各 8dp。
     */
    val FieldTextSize: TextUnit = 16.sp
    val FieldLineHeight: TextUnit = 24.sp

    /**
     * 展开态输入框右边缘到卡片右边缘的距离：按钮带 + 边距。
     *
     * 按钮行横跨整个卡片宽度，所以右侧必须留出按钮带，
     * 否则输入框会压到发送按钮上。
     */
    val FieldExpandedEndTotal: Dp = CardEdgePadding + ButtonSize + FieldExpandedEnd

    /** 展开态输入框下边缘到卡片下边缘的距离：底边距 + 按钮带。 */
    val FieldExpandedBottomTotal: Dp = CardEdgePadding + ButtonSize + FieldExpandedBottom

    /** 卡片高度里除去输入框之外的那一截。 */
    val ExpandedChromeHeight: Dp = FieldExpandedTop + FieldExpandedBottomTotal

    // ── 抽屉卡片 ──────────────────────────────────────────────────

    /** 抽屉内边距。 */
    val DrawerPadding: Dp = 8.dp

    /** 抽屉内选项卡之间的间距。 */
    val DrawerTabGap: Dp = 8.dp

    /** 选项卡圆角：与卡片同心。 */
    val DrawerTabRadius: Dp = CardRadius - DrawerPadding

    /** 选项卡图标边长（无背景）。 */
    val DrawerTabIconSize: Dp = 24.dp

    /** 主标题距选项卡上边距。 */
    val DrawerTabTitleTop: Dp = 16.dp

    /**
     * 主标题字号与行高：M3 labelLarge（14sp / 20sp）。
     *
     * [DrawerTabTitleHeight] 是 fontScale = 1 时的行高，
     * 只用于 [DrawerTabHeight] 推导；调用方应用 heightIn(min = …) 而非固定 height。
     */
    val DrawerTabTitleSize: TextUnit = 14.sp
    val DrawerTabTitleLineHeight: TextUnit = 20.sp
    val DrawerTabTitleHeight: Dp = 20.dp

    /** 主标题与副标题之间的上下边距。 */
    val DrawerTabSubtitleGap: Dp = 4.dp

    /**
     * 副标题字号与行高：M3 labelMedium（12sp / 16sp）。
     *
     * [DrawerTabSubtitleHeight] 同上，是 fontScale = 1 的假设。
     */
    val DrawerTabSubtitleSize: TextUnit = 12.sp
    val DrawerTabSubtitleLineHeight: TextUnit = 16.sp
    val DrawerTabSubtitleHeight: Dp = 16.dp

    /** 选项卡高度：上边距 + 两行 + 下边距。 */
    val DrawerTabHeight: Dp =
        DrawerTabTitleTop + DrawerTabTitleHeight + DrawerTabSubtitleGap +
            DrawerTabSubtitleHeight + DrawerTabTitleTop

    /** 两行文字右侧必须留出的空白。 */
    val DrawerTabTextEndInset: Dp = 16.dp

    /** 有图标时，主标题左边距图标右边的距离。 */
    val DrawerTabIconGap: Dp = 8.dp

    /** 抽屉滚动区底边与卡片顶边之间的距离。 */
    val DrawerContentGapToCard: Dp = 8.dp

    /** 抽屉在卡片顶边之上最多露出的高度。 */
    val DrawerMaxReveal: Dp = 512.dp

    /** 浮动卡片（FAB / 队列）最大高度。 */
    val FloatingCardMaxHeight: Dp = 384.dp

    // ── 编辑中 ────────────────────────────────────────────────────

    /** 「编辑中」标题距抽屉左上边距。 */
    val EditHeaderInset: Dp = 16.dp

    /**
     * 「编辑中」标题字号与行高：M3 labelLarge（14sp / 20sp）。
     *
     * [EditHeaderHeight] 是 fontScale = 1 时的行高，
     * 调用方（标题行与关闭按钮）应用 heightIn(min = …) 而非固定 height。
     */
    val EditHeaderTitleSize: TextUnit = 14.sp
    val EditHeaderLineHeight: TextUnit = 20.sp
    val EditHeaderHeight: Dp = 20.dp

    /** 标题底边与输入栏卡片顶边之间的距离。 */
    val EditHeaderGapToCard: Dp = 16.dp

    /**
     * 按字号求「编辑中」抽屉露出高度。
     *
     * 标题行高按 fontScale 放大（20sp 行高 = 20dp × fontScale），
     * 再叠上标题距顶边与标题底边到卡片的间距；
     * 字号小于 1 时不低于设计值。
     *
     * 纯函数：字号由调用点从 `LocalDensity` 读，这里不碰组合，
     * 几何层保持「只有常量与纯函数」。
     */
    fun editDrawerReveal(fontScale: Float): Dp {
        val titleHeight = maxOf(EditHeaderHeight, EditHeaderHeight * fontScale)
        return EditHeaderInset + titleHeight + EditHeaderGapToCard
    }

    // ── 上下文预警（附属区，与输入栏基准无关）────────────────────

    /** 预警条与卡片顶边之间的距离。 */
    val WarningGapToCard: Dp = 8.dp

    /** 预警条内边距。 */
    val WarningPadding: Dp = 4.dp

    /** 轨道厚度。 */
    val WarningTrackThickness: Dp = 4.dp

    /** 进度条与右侧文字之间的边距。 */
    val WarningTextGap: Dp = 8.dp

    /**
     * 文字字号与行高：M3 labelMedium（12sp / 16sp）。
     *
     * [WarningTextHeight] 是 fontScale = 1 时的行高；
     * 调用方应用 heightIn(min = …) 而非固定 height，避免放大字号时裁字。
     */
    val WarningTextSize: TextUnit = 12.sp
    val WarningTextLineHeight: TextUnit = 16.sp
    val WarningTextHeight: Dp = 16.dp

    /** 文字部分最大宽度，超出省略。 */
    val WarningTextMaxWidth: Dp = 128.dp

    /** 整条预警行的高度：文字 + 上下内边距。 */
    val WarningRowHeight: Dp = WarningTextHeight + WarningPadding * 2

    /** 占用超过这个比例换成警示色。 */
    const val WarningCautionThreshold = 0.7f

    /** 占用超过这个比例换成错误色。 */
    const val WarningCriticalThreshold = 0.9f

    // ── 队列消息卡片（附属区，与输入栏基准无关）──────────────────

    /** 内边距。 */
    val QueueCardPadding = 8.dp

    /** 圆角。 */
    val QueueCardRadius = 8.dp

    /**
     * 卡片标题「消息队列」的字号与行高：M3 labelMedium（12sp / 16sp）。
     *
     * [QueueCardTitleHeight] 是 fontScale = 1 时的行高；
     * 调用方应用 heightIn(min = …) 而非固定 height。
     */
    val QueueCardTitleSize: TextUnit = 12.sp
    val QueueCardTitleLineHeight: TextUnit = 16.sp
    val QueueCardTitleHeight: Dp = 16.dp

    /** 标题与计数之间的间距。 */
    val QueueCardTitleGap: Dp = 4.dp

    /**
     * 收起态装下「标题 + 计数」两行所需的最小高度。
     *
     * 上下内边距 + 标题行高 + 间距 + 计数行高。
     * 卡片比它矮时，收起态那根 Column（开了 clipToBounds）会把计数那行裁掉：
     * 高度只有 40dp 时内容区剩 24dp，标题吃掉 16、间距吃掉 4，
     * 计数行只剩 4dp，放大字号时整行都看不见。
     */
    val QueueCardContentMinHeight: Dp =
        QueueCardPadding * 2 + QueueCardTitleHeight * 2 + QueueCardTitleGap

    /** 队列消息与更多工具 FAB 之间的边距。 */
    val QueueCardGapToFab: Dp = 8.dp

    /** 单条消息右侧动作按钮的边长；48dp 是 Material 3 的触控下限。 */
    val QueueActionSize: Dp = 48.dp

    /** 动作按钮内图标边长。 */
    val QueueActionIconSize: Dp = 20.dp

    /** 联结样式：外侧圆角 4dp，内侧 1dp，两按钮间距 2dp。 */
    val QueueActionOuterRadius: Dp = 4.dp
    val QueueActionInnerRadius: Dp = 1.dp
    val QueueActionGap: Dp = 2.dp

    /** 两个动作按钮合起来占的宽度。 */
    val QueueActionBlockWidth: Dp = QueueActionSize * 2 + QueueActionGap
}

/** 更多工具 FAB 的预设尺寸档，取 Material 3 的 FAB 规格。 */
enum class MoreToolsFabSize(val size: Dp, val iconSize: Dp, val radius: Dp) {
    /** M3 small FAB：40dp。 */
    Small(40.dp, 24.dp, 12.dp),

    /** M3 regular FAB：56dp。 */
    Medium(56.dp, 24.dp, 16.dp),

    /** M3 large FAB：96dp。 */
    Big(96.dp, 36.dp, 28.dp),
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
 *
 * 每颗兄弟按钮贡献 `1 − progress`（进度夹在 0..1），全乘起来即这一端的系数：
 * 组里任何一颗完全显现，这一端就是直角（0）。
 */
internal fun outerEdgeFactors(before: List<Float>, after: List<Float>): Pair<Float, Float> {
    fun product(list: List<Float>) =
        list.fold(1f) { acc, progress -> acc * (1f - progress.coerceIn(0f, 1f)) }
    return product(before) to product(after)
}
