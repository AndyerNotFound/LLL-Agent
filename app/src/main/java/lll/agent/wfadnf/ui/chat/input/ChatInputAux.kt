package lll.agent.wfadnf.ui.chat.input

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
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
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
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import kotlin.math.sin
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
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "warningProgress",
    )
    val amplitude by animateFloatAsState(
        targetValue = if (running) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "warningAmplitude",
    )
    val tint = warningTint(spec)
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
    // 波纹色：同色半透明，在填充上可见但不抢眼
    val rippleColor = tint.copy(alpha = 0.45f)

    val transition = rememberInfiniteTransition(label = "warningWave")
    val phase by transition.animateFloat(
        initialValue = 0f,
        targetValue = (2f * Math.PI).toFloat(),
        animationSpec = infiniteRepeatable(
            animation = tween(ChatInputTime.WAVE_PERIOD, easing = LinearEasing),
            repeatMode = RepeatMode.Restart,
        ),
        label = "warningPhase",
    )

    Canvas(modifier = modifier.height(ChatInputGeometry.WarningRowHeight)) {
        val h = thickness.toPx()
        val centerY = size.height / 2f
        val top = centerY - h / 2f
        val radius = h / 2f
        val trackCorner = CornerRadius(radius, radius)

        // 底槽：整条轨道，上下对称于中心线
        drawRoundRect(
            color = trackColor,
            topLeft = Offset(0f, top),
            size = Size(size.width, h),
            cornerRadius = trackCorner,
        )

        val filledWidth = size.width * progress
        if (filledWidth <= 0f) return@Canvas

        // 填充：与底槽同高、同中心线、同圆角，只是宽度按比例
        val r = minOf(radius, filledWidth / 2f)
        val fillCorner = CornerRadius(r, r)
        drawRoundRect(
            color = tint,
            topLeft = Offset(0f, top),
            size = Size(filledWidth, h),
            cornerRadius = fillCorner,
        )

        // 波纹：只在填充内部流动；振幅 0 时完全不画
        val amp = (h / 2f) * amplitude.coerceIn(0f, 1f)
        if (amp <= 0.01f) return@Canvas

        val wavelengthPx = 48.dp.toPx()
        val clip = Path().apply {
            addRoundRect(
                RoundRect(
                    left = 0f,
                    top = top,
                    right = filledWidth,
                    bottom = top + h,
                    cornerRadius = fillCorner,
                ),
            )
        }
        clipPath(clip) {
            val band = Path().apply {
                moveTo(0f, centerY)
                val steps = (filledWidth / 3f).toInt().coerceIn(2, 256)
                for (i in 0..steps) {
                    val x = filledWidth * i / steps
                    val theta = (x / wavelengthPx) * 2f * Math.PI.toFloat()
                    lineTo(x, centerY + sin(theta - phase) * amp)
                }
                lineTo(filledWidth, top + h)
                lineTo(0f, top + h)
                close()
            }
            drawPath(band, color = rippleColor)
        }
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
) {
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
    val hasQueue = state.queued.isNotEmpty() && !collapsed
    val queueReveal by animateFloatAsState(
        targetValue = if (hasQueue) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "auxQueueReveal",
    )
    val warningReveal by animateFloatAsState(
        targetValue = if (state.warning.visible && !collapsed) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "auxWarningReveal",
    )

    val gap = ChatInputGeometry.WarningGapToCard
    // FAB 槽位：宽高共用这一个值，隐藏时收到 0，邻居据此连续补位
    val fabSlot = fabSize * fabReveal
    // 队列卡片高度与 FAB 顶边齐平，因此同样由 fabSize 推导
    val queueHeight = fabSize * queueReveal
    val warningHeight = ChatInputGeometry.WarningRowHeight * warningReveal

    val topRowVisible = (hasQueue || state.moreTools.visible) && !collapsed
    val topRowHeight = if (topRowVisible) maxOf(fabSlot, queueHeight) else 0.dp
    val contentHeight = if (collapsed) {
        0.dp
    } else {
        topRowHeight +
            (if (topRowVisible) gap else 0.dp) +
            warningHeight +
            (if (warningReveal > 0f) gap else 0.dp)
    }
    if (contentHeight <= 0.dp) return

    Column(
        modifier = modifier
            .fillMaxWidth()
            .height(contentHeight),
        // 贴底排列：预警行固定在底部，顶行向上生长
        verticalArrangement = Arrangement.Bottom,
    ) {
        if (topRowVisible) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.Bottom,
            ) {
                QueueChip(
                    count = state.queued.size,
                    height = queueHeight,
                    alpha = queueReveal,
                    onClick = { onEvent(InputAuxEvent.QueueClick) },
                    modifier = Modifier.weight(1f),
                )
                Spacer(Modifier.width(ChatInputGeometry.QueueCardGapToFab * fabReveal))
                MoreToolsFab(
                    size = fabSize,
                    iconSize = state.moreTools.size.iconSize,
                    slot = fabSlot,
                    reveal = fabReveal,
                    onClick = { onEvent(InputAuxEvent.MoreToolsClick) },
                )
            }
            Spacer(Modifier.height(gap))
        }

        if (warningReveal > 0f) {
            ContextWarningRow(spec = state.warning, running = running)
        }
        // 预警行与卡片顶边之间固定 8dp
        Spacer(Modifier.height(gap))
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
    height: Dp,
    alpha: Float,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    if (height <= 0.dp) return
    val radius = minOf(ChatInputGeometry.QueueCardRadius, height / 2)
    Surface(
        modifier = modifier
            .height(height)
            .graphicsLayer { this.alpha = alpha }
            .testTag(ChatInputTags.QUEUE_CARD)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = onClick,
            ),
        shape = RoundedCornerShape(radius),
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        border = BorderStroke(
            ChatInputGeometry.CardStrokeWidth,
            MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f),
        ),
        tonalElevation = 0.dp,
    ) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(ChatInputGeometry.QueueCardPadding)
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
    }
}

