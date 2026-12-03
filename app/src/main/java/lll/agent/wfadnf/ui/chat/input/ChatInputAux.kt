package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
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
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.lerp as dpLerp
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
            lineHeight = ChatInputGeometry.WarningTextHeight,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

/**
 * 一体化的进度指示器。
 *
 * 底槽与填充**共用同一条竖直中心线和同一组圆角**，所以两者永远严丝合缝：
 * 之前填充只从中心线往下画，视觉上就比底槽低半个轨道，看起来是错位的。
 *
 * 填充的右端用与底槽相同的圆角收口；波浪只调制上边缘，且被填充区域裁切，
 * 因此不会溢出轨道。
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

        // 填充与底槽同高、同中心线，右端同样圆角
        val r = minOf(radius, filledWidth / 2f)
        val fillCorner = CornerRadius(r, r)
        val amplitudePx = (h * 0.5f) * amplitude
        val wavelengthPx = 48.dp.toPx()

        if (amplitudePx <= 0.01f) {
            // 平静态：直接画一段与底槽同规格的圆角条
            drawRoundRect(
                color = tint,
                topLeft = Offset(0f, top),
                size = Size(filledWidth, h),
                cornerRadius = fillCorner,
            )
        } else {
            // 波浪态：上边缘起伏，下边缘贴着轨道底边，整体被圆角裁切
            val path = Path().apply {
                moveTo(0f, centerY)
                val steps = (filledWidth / 3f).toInt().coerceIn(2, 256)
                for (i in 0..steps) {
                    val x = filledWidth * i / steps
                    val theta = (x / wavelengthPx) * 2f * Math.PI.toFloat()
                    lineTo(x, centerY + sin(theta - phase) * amplitudePx)
                }
                lineTo(filledWidth, top + h)
                lineTo(0f, top + h)
                close()
            }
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
            clipPath(clip) { drawPath(path, color = tint) }
        }
    }
}

/**
 * 卡片上方的附属区：左侧队列卡片、右侧更多工具 FAB，两者底边齐平；
 * 其下是上下文预警行，与卡片顶边相距 8dp。
 *
 * 图层低于输入栏卡片与抽屉：先画，所以永远不会盖住卡片。
 */
