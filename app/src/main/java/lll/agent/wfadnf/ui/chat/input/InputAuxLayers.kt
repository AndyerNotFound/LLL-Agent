package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Handyman
import androidx.compose.material.icons.rounded.Queue
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import lll.agent.wfadnf.R

/**
 * 队列里的一条待发消息。
 *
 * 只是数据；输入栏不持有队列本身，回填由调用方在 [InputAuxEvent.RefillQueued] 里完成。
 */
@Immutable
data class QueuedMessage(
    val id: String,
    val content: String,
)

/**
 * 上下文预警进度条的设置项。
 *
 * 高度由内容自动推导，见 [contextWarningHeight]；调用方不需要自己算。
 */
@Immutable
data class ContextWarningSpec(
    val visible: Boolean = false,
    /** 占用比例 0..1，由上下文用量算出。 */
    val progress: Float = 0f,
    /** 轨道厚度。 */
    val trackThickness: Dp = ChatInputMetrics.WarningTrackThickness,
    /** 轨道上下留白，决定整块高度。 */
    val verticalPadding: Dp = ChatInputMetrics.WarningVerticalPadding,
    /** 轨道与卡片顶边之间的距离。 */
    val gapToCard: Dp = ChatInputMetrics.WarningGapToCard,
    /** 自定义颜色；不指定时按进度自动选色。 */
    val tint: Color = Color.Unspecified,
)

/** 队列消息占位符的设置项，宽度按内容自适应并受 [maxWidth] 约束。 */
@Immutable
data class QueueMessageSpec(
    val maxWidth: Dp = ChatInputMetrics.QueueChipMaxWidth,
    val horizontalPadding: Dp = ChatInputMetrics.QueueChipHorizontalPadding,
    val verticalPadding: Dp = ChatInputMetrics.QueueChipVerticalPadding,
    /** 与下方进度条之间的距离。 */
    val gapToWarning: Dp = ChatInputMetrics.QueueChipGap,
)

/** 更多工具 FAB 的设置项；高度与宽度由 [size] 同时决定。 */
@Immutable
data class MoreToolsFabSpec(
    val visible: Boolean = false,
    val size: Dp = ChatInputMetrics.MoreToolsFabSize,
    val cornerRadius: Dp = ChatInputMetrics.MoreToolsFabRadius,
    /** 与左侧队列消息之间的距离。 */
    val gapToQueue: Dp = ChatInputMetrics.MoreToolsFabGap,
)

/** 卡片上方附属区的完整状态。 */
@Immutable
data class InputAuxState(
    val warning: ContextWarningSpec = ContextWarningSpec(),
    val queuedMessage: QueuedMessage? = null,
    val queueSpec: QueueMessageSpec = QueueMessageSpec(),
    val moreTools: MoreToolsFabSpec = MoreToolsFabSpec(),
)

/** 附属区的交互出口，统一成一个回调。 */
sealed interface InputAuxEvent {
    /** 点了预警进度条。 */
    data object WarningClick : InputAuxEvent

    /** 点了队列消息（查看 / 编辑）。 */
    data class QueuedMessageClick(val message: QueuedMessage) : InputAuxEvent

    /** 要求把队列消息回填到输入框继续编辑。 */
    data class RefillQueued(val message: QueuedMessage) : InputAuxEvent

    /** 点了更多工具。 */
    data object MoreToolsClick : InputAuxEvent
}

/**
 * 预警进度条的可见高度。
 *
 * 收起时为 0，展开时是「轨道 + 上下留白」。高度由规格推导，
 * 调用方只改 [ContextWarningSpec.visible]，不用自己算尺寸。
 */
internal fun contextWarningHeight(spec: ContextWarningSpec): Dp =
    if (!spec.visible) 0.dp else spec.trackThickness + spec.verticalPadding * 2

/** 按占用比例决定轨道颜色：过半转警示，接近满转错误。 */
@Composable
internal fun warningTint(spec: ContextWarningSpec): Color = when {
    spec.tint != Color.Unspecified -> spec.tint
    spec.progress >= ChatInputMetrics.WarningCriticalThreshold ->
        MaterialTheme.colorScheme.error

    spec.progress >= ChatInputMetrics.WarningCautionThreshold ->
        MaterialTheme.colorScheme.tertiary

    else -> MaterialTheme.colorScheme.primary
}