/**
 * 更多工具 FAB。
 *
 * [slot] 是它在布局里占的宽度：显隐与换尺寸都从这一个动画值走，
 * 因此它收起时队列卡片是**连续**长开的，不是等它消失后瞬跳补位。
 *
 * 内容用 [graphicsLayer] 缩放而不是改自己的尺寸：
 * 布局宽度由 [slot] 统一给出，避免两套尺寸各跑各的动画。
 */
@Composable
private fun MoreToolsFab(
    size: Dp,
    iconSize: Dp,
    slot: Dp,
    reveal: Float,
    onClick: () -> Unit,
) {
    if (slot <= 0.dp) return
    val progress = reveal.coerceIn(0f, 1f)
    val radius = minOf(ChatInputGeometry.FabRadius, size / 2)

    Box(
        modifier = Modifier
            .width(slot)
            .height(size),
        contentAlignment = Alignment.BottomEnd,
    ) {
        Box(
            modifier = Modifier
                .size(size)
                .graphicsLayer {
                    scaleX = progress
                    scaleY = progress
                    transformOrigin = TransformOrigin(1f, 1f)
                    alpha = progress
                }
                .testTag(ChatInputTags.MORE_TOOLS_FAB)
                .clip(RoundedCornerShape(radius))
                .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                .clickable(
                    interactionSource = remember { MutableInteractionSource() },
                    indication = null,
                    onClick = onClick,
                ),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = Icons.Rounded.Handyman,
                contentDescription = stringResource(R.string.more_tools),
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.size(iconSize),
            )
        }
    }
}

/**
 * 浮窗卡片：FAB 菜单与队列全量列表共用。
 *
 * ## 为什么必须常驻组合
 *
 * 之前它在调用方被 `if (open) { FloatingCard(...) }` 包着：节点在展开的那一刻才第一次组合，
 * `animateFloatAsState` 的初始值直接等于目标值 1，动画根本没有起点 —— 所以「完全没有动画」。
 *
 * 现在调用方**始终组合**它，由 [visible] 驱动进度：0 → 1 进场，1 → 0 退场，
 * 完全收起后才把自己从绘制树里摘掉（状态仍然保留，下次还能重新播放）。
 *
 * 变换是 view 级：`graphicsLayer` 缩放 + 透明度，锚点在右下角，
 * 也就是从 FAB 那一角长出来。布局尺寸（宽、最大高）一次算好，动画期间不重新测量。
 *
 * 没有投影阴影 —— 与输入栏其余部分一致，只用 2dp 描边区分层次。
 */
