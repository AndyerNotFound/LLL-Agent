package lll.agent.wfadnf.ui.chat.input

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.ui.unit.lerp
import androidx.compose.runtime.remember
import androidx.compose.runtime.getValue
import androidx.compose.material3.ripple
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.animation.core.tween
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.Bolt
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import lll.agent.wfadnf.R

/** 所有动作按钮共用的 Standard 背景。 */
@Composable
internal fun standardButtonColor(): Color = MaterialTheme.colorScheme.surfaceContainerHigh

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

/**
 * 拼接样式：外缘用 [ChatInputMetrics.ButtonRadius]，
 * 朝向相邻按钮的角收窄到 [ChatInputMetrics.SegmentInnerRadius]。
 *
 * [pressProgress] 从 0 到 1 时，所有角一起插值到外圆角，
 * 按下时按钮会“弹圆”一点。
 */
internal fun segmentShape(slot: ButtonSlot, pressProgress: Float = 0f): Shape {
    val outer = ChatInputMetrics.ButtonRadius
    val inner = lerp(ChatInputMetrics.SegmentInnerRadius, outer, pressProgress)
    return when (slot) {
        ButtonSlot.SINGLE -> RoundedCornerShape(outer)
        ButtonSlot.START -> RoundedCornerShape(
            topStart = outer,
            bottomStart = outer,
            topEnd = inner,
            bottomEnd = inner,
        )

        ButtonSlot.MIDDLE -> RoundedCornerShape(inner)
        ButtonSlot.END -> RoundedCornerShape(
            topStart = inner,
            bottomStart = inner,
            topEnd = outer,
            bottomEnd = outer,
        )
    }
}

/**
 * 直径 32dp 的图标按钮，各自铺底，不共享背景。
 *
 * 形状由 [slot] 决定：独立按钮是正圆，拼接组的两端只圆外侧。
 *
 * 交互态：
 * - [toggled]：影响未消失（菜单展开、面板打开），容器色渐入主色。
 * - 按下：四个圆角向外圆角插值，视觉上像被按圆了一点。
 */
@Composable
internal fun ActionIconButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    slot: ButtonSlot = ButtonSlot.SINGLE,
    toggled: Boolean = false,
    containerColor: Color = standardButtonColor(),
    contentColor: Color = MaterialTheme.colorScheme.onSurfaceVariant,
    content: @Composable () -> Unit,
) {
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()

    // Toggle 颜色走渐变，而不是瞬间换色
    val tint by animateFloatAsState(
        targetValue = if (toggled) ChatInputMetrics.ToggleTintAlpha else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.ToggleMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "buttonToggleTint",
    )
    val resolvedContainer = androidx.compose.ui.graphics.lerp(
        containerColor,
        MaterialTheme.colorScheme.primary,
        tint,
    )
    // 图标色按同一进度从常规色过渡到主色
    val resolvedContent = androidx.compose.ui.graphics.lerp(
        contentColor,
        MaterialTheme.colorScheme.primary,
        (tint / ChatInputMetrics.ToggleTintAlpha).coerceIn(0f, 1f),
    )

    // 按下时圆角向外圆角插值
    val cornerProgress by animateFloatAsState(
        targetValue = if (pressed) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.PressMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "buttonPressCorners",
    )
    // 图标同步轻微缩小，形变才看得出来；只用圆角变化太不明显
    val iconScale by animateFloatAsState(
        targetValue = if (pressed) ChatInputMetrics.PressIconScale else 1f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.PressMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "buttonPressIconScale",
    )

    Box(
        modifier = modifier
            .size(ChatInputMetrics.ButtonSize)
            .clip(segmentShape(slot, cornerProgress))
            .background(resolvedContainer)
            .clickable(
                interactionSource = interactionSource,
                indication = ripple(color = resolvedContent),
                enabled = enabled,
                onClick = onClick,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .size(ChatInputMetrics.IconSize)
                .graphicsLayer {
                    scaleX = iconScale
                    scaleY = iconScale
                },
            contentAlignment = Alignment.Center,
        ) {
            CompositionLocalProvider(
                LocalContentColor provides resolvedContent,
            ) {
                content()
            }
        }
    }
}

/**
 * 拼接样式的按钮组。
 *
 * 没有一体化背景：每个按钮各自铺底，之间留 [ChatInputMetrics.SegmentGap]。
 * 组内首尾按钮只圆外侧，朝内的角收窄成 2dp，视觉上仍然连成一段。
 */
@Composable
internal fun ButtonGroup(
    modifier: Modifier = Modifier,
    content: @Composable RowScope.() -> Unit,
) {
    Row(
        modifier = modifier,
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(ChatInputMetrics.SegmentGap),
        content = content,
    )
}

@Composable
internal fun MoreButton(
    onClick: () -> Unit,
    slot: ButtonSlot = ButtonSlot.SINGLE,
    toggled: Boolean = false,
) {
    ActionIconButton(
        onClick = onClick,
        modifier = Modifier.testTag(ChatInputTags.MORE),
        slot = slot,
        toggled = toggled,
    ) {
        Icon(
            imageVector = Icons.Rounded.Add,
            contentDescription = stringResource(R.string.more_options),
        )
    }
}