/**
 * 卡片上方的附属区：队列消息 + 更多工具 FAB，其下是上下文预警进度条。
 *
 * 三者的层叠都低于输入栏卡片与滑出面板：它们先画、卡片后画，
 * 因此任何时候都不会盖住卡片本身。
 *
 * 整块挂在卡片顶边之上 [ContextWarningSpec.gapToCard] 处；
 * 队列消息在进度条上方 [QueueMessageSpec.gapToWarning] 处。
 */
@Composable
internal fun InputAuxBlock(
    state: InputAuxState,
    onEvent: (InputAuxEvent) -> Unit,
    modifier: Modifier = Modifier,
    /** 全屏输入时整块滑入收起。 */
    collapsed: Boolean = false,
) {
    val warningHeight by animateDpAsState(
        targetValue = if (collapsed) 0.dp else contextWarningHeight(state.warning),
        animationSpec = tween(
            durationMillis = ChatInputMetrics.WarningMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "warningHeight",
    )
    val contentAlpha by animateFloatAsState(
        targetValue = if (collapsed) 0f else 1f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.WarningMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "auxAlpha",
    )

    // FAB 的容器变换进度：宽度与间隔共用，收起时一起缩到 0
    val fabReveal by animateFloatAsState(
        targetValue = if (state.moreTools.visible && !collapsed) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.WarningMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "fabReveal",
    )

    val showQueueRow = !collapsed &&
        (state.queuedMessage != null || state.moreTools.visible)
    if (warningHeight <= 0.dp && !showQueueRow) return

    Column(
        modifier = modifier.fillMaxWidth(),
        horizontalAlignment = Alignment.Start,
    ) {
        // ── 队列消息 + 更多工具 ───────────────────────────────────────
        if (showQueueRow) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = ChatInputMetrics.EdgePadding),
                // 底边对齐：队列消息与 FAB 的底部水平线必须齐平，
                // 任何一个的尺寸变化都不能把另一个推走
                verticalAlignment = Alignment.Bottom,
            ) {
                state.queuedMessage?.let { message ->
                    QueueMessageChip(
                        message = message,
                        spec = state.queueSpec,
                        alpha = contentAlpha,
                        // 占剩余空间但按内容收缩：
                        // FAB 长开时这块同步变窄，两者不会互相推到行外
                        modifier = Modifier.weight(1f, fill = false),
                        onClick = { onEvent(InputAuxEvent.QueuedMessageClick(message)) },
                        onLongClick = { onEvent(InputAuxEvent.RefillQueued(message)) },
                    )
                }
                if (state.queuedMessage == null) {
                    Spacer(Modifier.weight(1f))
                }
                // FAB 走容器变换：宽度从 0dp 长到规格宽度，而不是淡入淡出。
                // 间隔也随进度缩放，收起时不会留一条缝。
                MoreToolsFab(
                    spec = state.moreTools,
                    reveal = if (collapsed) 0f else fabReveal,
                    onClick = { onEvent(InputAuxEvent.MoreToolsClick) },
                )
            }
            Spacer(Modifier.height(state.queueSpec.gapToWarning))
        }

        // ── 上下文预警进度条 ─────────────────────────────────────────
        // 高度从 0 长出来，视觉上像是从卡片顶边挤出来的
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = ChatInputMetrics.EdgePadding)
                .height(warningHeight)
                .clipToBounds(),
        ) {
            if (warningHeight > 0.dp) {
                ContextWarningBar(
                    spec = state.warning,
                    alpha = contentAlpha,
                    tint = warningTint(state.warning),
                    onClick = { onEvent(InputAuxEvent.WarningClick) },
                )
            }
        }
    }
}

