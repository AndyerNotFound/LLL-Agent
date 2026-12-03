package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateDpAsState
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
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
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
 * 左侧进度条、右侧文字，两者之间 8dp；文字高 12dp、限宽 128dp，超出省略。
 * 整行高 20dp（文字 12 + 上下各 4 的內边距）。
 *
 * 运行时轨道画成流动的波浪；停止后相位继续跑完一圈再收平，
 * 不会在停下那一帧硬切成直线。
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
            .testTag(ChatInputTags.CONTEXT_WARNING)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = {},
            ),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        WaveProgressTrack(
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
 * 波浪进度轨道。
 *
 * 底槽是常驻的圆角条；填充部分按 [progress] 裁切。
 * [amplitude] 为 0 时是平直的填充，为 1 时是波长 48dp、幅度 2dp 的波浪。
 * 相位用无限循环推进，因此振幅插值时波不会突然跳位。
 */
@Composable
private fun WaveProgressTrack(
    progress: Float,
    amplitude: Float,
    tint: Color,
    modifier: Modifier = Modifier,
) {
    val transition = rememberInfiniteTransition(label = "warningWave")
    val phase by transition.animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(
            animation = tween(ChatInputTime.WAVE_PERIOD, easing = LinearEasing),
            repeatMode = RepeatMode.Restart,
        ),
        label = "warningPhase",
    )
    val thickness = ChatInputGeometry.WarningTrackThickness
    val trackColor = MaterialTheme.colorScheme.surfaceContainerHighest

    Canvas(modifier = modifier.height(ChatInputGeometry.WarningRowHeight)) {
        val trackHeight = thickness.toPx()
        val centerY = size.height / 2f
        val radius = trackHeight / 2f
        val filledWidth = size.width * progress

        // 底槽
        drawRoundRect(
            color = trackColor,
            topLeft = Offset(0f, centerY - radius),
            size = Size(size.width, trackHeight),
            cornerRadius = androidx.compose.ui.geometry.CornerRadius(radius, radius),
        )

        if (filledWidth <= 0f) return@Canvas

        // 填充部分：振幅 0 时退化成平条，振幅 1 时是波
        val amplitudePx = 2.dp.toPx() * amplitude
        val wavelengthPx = 48.dp.toPx()
        val path = Path()
        val steps = (filledWidth / 4f).toInt().coerceAtLeast(2)
        path.moveTo(0f, centerY)
        for (i in 0..steps) {
            val x = filledWidth * i / steps
            val y = centerY + sin((x / wavelengthPx + phase) * 2f * Math.PI.toFloat()) * amplitudePx
            path.lineTo(x, y)
        }
        // 收口成一条与轨道等高的带子，再用圆角裁切
        path.lineTo(filledWidth, centerY + trackHeight / 2f)
        path.lineTo(0f, centerY + trackHeight / 2f)
        path.close()

        val clip = Path().apply {
            addRoundRect(
                androidx.compose.ui.geometry.RoundRect(
                    left = 0f,
                    top = centerY - radius,
                    right = filledWidth,
                    bottom = centerY + radius,
                    cornerRadius = androidx.compose.ui.geometry.CornerRadius(radius, radius),
                ),
            )
        }
        clipPath(clip) {
            drawPath(path, color = tint)
        }
    }
}

/**
 * 卡片上方的附属区：左侧队列卡片、右侧更多工具 FAB，两者底边齐平；
 * 其下是上下文预警行，与卡片顶边相距 8dp。
 *
 * 图层低于输入栏卡片与抽屉：先画，所以永远不会盖住卡片。
 *
 * [collapsed] 为真时（全屏输入）整块收拢：高度压到 0 并淡出，
 * 收的是**外框**而不是内容，因此卡片顶边的位移是连续的。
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
    // FAB 显隐：向右收到 0dp，队列区同步长开，两者用同一个进度
    val fabReveal by animateFloatAsState(
        targetValue = if (state.moreTools.visible && !collapsed) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "fabReveal",
    )
    val hasQueue = state.queued.isNotEmpty() && !collapsed

    // 高度构成：顶行（队列卡片 / FAB，取较高者）+ 8 + 预警行 + 8（贴卡片顶边）
    val topRowHeight = if (hasQueue || state.moreTools.visible) {
        fabSize.coerceAtLeast(ChatInputGeometry.ButtonSize) + ChatInputGeometry.WarningGapToCard
    } else {
        0.dp
    }
    val warningHeight = if (state.warning.visible) ChatInputGeometry.WarningRowHeight else 0.dp
    val contentHeight = when {
        collapsed -> 0.dp
        else -> topRowHeight + warningHeight + ChatInputGeometry.WarningGapToCard
    }
    // 外框高度用容器变换收放：0 时不占位，卡片就能一路顶到屏幕上方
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
                if (hasQueue) {
                    QueueCard(
                        queued = state.queued,
                        expanded = queueExpanded,
                        // 收起时高度与 FAB 顶边齐平，所以必须拿到 FAB 当前尺寸，
                        // 不能写死按钮高度
                        collapsedHeight = fabSize,
                        onEvent = onEvent,
                        modifier = Modifier.weight(1f),
                    )
                } else {
                    Spacer(Modifier.weight(1f))
                }
                // FAB 与队列卡片之间的 8dp，随进度一起缩掉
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
            ContextWarningRow(
                spec = state.warning,
                running = running,
            )
        }
        // 预警条与卡片顶边之间固定 8dp
        Spacer(Modifier.height(ChatInputGeometry.WarningGapToCard))
    }
}

/**
 * 队列卡片。
 *
 * 收起时高度与 FAB 顶边齐平（= FAB 尺寸），圆角 24dp；
 * 展开后最多 384dp，超出滚动。尺寸变化走 384ms 容器变换。
 *
 * 内容：内边距 4dp，标题「消息队列」高 8dp，
 * 下方显示「待发送的消息 N 条」，展开后逐条列出。
 * 每条右侧两个动作：`编辑`（回填输入框并进入编辑中，队列保留）、
 * `取消`（淡出并从队列删除，下方补位）。
 */