@Composable
internal fun ModelButton(
    modelName: String?,
    onClick: () -> Unit,
    slot: ButtonSlot = ButtonSlot.SINGLE,
    toggled: Boolean = false,
) {
    ActionIconButton(
        onClick = onClick,
        modifier = Modifier.testTag(ChatInputTags.MODEL_BUTTON),
        slot = slot,
        toggled = toggled,
    ) {
        Icon(
            imageVector = Icons.Rounded.Tune,
            contentDescription = modelName ?: stringResource(R.string.model_list_select_model),
        )
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
internal fun SendButton(
    action: PrimaryAction,
    onClick: () -> Unit,
    onLongClick: (() -> Unit)?,
    slot: ButtonSlot = ButtonSlot.SINGLE,
) {
    val showStop = action == PrimaryAction.STOP
    val contentColor = when (action) {
        PrimaryAction.STOP -> MaterialTheme.colorScheme.error
        PrimaryAction.DISABLED -> MaterialTheme.colorScheme.onSurface.copy(alpha = 0.38f)
        PrimaryAction.SEND -> MaterialTheme.colorScheme.primary
    }
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val cornerProgress by animateFloatAsState(
        targetValue = if (pressed) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.PressMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "sendPressCorners",
    )
    val iconScale by animateFloatAsState(
        targetValue = if (pressed) ChatInputMetrics.PressIconScale else 1f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.PressMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "sendPressIconScale",
    )

    Box(
        modifier = Modifier
            .size(ChatInputMetrics.ButtonSize)
            .testTag(ChatInputTags.SEND)
            .clip(segmentShape(slot, cornerProgress))
            .background(standardButtonColor())
            .combinedClickable(
                interactionSource = interactionSource,
                indication = ripple(color = contentColor),
                enabled = action != PrimaryAction.DISABLED,
                onClick = onClick,
                onLongClick = onLongClick.takeIf { action == PrimaryAction.SEND },
            ),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .size(ChatInputMetrics.IconSize)
                .graphicsLayer {
                    scaleX = iconScale
                    scaleY = iconScale
                },
            contentAlignment = Alignment.Center,
        ) {
            CompositionLocalProvider(
                LocalContentColor provides contentColor,
            ) {
                Icon(
                    imageVector = if (showStop) Icons.Rounded.Close else Icons.Rounded.ArrowUpward,
                    contentDescription = stringResource(
                        if (showStop) R.string.stop else R.string.send,
                    ),
                )
            }
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
internal fun QuickMessageButton(
    quickMessages: List<QuickMessage>,
    value: String,
    onValueChange: (String) -> Unit,
    slot: ButtonSlot = ButtonSlot.SINGLE,
    /** 菜单是否展开；展开期间按钮保持 Toggle 态。 */
    expanded: Boolean,
    onExpandedChange: (Boolean) -> Unit,
) {
    val hapticFeedback = LocalHapticFeedback.current
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()

    // Toggle 颜色与按下圆角都走动画，避免瞬间跳变
    val tint by animateFloatAsState(
        targetValue = if (expanded) ChatInputMetrics.ToggleTintAlpha else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.ToggleMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "quickToggleTint",
    )
    val cornerProgress by animateFloatAsState(
        targetValue = if (pressed) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.PressMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "quickPressCorners",
    )
    val iconScale by animateFloatAsState(
        targetValue = if (pressed) ChatInputMetrics.PressIconScale else 1f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.PressMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "quickPressIconScale",
    )
    val progress = (tint / ChatInputMetrics.ToggleTintAlpha).coerceIn(0f, 1f)
    val container = androidx.compose.ui.graphics.lerp(
        standardButtonColor(),
        MaterialTheme.colorScheme.primary,
        tint,
    )
    val content = androidx.compose.ui.graphics.lerp(
        MaterialTheme.colorScheme.onSurfaceVariant,
        MaterialTheme.colorScheme.primary,
        progress,
    )

    Box {
        Box(
            modifier = Modifier
                .size(ChatInputMetrics.ButtonSize)
                .clip(segmentShape(slot, cornerProgress))
                .background(container)
                .testTag(ChatInputTags.QUICK)
                .combinedClickable(
                    interactionSource = interactionSource,
                    indication = ripple(color = content),
                    onClick = { onExpandedChange(!expanded) },
                ),
            contentAlignment = Alignment.Center,
        ) {
            Box(
                modifier = Modifier
                    .size(ChatInputMetrics.IconSize)
                    .graphicsLayer {
                        scaleX = iconScale
                        scaleY = iconScale
                    },
                contentAlignment = Alignment.Center,
            ) {
                CompositionLocalProvider(
                    LocalContentColor provides content,
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Bolt,
                        contentDescription = stringResource(R.string.quick_messages),
                    )
                }
            }
        }

        DropdownMenu(
            expanded = expanded,
            onDismissRequest = { onExpandedChange(false) },
            modifier = Modifier.widthIn(min = 200.dp, max = 360.dp),
        ) {
            if (quickMessages.isEmpty()) {
                Text(
                    text = stringResource(R.string.quick_messages_empty),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                )
            }

            quickMessages.forEachIndexed { index, quickMessage ->
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .testTag(ChatInputTags.quickItem(index))
                        .combinedClickable(
                            onClick = {
                                onValueChange(appendQuickMessage(value, quickMessage.content))
                                onExpandedChange(false)
                            },
                            onLongClick = {
                                hapticFeedback.performHapticFeedback(HapticFeedbackType.LongPress)
                                onValueChange(quickMessage.content)
                                onExpandedChange(false)
                            },
                        ),
                ) {
                    Column(modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp)) {
                        Text(
                            text = quickMessage.title,
                            style = MaterialTheme.typography.titleMedium,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = quickMessage.content,
                            style = MaterialTheme.typography.bodySmall,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }
    }
}
