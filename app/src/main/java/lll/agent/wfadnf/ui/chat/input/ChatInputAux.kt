package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.Crossfade
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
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
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.ripple
import androidx.compose.runtime.Composable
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
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.lerp as dpLerp
import androidx.compose.ui.zIndex
import kotlin.math.sin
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
    val amplitude by animateFloatAsState(
        targetValue = if (running) 1f else 0f,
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
            .height(ChatInputGeometry.WarningRowHeight)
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
                .height(ChatInputGeometry.WarningTextHeight)
                .widthIn(max = ChatInputGeometry.WarningTextMaxWidth),
            fontSize = ChatInputGeometry.WarningTextSize,
            lineHeight = ChatInputGeometry.WarningTextSize,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

/**
 * 一体化的进度指示器。
 *
 * 底槽与填充**共用同一条竖直中心线、同一组圆角、同一个高度**：
 * 填充永远铺满整个轨道高度，颜色区与空白区严丝合缝，不存在「颜色偏上/偏下」。
 *
 * 运行时的「动态波浪」不是把填充顶边压下去（那样颜色会变薄，看起来就是偏移），
 * 而是在填充**内部**叠一条流动的波纹：几何完全不动，只有波纹在走。
 */
@Composable
private fun IntegratedProgressIndicator(
    progress: Float,
    amplitude: Float,
    tint: Color,
    modifier: Modifier = Modifier,
) {
    val trackColor = MaterialTheme.colorScheme.surfaceContainerHighest
    val thickness = ChatInputGeometry.WarningTrackThickness
    // 波长取源码 ActiveWaveWavelength = 40dp；波速默认每秒一个波长（1000ms）
    val wavelength = 40.dp

    // 波浪偏移：0..1 无限循环，驱动波浪移动（源码用 waveShift = waveOffset * wavelength
    // 偏移截取点来模拟移动，而不是改相位）
    val transition = rememberInfiniteTransition(label = "warningWave")
    val waveOffset by transition.animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(
            animation = tween(1000, easing = LinearEasing),
            repeatMode = RepeatMode.Restart,
        ),
        label = "waveOffset",
    )

    Canvas(modifier = modifier.height(ChatInputGeometry.WarningRowHeight)) {
        val height = size.height
        val width = size.width
        val strokeWidth = thickness.toPx()
        val centerY = height / 2f
        val wavelengthPx = wavelength.toPx()

        // 底槽：一条直线（Stroke），与进度共用中心线
        drawLine(
            color = trackColor,
            start = Offset(0f, centerY),
            end = Offset(width, centerY),
            strokeWidth = strokeWidth,
            cap = StrokeCap.Round,
        )

        val filledWidth = width * progress
        if (filledWidth <= 0f) return@Canvas

        // 1) 生成正弦全路径，多画两个波长用于偏移（源码 updateFullPaths）。
        //    波浪就是进度条本身的形状，用 Stroke 画，不是填充内部的装饰。
        val fullPath = Path()
        fullPath.moveTo(0f, 0f)
        val halfWavelength = wavelengthPx / 2f
        var anchorX = halfWavelength
        var controlX = halfWavelength / 2f
        // 满振幅画路径，之后用 Matrix 做 Y 缩放（源码注释：quadratic 控制点
        // 产生的峰值是控制点高度的一半）。振幅封顶到 WarningWaveAmplitude（8dp 峰峰值），
        // 别用满整行高度，否则波浪太夸张。
        val maxControlY = ChatInputGeometry.WarningWaveAmplitude.toPx()
        var controlY = minOf(height - strokeWidth, maxControlY)
        val widthWithExtraPhase = width + wavelengthPx * 2
        while (anchorX <= widthWithExtraPhase) {
            fullPath.quadraticTo(controlX, controlY, anchorX, 0f)
            anchorX += halfWavelength
            controlX += halfWavelength
            controlY *= -1f
        }
        fullPath.translate(Offset(0f, centerY))

        // 2) PathMeasure：正弦路径比直线长，算出长度比例用于截取
        val pathMeasure = PathMeasure()
        pathMeasure.setPath(fullPath, forceClosed = false)
        val progressPathScale =
            pathMeasure.length / (fullPath.getBounds().width + 0.00000001f)

        // 3) 截取进度段；振幅 0 时波浪不偏移（源码 waveShift）
        val waveShift = if (amplitude > 0f) waveOffset * wavelengthPx else 0f
        val segment = Path()
        pathMeasure.getSegment(
            startDistance = waveShift * progressPathScale,
            stopDistance = (filledWidth + waveShift) * progressPathScale,
            destination = segment,
        )

        // 4) 变换：移回正确位置 + 按 amplitude 做 Y 缩放（源码 updateDrawPaths）
        segment.transform(
            Matrix().apply {
                translate(
                    x = if (waveShift > 0f) -waveShift else 0f,
                    y = (1f - amplitude) * centerY,
                )
                if (amplitude != 1f) {
                    scale(y = amplitude)
                }
            },
        )

        // 5) 进度：用 Stroke 画这段正弦，波浪就是它的形状
        drawPath(
            path = segment,
            color = tint,
            style = Stroke(width = strokeWidth, cap = StrokeCap.Round),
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
 * ## 所有尺寸都来自同一个动画源
 *
 * FAB 尺寸、FAB 显隐、队列显隐、预警显隐都是动画值，
 * 区块高度由它们直接算出（不再套第二层高度动画）。
 * 因此换 FAB 尺寸、隐藏 FAB 时，邻居是连续补位，不会瞬跳。
 */
@Composable
internal fun InputAuxBlock(
    state: InputAuxState,
    running: Boolean,
    onEvent: (InputAuxEvent) -> Unit,
    modifier: Modifier = Modifier,
    collapsed: Boolean = false,
    /** 浮窗展开时，起点容器被浮窗吸收（淡出），否则会看到两个形状叠着。 */
    toolsExpanded: Boolean = false,
    queueExpanded: Boolean = false,
    /** 更多工具的菜单项，展开时 FAB 直接长成这张菜单。 */
    toolsItems: List<InputMenuItem> = emptyList(),
) {
    // 浮窗展开时，对应的起点容器淡出 —— 容器变换的「吸收」步骤
    val fabAbsorbed = toolsExpanded
    val queueAbsorbed = queueExpanded
    // FAB 尺寸本身也走容器变换：换预设时高度连续变化
    val fabSize by animateDpAsState(
        targetValue = state.moreTools.size.size,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "auxFabSize",
    )
    val fabReveal by animateFloatAsState(
        targetValue = if (state.moreTools.visible && !collapsed) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "auxFabReveal",
    )
    // 被浮窗吸收时**立即隐藏**，不做淡出。
    // 淡出会让它和正在长出来的浮窗同时可见一段时间，表现就是「两层叠着」。
    // Material 容器变换里起点视图是立刻消失的：它的内容已经转移到蒙版里了。
    val fabAlpha = if (fabAbsorbed) 0f else 1f
    val hasQueue = state.queued.isNotEmpty() && !collapsed
    val queueReveal by animateFloatAsState(
        targetValue = if (hasQueue) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "auxQueueReveal",
    )
    // 被浮窗吸收时**立即隐藏**，不做淡出。
    // 淡出会让它和浮窗同时可见一段时间，看起来就是两层叠着。
    val queueAbsorb = if (queueAbsorbed) 0f else 1f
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
    // 队列卡片高度与 FAB 顶边齐平，同样由 fabSize 推导
    val queueHeight = fabSize * queueReveal
    val warningHeight = ChatInputGeometry.WarningRowHeight * warningReveal

    val topRowVisible = (hasQueue || state.moreTools.visible) && !collapsed
    // 浮窗展开时顶行要跟着长到 384dp，否则浮窗被顶行裁剪，显示不出高度
    val topRowHeight by animateDpAsState(
        targetValue = when {
            !topRowVisible -> 0.dp
            toolsExpanded || queueExpanded -> ChatInputGeometry.FloatingCardMaxHeight
            else -> maxOf(fabSlot, queueHeight)
        },
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "auxTopRowHeight",
    )
    // 整块高度用抽屉同款数学：(内容高 + gap) × 进度，进度归零整块平滑收到 0。
    // 之前 gap 用 if (height > 0) 条件判断，高度到 0 那一瞬 gap 突然消失，
    // 预警条最后就是「瞬跳消失」而不是滑入收起。
    val topRowProgress = maxOf(fabReveal, queueReveal)
    val contentHeight = topRowHeight + gap * topRowProgress +
        warningHeight + gap * warningReveal

    Column(
        modifier = modifier
            .fillMaxWidth()
            .height(contentHeight),
        // 贴底排列：预警行固定在底部，顶行向上生长
        verticalArrangement = Arrangement.Bottom,
    ) {
        if (topRowHeight > 0.dp) {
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
                    expanded = queueAbsorbed,
                    queued = state.queued,
                    floatingWidth = rowWidth,
                    onEdit = { onEvent(InputAuxEvent.EditQueued(it)) },
                    onCancel = { onEvent(InputAuxEvent.CancelQueued(it)) },
                    onClick = { onEvent(InputAuxEvent.QueueClick) },
                    modifier = Modifier
                        // 展开时宽度与 FAB 重叠，提到上层避免被 FAB 压住
                        .zIndex(if (queueExpandProgress > 0f) 1f else 0f)
                        .align(Alignment.BottomStart),
                )
                MoreToolsFab(
                    size = fabSize,
                    iconSize = state.moreTools.size.iconSize,
                    slot = fabSlot,
                    reveal = fabReveal,
                    expanded = fabAbsorbed,
                    items = toolsItems,
                    cardWidth = rowWidth,
                    onSelect = { onEvent(InputAuxEvent.ToolSelected(it)) },
                    onClick = { onEvent(InputAuxEvent.MoreToolsClick) },
                    modifier = Modifier
                        .zIndex(if (toolsExpandProgress > 0f) 1f else 0f)
                        .align(Alignment.BottomEnd),
                )
            }
            Spacer(Modifier.height(gap * topRowProgress))
        }

        if (warningHeight > 0.dp) {
            ContextWarningRow(spec = state.warning, running = running)
            // 预警行与卡片顶边的间距随 reveal 一起收，不再瞬跳
            Spacer(Modifier.height(gap * warningReveal))
        }
    }
}

/**
 * 队列卡片（收起态）。
 *
 * 高度由 FAB 尺寸与显隐进度推导，**点它不改变自身尺寸**：
 * 展开的全量列表由独立的浮窗承担（[FloatingCard]）。
 *
 * 显隐是容器变换：高度与宽度一起从 0 长开，圆角同步插值，
 * 所以是「从一条缝里长出一张卡」而不是淡入。
 */
@Composable
private fun QueueChip(
    count: Int,
    width: Dp,
    height: Dp,
    alpha: Float,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    expanded: Boolean = false,
    queued: List<QueuedMessage> = emptyList(),
    /** 浮窗宽度：与更多工具浮窗一致（卡片宽度）。 */
    floatingWidth: Dp = 0.dp,
    onEdit: (QueuedMessage) -> Unit = {},
    onCancel: (QueuedMessage) -> Unit = {},
) {
    if (width <= 0.dp || height <= 0.dp) return
    // 同一个 View：收起是卡片，展开是浮窗，边界由插值给出
    val corner by animateDpAsState(
        targetValue = ChatInputGeometry.QueueCardRadius,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "queueRadius",
    )
    // 高度直接插值到上限 384dp，不由内容决定
    val heightAnimated by animateDpAsState(
        targetValue = if (expanded) ChatInputGeometry.FloatingCardMaxHeight else height,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "queueHeight",
    )
    // 浮窗宽度与更多工具浮窗一致
    val widthAnimated by animateDpAsState(
        targetValue = if (expanded) floatingWidth else width,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "queueWidth",
    )
    // 内容 Fade 进度
    val contentProgress by animateFloatAsState(
        targetValue = if (expanded) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.COLOR),
        label = "queueContent",
    )

    Surface(
        modifier = modifier
            .width(widthAnimated)
            .height(heightAnimated)
            .graphicsLayer { this.alpha = alpha }
            .testTag(ChatInputTags.QUEUE_CARD)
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
            // 收起态内容：标题 + 计数，展开时淡出
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(ChatInputGeometry.QueueCardPadding)
                    .graphicsLayer { this.alpha = 1f - contentProgress }
                    .clipToBounds(),
                verticalArrangement = Arrangement.Center,
            ) {
                Text(
                    text = stringResource(R.string.queue_title),
                    modifier = Modifier.height(ChatInputGeometry.QueueCardTitleHeight),
                    fontSize = ChatInputGeometry.QueueCardTitleSize,
                    lineHeight = ChatInputGeometry.QueueCardTitleSize,
                    fontWeight = FontWeight.Medium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                )
                Spacer(Modifier.height(ChatInputGeometry.QueueCardPadding / 2))
                Text(
                    text = stringResource(R.string.queue_count, count),
                    fontSize = ChatInputGeometry.QueueCardTitleSize,
                    lineHeight = ChatInputGeometry.QueueCardTitleSize,
                    color = MaterialTheme.colorScheme.onSurface,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            // 展开态内容：全量列表，淡入
            if (contentProgress > 0f) {
                LazyColumn(
                    modifier = Modifier
                        .fillMaxSize()
                        .graphicsLayer { this.alpha = contentProgress }
                        .padding(ChatInputGeometry.QueueCardPadding),
                    verticalArrangement = Arrangement.spacedBy(ChatInputGeometry.DrawerTabGap),
                ) {
                    itemsIndexed(queued, key = { _, item -> item.id }) { index, item ->
                        QueueTab(
                            item = item,
                            index = index,
                            cardWidth = widthAnimated,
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
 * - 高：由内容决定（收起 = FAB，展开 = 列表），用 animateContentSize 自动动画；
 * - 圆角：从 FAB 圆角插值到浮窗圆角；
 * - 内容：图标 ↔ 列表。
 *
 * 不存在第二个对象，因此不会出现「两层叠着」。
 */
@Composable
private fun MoreToolsFab(
    size: Dp,
    iconSize: Dp,
    slot: Dp,
    reveal: Float,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    expanded: Boolean = false,
    items: List<InputMenuItem> = emptyList(),
    cardWidth: Dp = 0.dp,
    onSelect: (InputMenuItem) -> Unit = {},
) {
    if (slot <= 0.dp) return
    // 同一个 View 的边界插值：宽、高、圆角都从起点长到终点
    val width by animateDpAsState(
        targetValue = if (expanded) cardWidth else slot,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "moreToolsWidth",
    )
    // 高度直接插值到上限 384dp，不再由内容决定
    val height by animateDpAsState(
        targetValue = if (expanded) ChatInputGeometry.FloatingCardMaxHeight else slot,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "moreToolsHeight",
    )
    val corner by animateDpAsState(
        targetValue = if (expanded) ChatInputGeometry.QueueCardRadius else ChatInputGeometry.FabRadius,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "moreToolsRadius",
    )
    // 内容 Fade 进度：图标淡出、列表淡入
    val contentProgress by animateFloatAsState(
        targetValue = if (expanded) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.COLOR),
        label = "moreToolsContent",
    )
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

    Box(
        modifier = modifier
            .width(width)
            .height(height)
            .clip(RoundedCornerShape(corner))
            .background(containerColor)
            .testTag(ChatInputTags.MORE_TOOLS_FAB)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = onClick,
            ),
        contentAlignment = Alignment.Center,
    ) {
        // 图标固定在中心，只淡出，不位移
        Icon(
            imageVector = Icons.Rounded.Handyman,
            contentDescription = stringResource(R.string.more_tools),
            tint = MaterialTheme.colorScheme.onPrimaryContainer,
            modifier = Modifier
                .size(iconSize)
                .graphicsLayer { this.alpha = 1f - contentProgress },
        )
        // 列表淡入，覆盖在图标之上
        if (contentProgress > 0f) {
            LazyColumn(
                modifier = Modifier
                    .fillMaxSize()
                    .graphicsLayer { this.alpha = contentProgress }
                    .padding(ChatInputGeometry.QueueCardPadding),
                verticalArrangement = Arrangement.spacedBy(ChatInputGeometry.DrawerTabGap),
            ) {
                itemsIndexed(items) { index, item ->
                    InputMenuTab(
                        item = item,
                        cardWidth = cardWidth,
                        onClick = { onSelect(item) },
                        tag = ChatInputTags.drawerTab(index),
                        modifier = Modifier.animateItem(),
                    )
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

    // 按下反馈：与输入栏按钮同一套节奏，缩到 0.98 并压暗一档
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val pressScale by animateFloatAsState(
        targetValue = if (pressed) 0.98f else 1f,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "queueTabPress",
    )

    val textMaxWidth = drawerTabTextMaxWidth(
        cardWidth = cardWidth,
        hasIcon = false,
    ) - ChatInputGeometry.QueueActionBlockWidth - ChatInputGeometry.DrawerTabIconGap

    Row(
        modifier = modifier
            .fillMaxWidth()
            .height(ChatInputGeometry.DrawerTabHeight)
            .testTag(ChatInputTags.queueItem(index))
            .graphicsLayer {
                this.alpha = alpha
                // 从下方 8dp 浮上来，与滚动过渡的方向一致
                translationY = (1f - alpha) * 8.dp.toPx()
                scaleX = pressScale
                scaleY = pressScale
            }
            .clip(RoundedCornerShape(16.dp))
            .background(MaterialTheme.colorScheme.surfaceContainerHigh.copy(alpha = 0.6f))
            .clickable(
                interactionSource = interactionSource,
                indication = LocalIndication.current,
                onClick = {},
            )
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
                    .height(ChatInputGeometry.DrawerTabTitleHeight)
                    .widthIn(max = textMaxWidth),
            ) { key ->
                Text(
                    text = stringResource(R.string.queue_item_title, key as Int),
                    modifier = Modifier.height(ChatInputGeometry.DrawerTabTitleHeight),
                    fontSize = ChatInputGeometry.DrawerTabTitleSize,
                    lineHeight = ChatInputGeometry.DrawerTabTitleSize,
                    fontWeight = FontWeight.Bold,
                    color = MaterialTheme.colorScheme.onSurface,
                    maxLines = 1,
                )
            }
            Spacer(Modifier.height(ChatInputGeometry.DrawerTabSubtitleGap))
            // 副标题 = 消息正文
            ScrollingContent(
                contentKey = item.content,
                modifier = Modifier
                    .height(ChatInputGeometry.DrawerTabSubtitleHeight)
                    .widthIn(max = textMaxWidth),
            ) { key ->
                Text(
                    text = key as String,
                    modifier = Modifier.height(ChatInputGeometry.DrawerTabSubtitleHeight),
                    fontSize = ChatInputGeometry.DrawerTabSubtitleSize,
                    lineHeight = ChatInputGeometry.DrawerTabSubtitleSize,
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
 * - 高度 16 + 16 + 4 + 12 + 16；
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
            .height(ChatInputGeometry.DrawerTabHeight)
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
                modifier = Modifier.height(ChatInputGeometry.DrawerTabTitleHeight),
                fontSize = ChatInputGeometry.DrawerTabTitleSize,
                lineHeight = ChatInputGeometry.DrawerTabTitleSize,
                fontWeight = FontWeight.Bold,
                color = MaterialTheme.colorScheme.onSurface,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Spacer(Modifier.height(ChatInputGeometry.DrawerTabSubtitleGap))
            Text(
                text = item.subtitle,
                modifier = Modifier.height(ChatInputGeometry.DrawerTabSubtitleHeight),
                fontSize = ChatInputGeometry.DrawerTabSubtitleSize,
                lineHeight = ChatInputGeometry.DrawerTabSubtitleSize,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}
