package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.LocalIndication
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.Handyman
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalMinimumInteractiveComponentSize
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.ripple
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Matrix
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathMeasure
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.progressBarRangeInfo
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.lerp as dpLerp
import androidx.compose.ui.zIndex
import kotlinx.coroutines.delay
import lll.agent.wfadnf.R

/**
 * 队列里的一条待发消息。
 *
 * 只是数据；输入栏不持有队列本身，回填与删除都由调用方完成。
 */
@Immutable
data class QueuedMessage(
    val id: String,
    val content: String,
)

/** 上下文预警条的设置项。 */
@Immutable
data class ContextWarningSpec(
    val visible: Boolean = false,
    /** 占用比例 0..1。 */
    val progress: Float = 0f,
    /** 自定义文字；为 null 时显示百分比。 */
    val label: String? = null,
    val tint: Color = Color.Unspecified,
)

/** 更多工具 FAB 的设置项。 */
@Immutable
data class MoreToolsFabSpec(
    val visible: Boolean = false,
    val size: MoreToolsFabSize = MoreToolsFabSize.Small,
)

/** 卡片上方附属区的完整状态。 */
@Immutable
data class InputAuxState(
    val warning: ContextWarningSpec = ContextWarningSpec(),
    val queued: List<QueuedMessage> = emptyList(),
    val moreTools: MoreToolsFabSpec = MoreToolsFabSpec(),
)

/** 附属区的交互出口，统一成一个回调。 */
sealed interface InputAuxEvent {
    /** 点了预警条。 */
    data object WarningClick : InputAuxEvent

    /** 点了更多工具。 */
    data object MoreToolsClick : InputAuxEvent

    /** 点了队列卡片（展开/收起）。 */
    data object QueueClick : InputAuxEvent

    /** 点了卡片以外的区域。 */
    data object Dismiss : InputAuxEvent

    /** 在更多工具菜单里选了一项。 */
    data class ToolSelected(val item: InputMenuItem) : InputAuxEvent

    /** 把某条消息回填到输入框（编辑）。 */
    data class EditQueued(val message: QueuedMessage) : InputAuxEvent

    /** 从队列里删掉某条（取消）。 */
    data class CancelQueued(val message: QueuedMessage) : InputAuxEvent
}

/** 按占用比例决定颜色：过半转警示，接近满转错误。 */
@Composable
internal fun warningTint(spec: ContextWarningSpec): Color = when {
    spec.tint != Color.Unspecified -> spec.tint
    spec.progress >= ChatInputGeometry.WarningCriticalThreshold ->
        MaterialTheme.colorScheme.error

    spec.progress >= ChatInputGeometry.WarningCautionThreshold ->
        MaterialTheme.colorScheme.tertiary

    else -> MaterialTheme.colorScheme.primary
}

/**
 * 上下文预警行。
 *
 * 左侧进度条、右侧文字，中间 8dp；文字限宽 128dp，超出省略。
 */