@Composable
internal fun InputAuxBlock(
    state: InputAuxState,
    running: Boolean,
    queueExpanded: Boolean,
    toolsExpanded: Boolean,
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

    val topRowHeight = if (hasQueue || state.moreTools.visible) {
        fabSize.coerceAtLeast(ChatInputGeometry.ButtonSize) + ChatInputGeometry.WarningGapToCard
    } else {
        0.dp
    }
    val warningHeight = if (state.warning.visible) ChatInputGeometry.WarningRowHeight else 0.dp
    val contentHeight = if (collapsed) 0.dp
    else topRowHeight + warningHeight + ChatInputGeometry.WarningGapToCard

    val frameHeight by animateDpAsState(
        targetValue = contentHeight,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "auxFrameHeight",
    )
    if (frameHeight <= 0.dp && contentHeight <= 0.dp) return

    Column(
        modifier = modifier
            .fillMaxWidth()
            .height(frameHeight)
            .clipToBounds(),
    ) {
        if (hasQueue || state.moreTools.visible) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.Bottom,
            ) {
                QueueCard(
                    queued = state.queued,
                    expanded = queueExpanded,
                    reveal = queueReveal,
                    collapsedHeight = fabSize,
                    onEvent = onEvent,
                    modifier = Modifier.weight(1f, fill = false),
                )
                if (!hasQueue) Spacer(Modifier.weight(1f))
                // 队列卡片与 FAB 之间固定 8dp，FAB 收起时同步缩掉
                Spacer(Modifier.width(ChatInputGeometry.QueueCardGapToFab * fabReveal))
                MoreToolsFab(
                    spec = state.moreTools,
                    reveal = fabReveal,
                    expanded = toolsExpanded,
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
 * 队列卡片。
 *
 * 容器变换：宽度与高度都从 0 长出来，圆角同步从「半高圆」插值到 8dp，
 * 因此是「从一条缝里长出一张卡」，不是淡入。
 *
 * 收起时高度与 FAB 顶边齐平；展开后最多 384dp，超出滚动。
 * 内边距与圆角按指定固定 8dp，不跟随整体缩放。
 */
@Composable
private fun QueueCard(
    queued: List<QueuedMessage>,
    expanded: Boolean,
    reveal: Float,
    collapsedHeight: Dp,
    onEvent: (InputAuxEvent) -> Unit,
    modifier: Modifier = Modifier,
) {
    if (reveal <= 0f) return
    val progress = reveal.coerceIn(0f, 1f)

    val targetHeight by animateDpAsState(
        targetValue = if (expanded) queueCardMaxHeight() else collapsedHeight,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "queueCardHeight",
    )
    // 容器变换：高度按进度缩放；圆角从半高（胶囊）插值到 8dp
    val height = targetHeight * progress
    val radius = dpLerp(targetHeight / 2f, ChatInputGeometry.QueueCardRadius, progress)

    Surface(
        modifier = modifier
            .height(height)
            .testTag(ChatInputTags.QUEUE_CARD)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = { onEvent(InputAuxEvent.QueueClick) },
            ),
        shape = RoundedCornerShape(radius),
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        tonalElevation = 0.dp,
    ) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(ChatInputGeometry.QueueCardPadding)
                .clipToBounds(),
        ) {
            Text(
                text = stringResource(R.string.queue_title),
                modifier = Modifier.height(ChatInputGeometry.QueueCardTitleHeight),
                fontSize = ChatInputGeometry.QueueCardTitleSize,
                lineHeight = ChatInputGeometry.QueueCardTitleHeight,
                fontWeight = FontWeight.Medium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
            )
            if (expanded) {
                LazyColumn(
                    modifier = Modifier.fillMaxWidth(),
                    contentPadding = PaddingValues(top = ChatInputGeometry.QueueCardPadding),
                    verticalArrangement = Arrangement.spacedBy(
                        ChatInputGeometry.QueueCardPadding,
                    ),
                ) {
                    itemsIndexed(queued, key = { _, item -> item.id }) { index, item ->
                        QueueRow(
                            item = item,
                            index = index,
                            onEdit = { onEvent(InputAuxEvent.EditQueued(item)) },
                            onCancel = { onEvent(InputAuxEvent.CancelQueued(item)) },
                        )
                    }
                }
            } else {
                Text(
                    text = stringResource(R.string.queue_count, queued.size),
                    modifier = Modifier.padding(top = ChatInputGeometry.QueueCardPadding),
                    fontSize = ChatInputGeometry.QueueCardTitleSize,
                    lineHeight = ChatInputGeometry.QueueCardTitleHeight,
                    color = MaterialTheme.colorScheme.onSurface,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

/** 队列里的一行：内容 + `编辑` / `取消`。 */
@Composable
private fun QueueRow(
    item: QueuedMessage,
    index: Int,
    onEdit: () -> Unit,
    onCancel: () -> Unit,
) {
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
            lineHeight = ChatInputGeometry.QueueCardTitleHeight,
            color = MaterialTheme.colorScheme.onSurface,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        QueueActionButton(
            icon = Icons.Rounded.Edit,
            description = stringResource(R.string.queue_edit),
            onClick = onEdit,
        )
        QueueActionButton(
            icon = Icons.Rounded.Close,
            description = stringResource(R.string.queue_cancel),
            onClick = onCancel,
        )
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
 * 更多工具 FAB。
 *
 * 显隐是容器变换：宽、高同时从 0 长到目标尺寸，圆角从半宽（正圆）插值到 12dp，
 * 图标跟着等比缩放。向右收起时右侧固定，左侧被压缩，队列区因此同步长开。
 *
 * 尺寸切换（Small / Medium / Big）也走同一条容器变换：尺寸与图标一起插值，
 * 不是跳一下。
 */
@Composable
private fun MoreToolsFab(
    spec: MoreToolsFabSpec,
    reveal: Float,
    expanded: Boolean,
    onClick: () -> Unit,
) {
    val progress = reveal.coerceIn(0f, 1f)
    if (progress <= 0f) return

    val size by animateDpAsState(
        targetValue = spec.size.size,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "fabSize",
    )
    val iconSize by animateDpAsState(
        targetValue = spec.size.iconSize,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "fabIconSize",
    )
    // 容器变换：宽高按进度缩放，圆角从半宽插值到 12dp
    val width = size * progress
    val height = size * progress
    val radius = dpLerp(size / 2f, ChatInputGeometry.FabRadius, progress)
    val iconScale = progress

    Box(
        modifier = Modifier
            .height(size)
            .width(width)
            .clipToBounds(),
        contentAlignment = Alignment.CenterEnd,
    ) {
        Box(
            modifier = Modifier
                .size(width = width, height = height)
                .testTag(ChatInputTags.MORE_TOOLS_FAB)
                .clip(RoundedCornerShape(radius))
                .background(
                    if (expanded) {
                        MaterialTheme.colorScheme.primary
                    } else {
                        MaterialTheme.colorScheme.surfaceContainerHigh
                    },
                )
                .clickable(onClick = onClick),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = Icons.Rounded.Handyman,
                contentDescription = stringResource(R.string.more_tools),
                tint = if (expanded) {
                    MaterialTheme.colorScheme.onPrimary
                } else {
                    MaterialTheme.colorScheme.onSurfaceVariant
                },
                modifier = Modifier
                    .size(iconSize)
                    .graphicsLayer {
                        scaleX = iconScale
                        scaleY = iconScale
                    },
            )
        }
    }
}

/**
 * 悬浮卡片：FAB 与队列卡片共用的展开面板。
 *
 * 位置规则：**底边对齐 FAB 底边、右边对齐 FAB 右边，左边与右边对称**。
 * 因此宽度 = 屏幕宽 − 两侧相同的边距，而不是卡片内宽。
 *
 * 展开/收起是容器变换：从底边右角那一小块长出来，高度上限 384dp。
 */
@Composable
internal fun FloatingCard(
    visible: Boolean,
    items: List<InputMenuItem>,
    width: Dp,
    onDismiss: () -> Unit,
    onSelect: (InputMenuItem) -> Unit,
    modifier: Modifier = Modifier,
) {
    val progress by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "floatingCardProgress",
    )
    if (progress <= 0f) return
    val p = progress.coerceIn(0f, 1f)

    // 容器变换：高度按进度从 0 长到上限，圆角从半高插值到 24dp
    val maxHeight = ChatInputGeometry.FloatingCardMaxHeight
    val height = maxHeight * p
    val radius = dpLerp(maxHeight / 2f, ChatInputGeometry.QueueCardRadius, p)

    Surface(
        modifier = modifier
            .width(width)
            .height(height)
            .clipToBounds()
            .testTag(ChatInputTags.FLOATING_CARD),
        shape = RoundedCornerShape(radius),
        color = MaterialTheme.colorScheme.surfaceContainer,
        tonalElevation = 0.dp,
        shadowElevation = 6.dp,
    ) {
        LazyColumn(
            modifier = Modifier
                .fillMaxWidth()
                .clipToBounds(),
            contentPadding = PaddingValues(ChatInputGeometry.DrawerPadding),
            verticalArrangement = Arrangement.spacedBy(ChatInputGeometry.DrawerTabGap),
        ) {
            itemsIndexed(items) { index, item ->
                FloatingCardTab(
                    item = item,
                    cardWidth = width,
                    onClick = { onSelect(item) },
                    tag = ChatInputTags.drawerTab(index),
                )
            }
        }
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
                lineHeight = ChatInputGeometry.DrawerTabTitleHeight,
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
                lineHeight = ChatInputGeometry.DrawerTabSubtitleHeight,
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
 * 抽屉、队列卡片、FAB 浮窗共用这一层：谁展开就铺一层，点空白处收起。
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