@Composable
private fun QueueCard(
    queued: List<QueuedMessage>,
    expanded: Boolean,
    collapsedHeight: Dp,
    onEvent: (InputAuxEvent) -> Unit,
    modifier: Modifier = Modifier,
) {
    val height by androidx.compose.animation.core.animateDpAsState(
        targetValue = if (expanded) {
            queueCardMaxHeight()
        } else {
            queueCardCollapsedHeight(collapsedHeight)
        },
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "queueCardHeight",
    )

    Surface(
        modifier = modifier
            .height(height)
            .testTag(ChatInputTags.QUEUE_CARD)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = { onEvent(InputAuxEvent.QueueClick) },
            ),
        shape = RoundedCornerShape(ChatInputGeometry.QueueCardRadius),
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        tonalElevation = 0.dp,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(ChatInputGeometry.QueueCardPadding)
                .clipToBounds(),
        ) {
            Text(
                text = stringResource(R.string.queue_title),
                modifier = Modifier.height(ChatInputGeometry.QueueCardTitleHeight),
                fontSize = ChatInputGeometry.QueueCardTitleSize,
                lineHeight = ChatInputGeometry.QueueCardTitleSize,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
            )
            if (expanded) {
                LazyColumn(
                    modifier = Modifier.fillMaxWidth(),
                    contentPadding = PaddingValues(top = ChatInputGeometry.QueueCardPadding),
                    verticalArrangement = Arrangement.spacedBy(ChatInputGeometry.QueueCardPadding),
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
                    lineHeight = ChatInputGeometry.QueueCardTitleSize,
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
            lineHeight = ChatInputGeometry.QueueCardTitleSize,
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
 * 尺寸由设置决定（Small 48 / Medium 60 / Big 72），圆角恒为 12dp，
 * 图标 24 / 32 / 48 跟着容器同进度插值 —— 换尺寸时是一段容器变换，
 * 不是跳一下。
 *
 * 显隐：宽度从 0 长到目标尺寸，左侧队列区同步长开（同一个 [reveal]）。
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

    val size by androidx.compose.animation.core.animateDpAsState(
        targetValue = spec.size.size,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "fabSize",
    )
    val iconSize by androidx.compose.animation.core.animateDpAsState(
        targetValue = spec.size.iconSize,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "fabIconSize",
    )
    val slotWidth = size * progress

    Box(
        modifier = Modifier
            .height(size)
            .width(slotWidth)
            .clipToBounds(),
        contentAlignment = Alignment.CenterEnd,
    ) {
        Box(
            modifier = Modifier
                .size(size)
                .graphicsLayer {
                    scaleX = progress
                    scaleY = progress
                    transformOrigin = androidx.compose.ui.graphics.TransformOrigin(1f, 1f)
                }
                .testTag(ChatInputTags.MORE_TOOLS_FAB)
                .clip(RoundedCornerShape(ChatInputGeometry.FabRadius))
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
                modifier = Modifier.size(iconSize),
            )
        }
    }
}

/**
 * 悬浮卡片：FAB 与队列卡片共用的展开面板。
 *
 * 底边对齐 FAB 底边、右边对齐 FAB 右边，宽度与 FAB 左右对称；
 * 最大高度 384dp，圆角 24dp，内容与抽屉卡片同一套选项卡几何。
 */
@Composable
internal fun FloatingCard(
    visible: Boolean,
    items: List<InputMenuItem>,
    cardWidth: Dp,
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

    Surface(
        modifier = modifier
            .width(cardWidth)
            .heightIn(max = ChatInputGeometry.FloatingCardMaxHeight * progress)
            .clip(RoundedCornerShape(ChatInputGeometry.QueueCardRadius))
            .testTag(ChatInputTags.FLOATING_CARD),
        shape = RoundedCornerShape(ChatInputGeometry.QueueCardRadius),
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
                    cardWidth = cardWidth,
                    onClick = { onSelect(item) },
                    tag = ChatInputTags.drawerTab(index),
                )
            }
        }
    }
}

/** 悬浮卡片里的选项卡：几何与抽屉选项卡一致，只是底色更亮一档。 */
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
                fontWeight = androidx.compose.ui.text.font.FontWeight.Bold,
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