@Composable
internal fun ContextWarningRow(
    spec: ContextWarningSpec,
    running: Boolean,
    modifier: Modifier = Modifier,
) {
    val progress by animateFloatAsState(
        targetValue = spec.progress.coerceIn(0f, 1f),
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "warningProgress",
    )
    // 振幅目标直接读**离散**的 spec.progress，不拿上面那个动画值当目标：
    // 目标是动画值的话 tween 会每帧重起，永远追不上。
    // 归一化与官方 WavyProgressIndicatorDefaults.indicatorAmplitude 一致：
    // progress ≤ 10% 或 ≥ 95% 时收平成直线，否则满振幅。
    val amplitude by animateFloatAsState(
        targetValue = if (running) AuxProgressTokens.amplitudeFor(spec.progress) else 0f,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "warningAmplitude",
    )
    // 不同状态（正常/警示/错误）的颜色变化用渐变过渡，不突变
    val tint by animateColorAsState(
        targetValue = warningTint(spec),
        animationSpec = chatInputTween(ChatInputTime.COLOR),
        label = "warningTint",
    )
    val label = spec.label ?: warningPercentLabel(spec.progress)

    Row(
        modifier = modifier
            .fillMaxWidth()
            // heightIn(min = …) 而不是 height(…)：放大字号时行高能长，不裁字
            .heightIn(min = ChatInputGeometry.WarningRowHeight)
            .padding(horizontal = ChatInputGeometry.WarningPadding)
            .testTag(ChatInputTags.CONTEXT_WARNING),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IntegratedProgressIndicator(
            progress = progress,
            amplitude = amplitude,
            tint = tint,
            modifier = Modifier.weight(1f),
        )
        Spacer(Modifier.width(ChatInputGeometry.WarningTextGap))
        Text(
            text = label,
            modifier = Modifier
                .heightIn(min = ChatInputGeometry.WarningTextHeight)
                .widthIn(max = ChatInputGeometry.WarningTextMaxWidth),
            fontSize = ChatInputGeometry.WarningTextSize,
            lineHeight = ChatInputGeometry.WarningTextLineHeight,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

/**
 * 波浪进度条的官方规格常量。
 *
 * 这里逐条对应 material3 的 `LinearProgressIndicatorTokens` / `ProgressIndicatorTokens`，
 * 因为 `LinearWavyProgressIndicator` 要到 1.5.0-beta01 才有，1.3.1 上拿不到：
 * - `TrackThickness`      = 4dp（轨道厚度，复用 [ChatInputGeometry.WarningTrackThickness]）
 * - `ActiveWaveAmplitude` = 3dp（单侧振幅；官方容器 10dp、描边 4dp，
 *   二次曲线控制点 6dp，峰值正好是控制点的一半 = 3dp）
 * - `StopSize`            = 4dp（末端圆点直径）
 * - `TrackActiveSpace`    = 4dp（活动段与轨道之间的缺口）
 * - `ActiveWaveWavelength`= 40dp
 */
private object AuxProgressTokens {
    /** 单侧振幅，官方 `ActiveWaveAmplitude`。 */
    val WaveAmplitude: Dp = 3.dp

    /** 末端 stop indicator 直径，官方 `StopSize`。 */
    val StopSize: Dp = 4.dp

    /** 活动段头部到轨道的缺口，官方 `TrackActiveSpace`。 */
    val TrackActiveSpace: Dp = 4.dp

    /** 波长，官方 `ActiveWaveWavelength`。 */
    val Wavelength: Dp = 40.dp

    /**
     * 容器高度：2 × 振幅 + 描边。
     *
     * 与官方 `LinearContainerHeight`（LargeHeight = 10dp）同一个推导，
     * 也是「控制点高度 = 容器高 − 描边宽」能落到 6dp 的前提。
     */
    val ContainerHeight: Dp = WaveAmplitude * 2 + ChatInputGeometry.WarningTrackThickness

    /** 一个波长走一秒，与官方 `waveSpeed = wavelength` 等价。 */
    const val CYCLE_MILLIS = 1000

    /** 官方 `indicatorAmplitude`：≤ 10% 或 ≥ 95% 时收平，否则满振幅。 */
    fun amplitudeFor(progress: Float): Float {
        val value = progress.coerceIn(0f, 1f)
        return if (value <= 0.1f || value >= 0.95f) 0f else 1f
    }
}

/**
 * 一体化的进度指示器（Material 3 determinate linear wavy 的移植版）。
 *
 * 绘制流程照搬官方 `LinearWavyProgressModifiers.kt` 的 determinate 分支：
 * ```
 * updateFullPaths   → 一条覆盖整宽的完整波形路径（振幅永远按最大值画）
 * updateDrawPaths   → 用 PathMeasure 截出 [0, progress] 段，再按 amplitude 做 Y 缩放
 *                    同时在截断处把 track 挖出缺口
 * drawStopIndicator → 末端 4dp 圆点
 * ```
 * 与官方一致的三处细节：
 * - **track 是被挖掉缺口的路径**，不是一条贯穿的直线：活动段头部留
 *   `TrackActiveSpace` + 两侧半个描边宽的空白；
 * - 波浪是**进度条本身的形状**（Stroke 描这条路径），不是叠在填充里的装饰；
 * - 振幅按官方归一化，收平时退化成一条直线。
 *
 * 与官方不同的只有一处：这里没有 indeterminate / handoff 那套状态机，
 * 只有 determinate。所以每帧只跑一个 `Animatable` 的相位，且**只在
 * amplitude > 0 时才跑**（静止态不推进任何帧）。
 */
@Composable
private fun IntegratedProgressIndicator(
    progress: Float,
    amplitude: Float,
    tint: Color,
    modifier: Modifier = Modifier,
) {
    // 官方 ProgressIndicatorTokens.TrackColor = secondaryContainer
    val trackColor = MaterialTheme.colorScheme.secondaryContainer
    val strokeWidthPx = with(LocalDensity.current) {
        ChatInputGeometry.WarningTrackThickness.toPx()
    }
    val wavelengthPx = with(LocalDensity.current) { AuxProgressTokens.Wavelength.toPx() }
    val gapSizePx = with(LocalDensity.current) { AuxProgressTokens.TrackActiveSpace.toPx() }
    val stopSizePx = with(LocalDensity.current) { AuxProgressTokens.StopSize.toPx() }
    val stroke = remember(strokeWidthPx) {
        Stroke(width = strokeWidthPx, cap = StrokeCap.Round)
    }
    // 路径与 PathMeasure 都缓存下来：原来每帧 new 一套，静止时也在跑
    val painter = remember { WaveProgressPainter() }
    // 语义里要的是稳定值，不在 semantics lambda 里读动画状态
    val progressValue = progress.coerceIn(0f, 1f)

    // 波浪相位：只在振幅 > 0 时推进。
    // 用 LaunchedEffect(key) 驱动 Animatable，而不是条件调用
    // rememberInfiniteTransition —— 后者一旦组合就常驻，隐藏时也每帧刷。
    val waveOffset = remember { Animatable(0f) }
    val waveActive = amplitude > 0f
    LaunchedEffect(waveActive) {
        if (!waveActive) {
            waveOffset.snapTo(0f)
            return@LaunchedEffect
        }
        // 一个波长走一秒；infiniteRepeatable 自己负责回卷，不需要外层 while。
        // 测试环境的 InfiniteAnimationPolicy 会用 CancellationException 停掉它，
        // 那就是「取消这个 effect」，不需要额外处理。
        waveOffset.animateTo(
            targetValue = 1f,
            animationSpec = infiniteRepeatable(
                animation = tween(
                    durationMillis = AuxProgressTokens.CYCLE_MILLIS,
                    easing = LinearEasing,
                ),
                repeatMode = RepeatMode.Restart,
            ),
        )
    }

    Canvas(
        modifier = modifier
            .height(AuxProgressTokens.ContainerHeight)
            // Canvas 没有语义，TalkBack 读不到进度；补上进度范围。
            // mergeDescendants 与官方 LinearWavyProgressIndicator 一致，
            // 让整条被读成一个「进度 xx%」节点而不是散开的子节点。
            .semantics(mergeDescendants = true) {
                progressBarRangeInfo = ProgressBarRangeInfo(
                    current = progressValue,
                    range = 0f..1f,
                )
            },
    ) {
        painter.draw(
            scope = this,
            progress = progress,
            amplitude = amplitude,
            waveOffset = waveOffset.value,
            color = tint,
            trackColor = trackColor,
            stroke = stroke,
            strokeWidthPx = strokeWidthPx,
            wavelengthPx = wavelengthPx,
            gapSizePx = gapSizePx,
            stopSizePx = stopSizePx,
        )
    }
}

/**
 * 波浪进度条的绘制缓存。
 *
 * 对应官方 `LinearProgressDrawingCache`，但只保留 determinate 需要的部分：
 * 完整波形只在（尺寸 / 波长 / 描边宽 / 是否收平）变化时重建，
 * 每帧只重算「截哪一段 + track 的缺口」。所有 [Path] / [PathMeasure] / [Matrix]
 * 都在构造时建好、复用，绘制过程中零分配。
 */
private class WaveProgressPainter {
    private val fullPath = Path()
    private val pathMeasure = PathMeasure()
    private val trackPath = Path()
    private val progressPath = Path()
    private val matrix = Matrix()

    private var cachedSize: Size = Size.Unspecified
    private var cachedWavelengthPx = -1f
    private var cachedStrokeWidthPx = -1f
    private var cachedFlat = false

    /** PathMeasure 长度 ÷ 路径实际宽度；收平时为 1，起伏时 > 1。 */
    private var progressPathScale = 1f

    fun draw(
        scope: DrawScope,
        progress: Float,
        amplitude: Float,
        waveOffset: Float,
        color: Color,
        trackColor: Color,
        stroke: Stroke,
        strokeWidthPx: Float,
        wavelengthPx: Float,
        gapSizePx: Float,
        stopSizePx: Float,
    ) {
        val size = scope.size
        if (size.width <= 0f || size.height <= 0f || strokeWidthPx <= 0f) return

        // 收平与起伏是两种完全不同的路径形状；官方也只在「振幅由零变非零或反过来」
        // 时重建完整路径，中间值靠 Matrix 的 Y 缩放。
        val flat = amplitude <= 0f
        updateFullPath(size, wavelengthPx, flat, strokeWidthPx)

        val halfHeight = size.height / 2f
        // 圆头描边两端各要半个描边宽，否则会被裁掉
        val capWidth = if (size.height > size.width) 0f else strokeWidthPx / 2f
        val maxX = maxOf(capWidth, size.width - capWidth)

        val barTail = 0f
        val barHead = progress.coerceIn(0f, 1f) * size.width

        // 进度刚起步时缺口先收窄，否则圆头没地方画
        val adjustedGap =
            if (barHead < capWidth) 0f else minOf(barHead - capWidth, gapSizePx)
        val activeVisible = barHead >= capWidth

        val adjustedHead = barHead.coerceIn(capWidth, maxX)
        val adjustedTail = barTail.coerceIn(capWidth, maxX)

        progressPath.rewind()
        val hasProgress = adjustedHead > adjustedTail
        if (hasProgress) {
            // 收平时不做相位偏移，波形不移动
            val waveShift = if (flat) 0f else waveOffset * wavelengthPx
            pathMeasure.getSegment(
                startDistance = (adjustedTail + waveShift) * progressPathScale,
                stopDistance = (adjustedHead + waveShift) * progressPathScale,
                destination = progressPath,
            )
            matrix.reset()
            matrix.translate(
                x = if (waveShift > 0f) -waveShift else 0f,
                y = (1f - amplitude) * halfHeight,
            )
            if (amplitude != 1f) matrix.scale(y = amplitude)
            progressPath.transform(matrix)
        }

        // track：从右往左画，遇到活动段就把缺口留出来
        val spacing = if (activeVisible) adjustedGap + capWidth * 2 else adjustedGap
        trackPath.rewind()
        var nextEndTrackOffset = size.width - capWidth
        trackPath.moveTo(nextEndTrackOffset, halfHeight)
        if (nextEndTrackOffset > adjustedHead + spacing) {
            trackPath.lineTo(maxOf(capWidth, adjustedHead + spacing), halfHeight)
        }
        if (barHead > barTail) {
            nextEndTrackOffset = maxOf(capWidth, adjustedTail - spacing)
            trackPath.moveTo(nextEndTrackOffset, halfHeight)
        }
        if (nextEndTrackOffset > capWidth) {
            trackPath.lineTo(capWidth, halfHeight)
        }

        // 与官方一致：RTL 下整体翻转 180°，进度从右往左长
        scope.rotate(
            degrees = if (scope.layoutDirection == LayoutDirection.Ltr) 0f else 180f,
        ) {
            drawPath(path = trackPath, color = trackColor, style = stroke)
            if (hasProgress) {
                drawPath(path = progressPath, color = color, style = stroke)
            }
            drawStopIndicator(
                progressEnd = progress.coerceIn(0f, 1f),
                maxStopSizePx = stopSizePx,
                horizontalInsets = capWidth,
                strokeWidthPx = strokeWidthPx,
                color = color,
            )
        }
    }

    /** 官方 `updateFullPaths`：画一条覆盖整宽（外加两个波长）的完整波形。 */
    private fun updateFullPath(
        size: Size,
        wavelengthPx: Float,
        flat: Boolean,
        strokeWidthPx: Float,
    ) {
        if (
            cachedSize == size &&
            cachedWavelengthPx == wavelengthPx &&
            cachedStrokeWidthPx == strokeWidthPx &&
            cachedFlat == flat
        ) {
            return
        }
        fullPath.rewind()
        fullPath.moveTo(0f, 0f)
        if (flat) {
            fullPath.lineTo(size.width, 0f)
        } else {
            val halfWavelength = wavelengthPx / 2f
            var anchorX = halfWavelength
            var controlX = halfWavelength / 2f
            // 控制点高度取满：height − 描边宽，之后再按 amplitude 做 Y 缩放。
            // 二次曲线峰值只有控制点高度的一半，所以 10dp 容器 / 4dp 描边
            // 得到的单侧振幅正好是 3dp。
            var controlY = size.height - strokeWidthPx
            // 多画两个波长，供相位偏移截取
            val widthWithExtraPhase = size.width + wavelengthPx * 2
            while (anchorX <= widthWithExtraPhase) {
                fullPath.quadraticTo(controlX, controlY, anchorX, 0f)
                anchorX += halfWavelength
                controlX += halfWavelength
                controlY *= -1f
            }
        }
        fullPath.translate(Offset(0f, size.height / 2f))
        pathMeasure.setPath(fullPath, forceClosed = false)
        progressPathScale =
            pathMeasure.length / (fullPath.getBounds().width + 0.00000001f)
        cachedSize = size
        cachedWavelengthPx = wavelengthPx
        cachedStrokeWidthPx = strokeWidthPx
        cachedFlat = flat
    }
}

/**
 * 官方 `drawStopIndicator`：末端圆点。
 *
 * 位置固定在轨道末端；进度追上它时圆点被逐步削掉，到 100% 正好消失。
 */
private fun DrawScope.drawStopIndicator(
    progressEnd: Float,
    maxStopSizePx: Float,
    horizontalInsets: Float,
    strokeWidthPx: Float,
    color: Color,
) {
    var stopSize = minOf(strokeWidthPx, maxStopSizePx)
    // 容器比圆点高时，圆点要额外往内收一点，视觉上才与轨道末端对齐
    val xOffset = if (stopSize == strokeWidthPx) 0f else strokeWidthPx / 4f
    var indicatorX = size.width - stopSize - xOffset
    val progressX = size.width * progressEnd + horizontalInsets
    if (indicatorX <= progressX) {
        stopSize = maxOf(0f, stopSize - (progressX - indicatorX))
        indicatorX = progressX
    }
    if (stopSize > 0f) {
        drawCircle(
            color = color,
            radius = stopSize / 2f,
            center = Offset(x = indicatorX + stopSize / 2f, y = size.height / 2f),
        )
    }
}

/**
 * 卡片上方的附属区：左侧队列卡片、右侧更多工具 FAB，两者底边齐平；
 * 其下是上下文预警行，与卡片顶边相距 8dp。
 *
 * ## 自下而上布局
 *
 * 整个区块的高度是**推导出来的**，不是先定高度再往里塞内容：
 * ```
 * 卡片顶边
 *   ↑ 8dp
 * 预警行（贴底，位置恒定）
 *   ↑ 8dp
 * 顶行（队列卡片 / FAB，向上长）
 * ```
 * Column 用 [Arrangement.Bottom]，因此顶行变高时**只有它自己向上长**，
 * 预警行不会被顶走 —— 这正是「改上方组件高度时预警条乱跳」的根因。
 *
 * ## 只有布尔量能驱动尺寸动画
 *
 * `fabSize` / `fabReveal` / `queueReveal` 已经是动画值，
 * 由它们算出来的 `fabSlot` / `queueHeight` **直接参与布局**，
 * 不再套第二层 `animateDpAsState`（那会让 tween 每帧重起、永远追不上）。
 * 唯一还有动画的是「展开 ↔ 收起」这一段，它由布尔量
 * [toolsExpanded] / [queueExpanded] 驱动。
 */
@Composable
internal fun InputAuxBlock(
    state: InputAuxState,
    running: Boolean,
    onEvent: (InputAuxEvent) -> Unit,
    modifier: Modifier = Modifier,
    collapsed: Boolean = false,
    /**
     * 浮窗展开时，起点容器被浮窗吸收（同一个 View 长成浮窗），
     * 否则会看到两个形状叠着。
     */
    toolsExpanded: Boolean = false,
    queueExpanded: Boolean = false,
    /** 更多工具的菜单项，展开时 FAB 直接长成这张菜单。 */
    toolsItems: List<InputMenuItem> = emptyList(),
    /**
     * 浮窗可用的最大高度。
     *
     * 默认 [Dp.Infinity] 让调用点不改也能编译；实际接线时传
     * 「卡片顶边到状态栏下沿」的剩余空间，浮窗才不会画到状态栏上面。
     */
    availableHeight: Dp = Dp.Infinity,
) {
    // FAB 尺寸本身也走容器变换：换预设时高度连续变化
    val fabSize by animateDpAsState(
        targetValue = state.moreTools.size.size,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "auxFabSize",
    )
    // 圆角跟着尺寸档走（Geometry 的第三属性），同样只在换档时插值
    val fabRadius by animateDpAsState(
        targetValue = state.moreTools.size.radius,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "auxFabRadius",
    )
    val fabReveal by animateFloatAsState(
        targetValue = if (state.moreTools.visible && !collapsed) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "auxFabReveal",
    )
    val hasQueue = state.queued.isNotEmpty() && !collapsed
    val queueReveal by animateFloatAsState(
        targetValue = if (hasQueue) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "auxQueueReveal",
    )
    // zIndex 跟随展开进度：动画期间保持上层，收起完成后才落回，
    // 避免收起瞬间 FAB 突然跳到浮窗上面
    val toolsExpandProgress by animateFloatAsState(
        targetValue = if (toolsExpanded) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "toolsExpandProgress",
    )
    val queueExpandProgress by animateFloatAsState(
        targetValue = if (queueExpanded) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "queueExpandProgress",
    )
    val warningReveal by animateFloatAsState(
        targetValue = if (state.warning.visible && !collapsed) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "auxWarningReveal",
    )

    val gap = ChatInputGeometry.WarningGapToCard
    // FAB 槽位：宽高共用这一个值，隐藏时收到 0
    val fabSlot = fabSize * fabReveal
    // 队列卡收起态要装得下「标题 + 计数」两行：直接拿 fabSize（40dp）当高度时，
    // 内容区只剩 24dp —— 标题吃掉 16、间距吃掉 4，计数那行被 clipToBounds 裁成 4dp；
    // 放大字号时整行都看不见。高度跟着字号走，FAB 本身的尺寸不动。
    val queueContentMinHeight = with(LocalDensity.current) {
        val scaled = ChatInputGeometry.QueueCardTitleLineHeight.toDp() * 2 +
            ChatInputGeometry.QueueCardPadding * 2 + ChatInputGeometry.QueueCardTitleGap
        maxOf(ChatInputGeometry.QueueCardContentMinHeight, scaled)
    }
    // 队列卡片高度 = max(FAB 高度, 内容最小高度) × 显隐进度。
    // 比 FAB 高出来的那一截由外层 topRowHeight = max(queueRowHeight, fabRowHeight) 吸收，
    // 队列卡与 FAB 仍然底边齐平（顶行里两者都是 Bottom 对齐），不会把底边抬起来。
    val queueHeight = maxOf(fabSize, queueContentMinHeight) * queueReveal
    // 预警行高度跟着字号走：写死 WarningRowHeight 会在放大字号时裁掉文字；
    // 同时不低于 WarningRowHeight（那是 fontScale = 1 时的设计值）。
    val warningRowHeight = with(LocalDensity.current) {
        val scaled = ChatInputGeometry.WarningTextLineHeight.toDp() +
            ChatInputGeometry.WarningPadding * 2
        maxOf(ChatInputGeometry.WarningRowHeight, scaled)
    }
    val warningHeight = warningRowHeight * warningReveal

    val topRowVisible = (hasQueue || state.moreTools.visible) && !collapsed
    // 顶行以下已经占掉的高度：间距 + 预警行 + 间距。
    // 浮窗只能长到「可用空间减去这一段」，否则会把预警行顶出屏幕。
    val topRowProgress = maxOf(fabReveal, queueReveal)
    val belowTopRow = gap * topRowProgress + warningHeight + gap * warningReveal
    // 浮窗高度上限：常量与可用空间取小（横屏时可用空间可能比 384dp 还小）
    val floatingHeight = minOf(
        ChatInputGeometry.FloatingCardMaxHeight,
        availableHeight - belowTopRow,
    ).coerceAtLeast(0.dp)
    // 顶行高度：**直接由已动画的量推导**，不再套 animateDpAsState。
    // 展开那一段用与子组件完全相同的插值公式（起点 = 已动画的槽位，终点 = 浮窗高度），
    // 这样顶行永远不比子组件矮，也就不会把浮窗裁掉。
    // 对应容器已隐藏（reveal = 0）时不贡献高度，避免「空队列却占 384dp」。
    val queueRowHeight = if (queueReveal <= 0f) {
        0.dp
    } else {
        dpLerp(queueHeight, maxOf(floatingHeight, queueHeight), queueExpandProgress)
    }
    val fabRowHeight = if (fabReveal <= 0f) {
        0.dp
    } else {
        dpLerp(fabSlot, maxOf(floatingHeight, fabSlot), toolsExpandProgress)
    }
    val topRowHeight = if (!topRowVisible) 0.dp else maxOf(queueRowHeight, fabRowHeight)
    // 整块高度用抽屉同款数学：(内容高 + gap) × 进度，进度归零整块平滑收到 0。
    // 之前 gap 用 if (height > 0) 条件判断，高度到 0 那一瞬 gap 突然消失，
    // 预警条最后就是「瞬跳消失」而不是滑入收起。
    val contentHeight = topRowHeight + belowTopRow

    Column(
        modifier = modifier
            .fillMaxWidth()
            .height(contentHeight),
        // 贴底排列：预警行固定在底部，顶行向上生长
        verticalArrangement = Arrangement.Bottom,
    ) {
        // 用 Box + 两端对齐，而不是 Row + weight：
        // weight 子项一旦因高度归零而退出组合，槽位会瞬间消失，
        // 后面的 FAB 就会被 Row 的 Start 排列拽到左边 —— 这正是「FAB 瞬跳到左边」的原因。
        // Box 里 FAB 固定贴右下角，它的水平位置与队列卡片是否存在完全无关。
        BoxWithConstraints(
            modifier = Modifier
                .fillMaxWidth()
                .height(topRowHeight),
        ) {
            val rowWidth = maxWidth
            // 队列卡片宽度随显隐进度收缩，从自己的左下角收起
            val queueWidth = (
                rowWidth - fabSlot -
                    ChatInputGeometry.QueueCardGapToFab * fabReveal
                ).coerceAtLeast(0.dp)
            // 队列卡片与 FAB 都是可变形容器：展开时自己长成浮窗，
            // 不再是「起点淡出 + 浮窗出现」的两层结构。
            QueueChip(
                count = state.queued.size,
                width = queueWidth,
                height = queueHeight,
                alpha = queueReveal,
                expandProgress = queueExpandProgress,
                queued = state.queued,
                floatingWidth = rowWidth,
                // 已按「可用空间 − 顶行以下占用」夹过，子组件再 minOf 一次结果不变
                availableHeight = floatingHeight,
                onEdit = { onEvent(InputAuxEvent.EditQueued(it)) },
                onCancel = { onEvent(InputAuxEvent.CancelQueued(it)) },
                onClick = { onEvent(InputAuxEvent.QueueClick) },
                modifier = Modifier
                    // 展开时宽度与 FAB 重叠，提到上层避免被 FAB 压住
                    .zIndex(if (queueExpandProgress > 0f) 1f else 0f)
                    .align(Alignment.BottomStart),
            )
            MoreToolsFab(
                iconSize = state.moreTools.size.iconSize,
                slot = fabSlot,
                radius = fabRadius,
                expanded = toolsExpanded,
                expandProgress = toolsExpandProgress,
                items = toolsItems,
                cardWidth = rowWidth,
                // 已按「可用空间 − 顶行以下占用」夹过，子组件再 minOf 一次结果不变
                availableHeight = floatingHeight,
                onSelect = { onEvent(InputAuxEvent.ToolSelected(it)) },
                onClick = { onEvent(InputAuxEvent.MoreToolsClick) },
                modifier = Modifier
                    .zIndex(if (toolsExpandProgress > 0f) 1f else 0f)
                    .align(Alignment.BottomEnd),
            )
        }
        Spacer(Modifier.height(gap * topRowProgress))

        // 预警条：高度由 warningHeight 驱动并裁剪，始终渲染，不用条件判断。
        // 之前用 if (warningHeight > 0)，reveal 接近 0 时突然把内容撤掉，
        // 这就是「瞬跳切回」——现在它随 warningHeight 平滑裁到 0。
        Box(
            modifier = Modifier
                .height(warningHeight)
                .clipToBounds(),
        ) {
            ContextWarningRow(spec = state.warning, running = running)
        }
        // 预警行与卡片顶边的间距随 reveal 一起收
        Spacer(Modifier.height(gap * warningReveal))
    }
}

/**
 * 浮窗态圆角：28dp，即 `MaterialTheme.shapes.extraLarge`。
 *
 * 写成常量是因为 `CornerSize` 没有公开的 dp 读回接口，
 * 而这里要和起点圆角做连续插值（需要 Dp 而不是 Shape）。
 * 与 FAB 起点圆角取 `maxOf` 保证「变形过程中圆角只增不减」。
 */
private val FloatingCardRadius: Dp = 28.dp

/** FAB 阴影：Material 3 `ElevationTokens.Level3` = 6dp。 */
private val FabShadowElevation: Dp = 6.dp

/**
 * 队列卡片（收起态）。
 *
 * 高度由 FAB 尺寸与显隐进度推导，**点它不改变自身尺寸**：
 * 展开的全量列表由同一个 View 长成浮窗承担。
 *
 * 显隐是容器变换：高度与宽度一起从 0 长开，圆角同步插值，
 * 所以是「从一条缝里长出一张卡」而不是淡入。
 *
 * 宽 / 高 / 槽位这些入参**已经是动画值**，直接当插值起点用；
 * 只有「展开 ↔ 收起」这一段由 [expandProgress] 驱动（父级把布尔量动画成 0..1 后下传）。
 */
@Composable
private fun QueueChip(
    count: Int,
    width: Dp,
    height: Dp,
    alpha: Float,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    /** 展开进度：由 [InputAuxBlock] 的布尔量统一驱动后下传，父子共用同一个动画值。 */
    expandProgress: Float = 0f,
    queued: List<QueuedMessage> = emptyList(),
    /** 浮窗宽度：与更多工具浮窗一致（卡片宽度）。 */
    floatingWidth: Dp = 0.dp,
    /** 浮窗可用高度；默认无穷大，接线时传真实可用空间。 */
    availableHeight: Dp = Dp.Infinity,
    onEdit: (QueuedMessage) -> Unit = {},
    onCancel: (QueuedMessage) -> Unit = {},
) {
    if (width <= 0.dp || height <= 0.dp) return
    val floatingHeight = minOf(ChatInputGeometry.FloatingCardMaxHeight, availableHeight)
    val cardWidth = dpLerp(width, floatingWidth, expandProgress)
    val cardHeight = dpLerp(height, maxOf(floatingHeight, height), expandProgress)
    val corner = dpLerp(ChatInputGeometry.QueueCardRadius, FloatingCardRadius, expandProgress)
    // 过渡期间两侧内容都留在组合里，靠 alpha 交叉淡入淡出：
    // 收起态 alpha = 1 − progress，展开态 alpha = progress。
    // 之前是「不在场就立刻不组合」：progress 刚离开 0，收起态就被撤掉，
    // 而展开态还没淡进来 —— 一侧在淡入、另一侧已经消失，看上去就是瞬跳；
    // 展开的第一帧甚至两边都没有，卡片会空一下。
    // 现在只在 progress 真正落到端点（0 或 1）时才撤掉看不见的那一侧，
    // 不留全透明却还占位 / 可点的节点。
    val showCollapsed = expandProgress < 1f
    val showList = expandProgress > 0f

    Surface(
        modifier = modifier
            .width(cardWidth)
            .height(cardHeight)
            .graphicsLayer { this.alpha = alpha }
            .testTag(ChatInputTags.QUEUE_CARD)
            // 整张卡是一个按钮（点开 / 收起队列），涟漪是假的所以关掉 indication，
            // 但可点性是真的，保留。
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = onClick,
            ),
        shape = RoundedCornerShape(corner),
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        border = BorderStroke(
            ChatInputGeometry.CardStrokeWidth,
            MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f),
        ),
        tonalElevation = 0.dp,
    ) {
        Box(modifier = Modifier.fillMaxSize()) {
            // 收起态内容：标题 + 计数。
            // 展开时留在组合里淡出（alpha = 1 − progress），收起时淡入；
            // progress 到 1 才撤掉 —— 提前撤掉就是「淡出还没结束就被抽走」的瞬跳。
            if (showCollapsed) {
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(ChatInputGeometry.QueueCardPadding)
                        .graphicsLayer { this.alpha = 1f - expandProgress }
                        .clipToBounds(),
                    verticalArrangement = Arrangement.Center,
                ) {
                    Text(
                        text = stringResource(R.string.queue_title),
                        modifier = Modifier
                            .heightIn(min = ChatInputGeometry.QueueCardTitleHeight),
                        fontSize = ChatInputGeometry.QueueCardTitleSize,
                        lineHeight = ChatInputGeometry.QueueCardTitleLineHeight,
                        fontWeight = FontWeight.Medium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        // 宽度不够时省略号收尾：原来没写 overflow，
                        // 单行文本被硬裁在卡片边上，看起来就是字被切掉半截。
                        overflow = TextOverflow.Ellipsis,
                    )
                    Spacer(Modifier.height(ChatInputGeometry.QueueCardTitleGap))
                    Text(
                        text = stringResource(R.string.queue_count, count),
                        fontSize = ChatInputGeometry.QueueCardTitleSize,
                        lineHeight = ChatInputGeometry.QueueCardTitleLineHeight,
                        color = MaterialTheme.colorScheme.onSurface,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            // 展开态内容：全量列表，alpha = 展开进度；
            // progress 回到 0 才撤掉，收起尾段能看见它淡出，而不是凭空消失。
            if (showList) {
                LazyColumn(
                    modifier = Modifier
                        .fillMaxSize()
                        .graphicsLayer { this.alpha = expandProgress }
                        .padding(ChatInputGeometry.QueueCardPadding),
                    verticalArrangement = Arrangement.spacedBy(ChatInputGeometry.DrawerTabGap),
                ) {
                    itemsIndexed(queued, key = { _, item -> item.id }) { index, item ->
                        QueueTab(
                            item = item,
                            index = index,
                            cardWidth = cardWidth,
                            visible = true,
                            onEdit = { onEdit(item) },
                            onCancel = { onCancel(item) },
                            // 移除渐隐退场+下方补位，进场渐显+腾位
                            modifier = Modifier.animateItem(),
                        )
                    }
                }
            }
        }
    }
}

/**
 * 更多工具：FAB 与浮窗是**同一个 View**。
 *
 * 容器变换的本质是「同一个 View 的边界从起点长到终点」，不是两个 View 叠着。
 * 所以这个组件收起时是 FAB，展开时是浮窗，中间由同一组插值给出。
 *
 * - 宽：从 FAB 边长插值到浮窗宽度；
 * - 高：从 FAB 边长插值到 `minOf(FloatingCardMaxHeight, availableHeight)`；
 * - 圆角：从 `MoreToolsFabSize.radius` 插值到 28dp；
 * - 内容：图标 ↔ 列表，过渡期间两侧同时在场，alpha 交叉淡入淡出。
 *
 * 不存在第二个对象，因此不会出现「两层叠着」。
 */
@Composable
private fun MoreToolsFab(
    iconSize: Dp,
    slot: Dp,
    radius: Dp,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    expanded: Boolean = false,
    /** 展开进度：由 [InputAuxBlock] 的布尔量统一驱动后下传，父子共用同一个动画值。 */
    expandProgress: Float = 0f,
    items: List<InputMenuItem> = emptyList(),
    cardWidth: Dp = 0.dp,
    /** 浮窗可用高度；默认无穷大，接线时传真实可用空间。 */
    availableHeight: Dp = Dp.Infinity,
    onSelect: (InputMenuItem) -> Unit = {},
) {
    if (slot <= 0.dp) return
    val floatingHeight = minOf(ChatInputGeometry.FloatingCardMaxHeight, availableHeight)
    val width = dpLerp(slot, cardWidth, expandProgress)
    val height = dpLerp(slot, maxOf(floatingHeight, slot), expandProgress)
    // 终点圆角不小于起点：Big FAB 本身就是 28dp，与浮窗一致
    val corner = dpLerp(radius, maxOf(radius, FloatingCardRadius), expandProgress)
    // FAB 按钮保持主色；展开成浮窗后渐变成与队列消息浮窗一样的
    // surfaceContainerHigh。颜色随容器变换同步插值。
    val containerColor by animateColorAsState(
        targetValue = if (expanded) {
            MaterialTheme.colorScheme.surfaceContainerHigh
        } else {
            MaterialTheme.colorScheme.primaryContainer
        },
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "moreToolsContainerColor",
    )
    // 浮窗态落回平面，阴影收到 0
    val elevation by animateDpAsState(
        targetValue = if (expanded) 0.dp else FabShadowElevation,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "moreToolsElevation",
    )

    // Surface(onClick = …)：拿到 M3 FAB 的 elevation 与 state layer / 涟漪，
    // 原来的 Box + background + clickable(indication = null) 是零阴影零反馈的。
    //
    // Surface 会顺手挂上 minimumInteractiveComponentSize（48dp），而 Small FAB 只有 40dp。
    // 这里把布局层的强制关掉，与官方 FloatingActionButtonMenu 的做法一致：
    // 尺寸完全由上面的 width/height 决定，命中测试的 48dp 热区由 Compose 在
    // 触摸层自动扩张，无障碍不受影响。
    CompositionLocalProvider(LocalMinimumInteractiveComponentSize provides 0.dp) {
        Surface(
            onClick = onClick,
            modifier = modifier
                .width(width)
                .height(height)
                // Surface(onClick) 默认不带 role，与官方 FloatingActionButton 对齐
                .semantics { role = Role.Button }
                .testTag(ChatInputTags.MORE_TOOLS_FAB),
            shape = RoundedCornerShape(corner),
            color = containerColor,
            tonalElevation = 0.dp,
            shadowElevation = elevation,
        ) {
            Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                // 过渡期间图标与列表都留在组合里，靠 alpha 交叉淡入淡出：
                // 图标 alpha = 1 − progress，列表 alpha = progress。
                // 之前 progress 一离开起点就把另一侧撤掉，结果是「一侧在淡入、另一侧已经消失」，
                // 看上去就是瞬跳；现在只在 progress 落到端点才撤掉看不见的那一侧，
                // 不留全透明却还占位 / 可点的节点。
                if (expandProgress < 1f) {
                    Icon(
                        imageVector = Icons.Rounded.Handyman,
                        contentDescription = stringResource(R.string.more_tools),
                        tint = MaterialTheme.colorScheme.onPrimaryContainer,
                        modifier = Modifier
                            .size(iconSize)
                            .graphicsLayer { this.alpha = 1f - expandProgress },
                    )
                }
                if (expandProgress > 0f) {
                    LazyColumn(
                        modifier = Modifier
                            .fillMaxSize()
                            .graphicsLayer { this.alpha = expandProgress }
                            .padding(ChatInputGeometry.QueueCardPadding),
                        verticalArrangement =
                            Arrangement.spacedBy(ChatInputGeometry.DrawerTabGap),
                    ) {
                        // 有 key 才能让 animateItem() 按身份认人（原来缺 key，只能按 index 认）
                        itemsIndexed(items, key = { _, item -> item.title }) { index, item ->
                            InputMenuTab(
                                item = item,
                                cardWidth = cardWidth,
                                onClick = { onSelect(item) },
                                // 与抽屉的 drawerTab(index) 分开：撞同一个 tag 时
                                // onNodeWithTag 会拿到多节点抛错
                                tag = ChatInputTags.fabTab(index),
                                modifier = Modifier.animateItem(),
                            )
                        }
                    }
                }
            }
        }
    }
}

/**
 * 队列里的一枚选项卡。
 *
 * 外观沿用 [InputMenuTab] 的几何（高度、圆角、内边距、两行文字），
 * 但内容换成「序号 + 消息正文」，右侧并上两个动作按钮。
 *
 * 内容更新走纵向滚动过渡：序号与正文分别作为 key，
 * 变化时旧内容向上退出、新内容从下方进入。
 *
 * 整行**不可点**：它没有默认动作，原来那层 `clickable(onClick = {})`
 * 只会给出「按了有涟漪但什么都不发生」的假反馈，TalkBack 还会念成可点。
 */
@Composable
private fun QueueTab(
    item: QueuedMessage,
    index: Int,
    cardWidth: Dp,
    visible: Boolean,
    onEdit: () -> Unit,
    onCancel: () -> Unit,
    modifier: Modifier = Modifier,
) {
    // 每行独立的进场进度：按索引错开 60ms，形成自上而下的浮起
    val appear by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = chatInputTween(
            durationMillis = ChatInputTime.CONTAINER,
        ),
        label = "queueTabAppear",
    )
    val staggerDelay = (index * 60).coerceAtMost(240)
    var started by remember(item.id) { mutableStateOf(false) }
    LaunchedEffect(visible, item.id) {
        if (visible && !started) {
            delay(staggerDelay.toLong())
            started = true
        }
    }
    val alpha = if (started) appear else 0f
    if (alpha <= 0f && !visible) return

    // 右侧并着两个动作按钮（98dp）加它们左侧的 8dp 间距，这段要从文字宽度里扣掉。
    // 扣减交给纯函数统一做并夹到 0：之前在调用点外面又减了一次，
    // 窄卡片时会算出负数，widthIn(max = 负数) 被 Compose 夹成 0，文字一个字都不画。
    val textMaxWidth = drawerTabTextMaxWidth(
        cardWidth = cardWidth,
        hasIcon = false,
        endReserve = ChatInputGeometry.QueueActionBlockWidth + ChatInputGeometry.DrawerTabIconGap,
    )

    Row(
        modifier = modifier
            .fillMaxWidth()
            .heightIn(min = ChatInputGeometry.DrawerTabHeight)
            .testTag(ChatInputTags.queueItem(index))
            .graphicsLayer {
                this.alpha = alpha
                // 从下方 8dp 浮上来，与滚动过渡的方向一致
                translationY = (1f - alpha) * 8.dp.toPx()
            }
            .clip(RoundedCornerShape(16.dp))
            .background(MaterialTheme.colorScheme.surfaceContainerHigh.copy(alpha = 0.6f))
            .padding(
                start = ChatInputGeometry.DrawerTabTitleTop,
                top = ChatInputGeometry.DrawerTabTitleTop,
                end = ChatInputGeometry.DrawerTabTextEndInset,
                bottom = ChatInputGeometry.DrawerTabTitleTop,
            ),
        verticalAlignment = Alignment.Top,
    ) {
        Column(modifier = Modifier.weight(1f)) {
            // 主标题 = 消息序号
            ScrollingContent(
                contentKey = index + 1,
                modifier = Modifier
                    .heightIn(min = ChatInputGeometry.DrawerTabTitleHeight)
                    .widthIn(max = textMaxWidth),
            ) { key ->
                Text(
                    text = stringResource(R.string.queue_item_title, key as Int),
                    modifier = Modifier
                        .heightIn(min = ChatInputGeometry.DrawerTabTitleHeight),
                    fontSize = ChatInputGeometry.DrawerTabTitleSize,
                    lineHeight = ChatInputGeometry.DrawerTabTitleLineHeight,
                    fontWeight = FontWeight.Bold,
                    color = MaterialTheme.colorScheme.onSurface,
                    maxLines = 1,
                    // 宽度不够时省略号收尾：原来没写 overflow，
                    // 单行文本被硬裁在动作按钮边上，看起来就是字被切掉半截。
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Spacer(Modifier.height(ChatInputGeometry.DrawerTabSubtitleGap))
            // 副标题 = 消息正文
            ScrollingContent(
                contentKey = item.content,
                modifier = Modifier
                    .heightIn(min = ChatInputGeometry.DrawerTabSubtitleHeight)
                    .widthIn(max = textMaxWidth),
            ) { key ->
                Text(
                    text = key as String,
                    modifier = Modifier
                        .heightIn(min = ChatInputGeometry.DrawerTabSubtitleHeight),
                    fontSize = ChatInputGeometry.DrawerTabSubtitleSize,
                    lineHeight = ChatInputGeometry.DrawerTabSubtitleLineHeight,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        Spacer(Modifier.width(ChatInputGeometry.DrawerTabIconGap))
        // 两个动作按钮：联结样式，外圆角 4dp、内圆角 1dp、间距 2dp
        QueueActionGroup(onEdit = onEdit, onCancel = onCancel)
    }
}

/**
 * 队列行的两个动作按钮。
 *
 * 联结样式与输入栏按钮组同一套逻辑：外侧圆角 4dp、朝内的角 1dp、
 * 两按钮间距 2dp，按下时圆角插值到外圆角。
 */
@Composable
private fun QueueActionGroup(
    onEdit: () -> Unit,
    onCancel: () -> Unit,
) {
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(ChatInputGeometry.QueueActionGap),
    ) {
        QueueActionButton(
            icon = Icons.Rounded.Edit,
            description = stringResource(R.string.queue_edit),
            outerStart = 1f,
            outerEnd = 0f,
            onClick = onEdit,
        )
        QueueActionButton(
            icon = Icons.Rounded.Close,
            description = stringResource(R.string.queue_cancel),
            outerStart = 0f,
            outerEnd = 1f,
            onClick = onCancel,
        )
    }
}

@Composable
private fun QueueActionButton(
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    description: String,
    outerStart: Float,
    outerEnd: Float,
    onClick: () -> Unit,
) {
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    // 按下时四角一起插值到外圆角，与输入栏按钮同一套反馈
    val press by animateFloatAsState(
        targetValue = if (pressed) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "queueActionPress",
    )
    fun corner(outerness: Float) = dpLerp(
        ChatInputGeometry.QueueActionInnerRadius,
        ChatInputGeometry.QueueActionOuterRadius,
        maxOf(outerness, press).coerceIn(0f, 1f),
    )
    // 点按反馈：背景色随按压渐变 + 涟漪
    val bg by animateColorAsState(
        targetValue = if (pressed) {
            MaterialTheme.colorScheme.primaryContainer
        } else {
            MaterialTheme.colorScheme.surfaceContainerHighest
        },
        animationSpec = chatInputTween(ChatInputTime.COLOR),
        label = "queueActionBg",
    )
    val iconTint by animateColorAsState(
        targetValue = if (pressed) {
            MaterialTheme.colorScheme.onPrimaryContainer
        } else {
            MaterialTheme.colorScheme.onSurfaceVariant
        },
        animationSpec = chatInputTween(ChatInputTime.COLOR),
        label = "queueActionTint",
    )
    Box(
        modifier = Modifier
            .size(ChatInputGeometry.QueueActionSize)
            .clip(
                RoundedCornerShape(
                    topStart = corner(outerStart),
                    bottomStart = corner(outerStart),
                    topEnd = corner(outerEnd),
                    bottomEnd = corner(outerEnd),
                ),
            )
            .background(bg)
            .clickable(
                interactionSource = interactionSource,
                indication = LocalIndication.current,
                onClick = onClick,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            imageVector = icon,
            contentDescription = description,
            tint = iconTint,
            modifier = Modifier.size(ChatInputGeometry.QueueActionIconSize),
        )
    }
}

/**
 * 点外部关闭的透明遮罩。
 *
 * 抽屉、队列浮窗、FAB 浮窗共用这一层：谁展开就铺一层，点空白处收起。
 * 不画任何底色（抽屉自己另有 scrim），只负责接住点击。
 */
@Composable
internal fun OutsideClickCatcher(
    visible: Boolean,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
) {
    if (!visible) return
    Box(
        modifier = modifier
            .fillMaxSize()
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = onDismiss,
            ),
    )
}

/**
 * 菜单选项卡：抽屉与浮窗**共用这一个**。
 *
 * 两处曾经各写一份，参数一改就漂移，看起来就是「样式不一样」。
 * 现在只有这一处定义，样式天然一致。
 *
 * 几何：
 * - 高度 16 + 16 + 4 + 12 + 16（`heightIn(min = …)`，放大字号时能长高）；
 * - 圆角与容器同心；
 * - 有图标时图标 24dp 无背景，左边距与上边距各 16dp，主标题距图标右边 8dp；
 * - 主副标题共用一条右边界（右边缘再左移 16dp），超出省略；
 * - 副标题左边缘与主标题左边铅垂线对齐。
 */
@Composable
internal fun InputMenuTab(
    item: InputMenuItem,
    cardWidth: Dp,
    onClick: () -> Unit,
    tag: String,
    modifier: Modifier = Modifier,
    /** Toggle 态：选中项走 240ms 色彩渐变，与其他按钮一致。 */
    toggled: Boolean = false,
) {
    val hasIcon = item.icon != null
    val textMaxWidth = drawerTabTextMaxWidth(cardWidth, hasIcon)

    // 按下反馈：圆角从容器同心圆角插值到「更大一档」的圆角，
    // 图标同步缩放 —— 与输入栏按钮同一套节奏
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val press by animateFloatAsState(
        targetValue = if (pressed) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "menuTabPress",
    )
    val iconScale by animateFloatAsState(
        targetValue = if (pressed) ChatInputGeometry.PressIconScale else 1f,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "menuTabIconScale",
    )
    // Toggle 态：容器混入主色，走色彩档
    val tint by animateFloatAsState(
        targetValue = if (toggled) ChatInputGeometry.ToggleTintAlpha else 0f,
        animationSpec = chatInputTween(ChatInputTime.COLOR),
        label = "menuTabTint",
    )
    // 浮窗选项按钮：背景半透明一档，圆角基础值 16dp
    val container = lerp(
        MaterialTheme.colorScheme.surfaceContainerHigh.copy(alpha = 0.6f),
        MaterialTheme.colorScheme.primary,
        tint,
    )
    val radius = dpLerp(
        16.dp,
        16.dp / 2,
        press,
    )

    Row(
        modifier = modifier
            .fillMaxWidth()
            .heightIn(min = ChatInputGeometry.DrawerTabHeight)
            .testTag(tag)
            .clip(RoundedCornerShape(radius))
            .background(container)
            .clickable(
                interactionSource = interactionSource,
                indication = ripple(color = MaterialTheme.colorScheme.onSurfaceVariant),
                onClick = onClick,
            )
            .padding(
                start = ChatInputGeometry.DrawerTabTitleTop,
                top = ChatInputGeometry.DrawerTabTitleTop,
                end = ChatInputGeometry.DrawerTabTextEndInset,
                bottom = ChatInputGeometry.DrawerTabTitleTop,
            ),
        verticalAlignment = Alignment.Top,
    ) {
        if (hasIcon) {
            Box(
                modifier = Modifier.size(ChatInputGeometry.DrawerTabIconSize),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = item.icon!!,
                    contentDescription = null,
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier
                        .size(ChatInputGeometry.DrawerTabIconSize)
                        .graphicsLayer {
                            scaleX = iconScale
                            scaleY = iconScale
                        },
                )
            }
            Spacer(Modifier.width(ChatInputGeometry.DrawerTabIconGap))
        }
        Column(modifier = Modifier.widthIn(max = textMaxWidth)) {
            Text(
                text = item.title,
                modifier = Modifier.heightIn(min = ChatInputGeometry.DrawerTabTitleHeight),
                fontSize = ChatInputGeometry.DrawerTabTitleSize,
                lineHeight = ChatInputGeometry.DrawerTabTitleLineHeight,
                fontWeight = FontWeight.Bold,
                color = MaterialTheme.colorScheme.onSurface,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Spacer(Modifier.height(ChatInputGeometry.DrawerTabSubtitleGap))
            Text(
                text = item.subtitle,
                modifier = Modifier
                    .heightIn(min = ChatInputGeometry.DrawerTabSubtitleHeight),
                fontSize = ChatInputGeometry.DrawerTabSubtitleSize,
                lineHeight = ChatInputGeometry.DrawerTabSubtitleLineHeight,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}