/** 队列消息占位符：图标 + 单行内容，宽度按内容自适应。 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun QueueMessageChip(
    message: QueuedMessage,
    spec: QueueMessageSpec,
    alpha: Float,
    modifier: Modifier = Modifier,
    onClick: () -> Unit,
    onLongClick: () -> Unit,
) {
    Row(
        modifier = modifier
            .widthIn(max = spec.maxWidth)
            .testTag(ChatInputTags.QUEUE_MESSAGE)
            .clip(RoundedCornerShape(ChatInputMetrics.QueueChipRadius))
            .background(MaterialTheme.colorScheme.surfaceContainerHigh.copy(alpha = alpha))
            .combinedClickable(
                onClick = onClick,
                onLongClick = onLongClick,
            )
            .padding(
                horizontal = spec.horizontalPadding,
                vertical = spec.verticalPadding,
            ),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(
            imageVector = Icons.Rounded.Queue,
            contentDescription = null,
            tint = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = alpha),
            modifier = Modifier.size(ChatInputMetrics.QueueChipIconSize),
        )
        Spacer(Modifier.width(ChatInputMetrics.QueueChipIconGap))
        Text(
            text = message.content,
            fontSize = ChatInputMetrics.QueueChipTextSize,
            lineHeight = ChatInputMetrics.QueueChipTextSize,
            color = MaterialTheme.colorScheme.onSurface.copy(alpha = alpha),
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

/** 更多工具 FAB 占位符：容器变换显隐，高度固定为规格尺寸。 */
@Composable
private fun MoreToolsFab(
    spec: MoreToolsFabSpec,
    reveal: Float,
    onClick: () -> Unit,
) {
    val progress = reveal.coerceIn(0f, 1f)
    // 间隔随进度缩放，收起时不留缝
    val gap by animateDpAsState(
        targetValue = spec.gapToQueue * progress,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.WarningMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "fabGap",
    )
    // 宽度 0 → 规格宽度；高度始终等于规格宽度，保证高度与宽度相等
    val width by animateDpAsState(
        targetValue = spec.size * progress,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.WarningMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "fabWidth",
    )

    if (width <= 0.dp) {
        // 完全收起时仍然占位，避免行高变化导致其他元素跳动
        Spacer(Modifier.width(0.dp))
        return
    }

    Row(verticalAlignment = Alignment.Bottom) {
        Spacer(Modifier.width(gap))
        Box(
            modifier = Modifier
                .height(spec.size)
                .width(width)
                .clipToBounds(),
            contentAlignment = Alignment.Center,
        ) {
            Box(
                modifier = Modifier
                    .size(spec.size)
                    .graphicsLayer {
                        // 宽度没长开时等比缩，避免圆角被压扁
                        scaleX = progress
                        scaleY = progress
                    }
                    .testTag(ChatInputTags.MORE_TOOLS_FAB)
                    .clip(RoundedCornerShape(spec.cornerRadius))
                    .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                    .clickable(onClick = onClick),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = Icons.Rounded.Handyman,
                    contentDescription = stringResource(R.string.more_tools),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.size(ChatInputMetrics.MoreToolsFabIconSize),
                )
            }
        }
    }
}

/**
 * 上下文预警进度条。
 *
 * 只是一条轨道加一个按比例填充的条，高度由规格给出。
 * 颜色按占比自动切换，也可以由调用方指定。
 */
@Composable
private fun ContextWarningBar(
    spec: ContextWarningSpec,
    alpha: Float,
    tint: Color,
    onClick: () -> Unit,
) {
    val shape = RoundedCornerShape(spec.trackThickness / 2)
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .height(spec.trackThickness + spec.verticalPadding * 2)
            .testTag(ChatInputTags.CONTEXT_WARNING)
            .clickable(onClick = onClick),
        contentAlignment = Alignment.CenterStart,
    ) {
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(spec.trackThickness)
                .clip(shape)
                .background(
                    MaterialTheme.colorScheme.surfaceContainerHighest.copy(alpha = alpha),
                ),
        )
        Box(
            modifier = Modifier
                .fillMaxWidth(spec.progress.coerceIn(0f, 1f))
                .height(spec.trackThickness)
                .clip(shape)
                .background(tint.copy(alpha = alpha)),
        )
    }
}