@Composable
internal fun FloatingCard(
    visible: Boolean,
    width: Dp,
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    val progress by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "floatingCardProgress",
    )
    val p = progress.coerceIn(0f, 1f)
    // 完全收起：不参与布局也不绘制，但状态留在树上，下次仍从 0 开始播
    if (p <= 0f) return

    Surface(
        modifier = modifier
            .width(width)
            .heightIn(max = ChatInputGeometry.FloatingCardMaxHeight)
            .graphicsLayer {
                scaleX = p
                scaleY = p
                transformOrigin = TransformOrigin(1f, 1f)
                alpha = p
            }
            .testTag(ChatInputTags.FLOATING_CARD),
        shape = RoundedCornerShape(ChatInputGeometry.QueueCardRadius),
        color = MaterialTheme.colorScheme.surfaceContainer,
        border = BorderStroke(
            ChatInputGeometry.CardStrokeWidth,
            MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f),
        ),
        tonalElevation = 0.dp,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(ChatInputGeometry.DrawerPadding),
        ) {
            content()
        }
    }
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
) {
    val hasIcon = item.icon != null
    val textMaxWidth = drawerTabTextMaxWidth(cardWidth, hasIcon)
    Row(
        modifier = modifier
            .fillMaxWidth()
            .height(ChatInputGeometry.DrawerTabHeight)
            .testTag(tag)
            .clip(RoundedCornerShape(ChatInputGeometry.DrawerTabRadius))
            .background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .clickable(onClick = onClick)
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
                    modifier = Modifier.size(ChatInputGeometry.DrawerTabIconSize),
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

/** 浮窗里的菜单列表（FAB 用）。 */
@Composable
internal fun FloatingMenuList(
    items: List<InputMenuItem>,
    cardWidth: Dp,
    onSelect: (InputMenuItem) -> Unit,
) {
    LazyColumn(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(ChatInputGeometry.DrawerTabGap),
    ) {
        itemsIndexed(items) { index, item ->
            InputMenuTab(
                item = item,
                cardWidth = cardWidth,
                onClick = { onSelect(item) },
                tag = ChatInputTags.drawerTab(index),
            )
        }
    }
}

/** 浮窗里的队列全量列表。 */
@Composable
internal fun FloatingQueueList(
    queued: List<QueuedMessage>,
    onEdit: (QueuedMessage) -> Unit,
    onCancel: (QueuedMessage) -> Unit,
) {
    LazyColumn(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(ChatInputGeometry.QueueCardPadding),
    ) {
        itemsIndexed(queued, key = { _, item -> item.id }) { index, item ->
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = ChatInputGeometry.QueueActionSize)
                    .testTag(ChatInputTags.queueItem(index)),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = item.content,
                    modifier = Modifier.weight(1f),
                    fontSize = ChatInputGeometry.QueueCardTitleSize,
                    lineHeight = ChatInputGeometry.QueueCardTitleSize,
                    color = MaterialTheme.colorScheme.onSurface,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                QueueActionButton(
                    icon = Icons.Rounded.Edit,
                    description = stringResource(R.string.queue_edit),
                    onClick = { onEdit(item) },
                )
                QueueActionButton(
                    icon = Icons.Rounded.Close,
                    description = stringResource(R.string.queue_cancel),
                    onClick = { onCancel(item) },
                )
            }
        }
    }
}

@Composable
private fun QueueActionButton(
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    description: String,
    onClick: () -> Unit,
) {
    Box(
        modifier = Modifier
            .size(ChatInputGeometry.QueueActionSize)
            .clip(RoundedCornerShape(ChatInputGeometry.ButtonInnerRadius))
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = onClick,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            imageVector = icon,
            contentDescription = description,
            tint = MaterialTheme.colorScheme.onSurfaceVariant,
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
