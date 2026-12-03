package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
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
 *
 * 运行时轨道画成流动的波浪；停止后振幅插值回 0，
 * 相位继续推进，所以是「慢慢平静下来」而不是硬切成直线。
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

    // 相位连续推进：振幅插值时波形不会突然跳位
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
            // 一条正弦带，整体随相位横向平移，形成流动感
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
 * 图层低于输入栏卡片与抽屉：先画，所以永远不会盖住卡片。
 *
 * 这里的组件**不跟随输入栏的 64% 缩放**：附属区尺寸是独立的一套，
 * 保持原始大小。
 */
@Composable
internal fun InputAuxBlock(
    state: InputAuxState,
    running: Boolean,
    onEvent: (InputAuxEvent) -> Unit,
    modifier: Modifier = Modifier,
    collapsed: Boolean = false,
) {
    val fabSize = state.moreTools.size.size
    val fabReveal by animateFloatAsState(
        targetValue = if (state.moreTools.visible && !collapsed) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "fabReveal",
    )
    val hasQueue = state.queued.isNotEmpty() && !collapsed
    val queueReveal by animateFloatAsState(
        targetValue = if (hasQueue) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "queueReveal",
    )

    // 顶行高度：队列卡片与 FAB 底边齐平，取较高者
    val topRowHeight = if (hasQueue || state.moreTools.visible) {
        fabSize.coerceAtLeast(ChatInputGeometry.ButtonSize) + ChatInputGeometry.WarningGapToCard
    } else {
        0.dp
    }
    val warningHeight = if (state.warning.visible) ChatInputGeometry.WarningRowHeight else 0.dp
    val contentHeight = if (collapsed) 0.dp
    else topRowHeight + warningHeight + ChatInputGeometry.WarningGapToCard

    val frameHeight by animateFloatAsState(
        targetValue = contentHeight.value,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "auxFrameHeight",
    )
    if (frameHeight <= 0f) return

    Column(
        modifier = modifier
            .fillMaxWidth()
            .height(frameHeight.dp)
            .clipToBounds(),
    ) {
        if (hasQueue || state.moreTools.visible) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.Bottom,
            ) {
                if (hasQueue) {
                    QueueChip(
                        count = state.queued.size,
                        reveal = queueReveal,
                        height = fabSize,
                        onClick = { onEvent(InputAuxEvent.QueueClick) },
                        modifier = Modifier.weight(1f),
                    )
                } else {
                    Spacer(Modifier.weight(1f))
                }
                Spacer(Modifier.width(ChatInputGeometry.QueueCardGapToFab * fabReveal))
                MoreToolsFab(
                    spec = state.moreTools,
                    reveal = fabReveal,
                    onClick = { onEvent(InputAuxEvent.MoreToolsClick) },
                )
            }
            Spacer(Modifier.height(ChatInputGeometry.WarningGapToCard))
        }

        if (state.warning.visible) {
            ContextWarningRow(spec = state.warning, running = running)
        }
        Spacer(Modifier.height(ChatInputGeometry.WarningGapToCard))
    }
}

/**
 * 队列卡片（收起态）。
 *
 * 高度固定等于 FAB 尺寸，**点它不改变自身尺寸**：
 * 展开的全量列表由独立的浮窗承担（[FloatingCard]），
 * 卡片本身只负责「显示还有几条待发」。
 *
 * 显隐是 view 级容器变换：整体从右下方按比例长开，
 * 不重新测量布局，因此底板不会跳动。
 */
@Composable
private fun QueueChip(
    count: Int,
    reveal: Float,
    height: Dp,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val progress = reveal.coerceIn(0f, 1f)
    if (progress <= 0f) return
    Surface(
        modifier = modifier
            .height(height)
            .testTag(ChatInputTags.QUEUE_CARD)
            .graphicsLayer {
                scaleX = progress
                scaleY = progress
                transformOrigin = TransformOrigin(0f, 1f)
                alpha = progress
            }
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = onClick,
            ),
        shape = RoundedCornerShape(ChatInputGeometry.QueueCardRadius),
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
 * 显隐是 view 级容器变换：整体按比例从右下角长开，不改变布局尺寸，
 * 因此不会触发重新测量。右侧固定、向左生长，队列区同步长开。
 */
@Composable
private fun MoreToolsFab(
    spec: MoreToolsFabSpec,
    reveal: Float,
    onClick: () -> Unit,
) {
    val progress = reveal.coerceIn(0f, 1f)
    if (progress <= 0f) return
    val size = spec.size.size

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
            .clip(RoundedCornerShape(ChatInputGeometry.FabRadius))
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
            modifier = Modifier.size(spec.size.iconSize),
        )
    }
}

/**
 * 浮窗卡片：FAB 菜单与队列全量列表共用。
 *
 * 尺寸规则：
 * - 宽度由调用方给出（屏幕宽 − 两侧对称边距）；
 * - 高度**贴合内容**，上限 384dp，超出滚动。
 *
 * 展开/收起是 view 级容器变换：整体从右下角按比例长开，
 * 布局尺寸一次算好，动画期间不重新测量，因此不会抖。
 *
 * 没有投影阴影 —— 与输入栏其余部分一致，只用 2dp 描边区分层次。
 */
@Composable
internal fun FloatingCard(
    visible: Boolean,
    width: Dp,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    val progress by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "floatingCardProgress",
    )
    if (progress <= 0f) return
    val p = progress.coerceIn(0f, 1f)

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
            FloatingCardTab(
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

/** 悬浮卡片里的选项卡：几何与抽屉选项卡一致。 */
@Composable
private fun FloatingCardTab(
    item: InputMenuItem,
    cardWidth: Dp,
    onClick: () -> Unit,
    tag: String,
) {
    val hasIcon = item.icon != null
    val textMaxWidth = drawerTabTextMaxWidth(cardWidth, hasIcon)
    Row(
        modifier = Modifier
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
            Icon(
                imageVector = item.icon!!,
                contentDescription = null,
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.size(ChatInputGeometry.DrawerTabIconSize),
            )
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
