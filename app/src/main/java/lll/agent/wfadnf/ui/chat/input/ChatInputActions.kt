package lll.agent.wfadnf.ui.chat.input

import androidx.compose.foundation.ExperimentalFoundationApi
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
 */
internal fun segmentShape(slot: ButtonSlot): Shape {
    val outer = ChatInputMetrics.ButtonRadius
    val inner = ChatInputMetrics.SegmentInnerRadius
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
 * [toggled] 表示按钮产生的影响仍在持续（如菜单打开、模型面板展开），
 * 此时容器色混入主色，形成 Toggle 态。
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
    // Toggle 态：容器色混入主色，图标换成主色，和普通态区分开
    val resolvedContainer = if (toggled) {
        androidx.compose.ui.graphics.lerp(
            containerColor,
            MaterialTheme.colorScheme.primary,
            ChatInputMetrics.ToggleTintAlpha,
        )
    } else {
        containerColor
    }
    val resolvedContent = if (toggled) MaterialTheme.colorScheme.primary else contentColor

    Box(
        modifier = modifier
            .size(ChatInputMetrics.ButtonSize)
            .clip(segmentShape(slot))
            .background(resolvedContainer)
            .clickable(enabled = enabled, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier.size(ChatInputMetrics.IconSize),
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

    Box(
        modifier = Modifier
            .size(ChatInputMetrics.ButtonSize)
            .testTag(ChatInputTags.SEND)
            .clip(segmentShape(slot))
            .background(standardButtonColor())
            .combinedClickable(
                enabled = action != PrimaryAction.DISABLED,
                onClick = onClick,
                onLongClick = onLongClick.takeIf { action == PrimaryAction.SEND },
            ),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier.size(ChatInputMetrics.IconSize),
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

    Box {
        Box(
            modifier = Modifier
                .size(ChatInputMetrics.ButtonSize)
                .clip(segmentShape(slot))
                .background(
                    if (expanded) {
                        androidx.compose.ui.graphics.lerp(
                            standardButtonColor(),
                            MaterialTheme.colorScheme.primary,
                            ChatInputMetrics.ToggleTintAlpha,
                        )
                    } else {
                        standardButtonColor()
                    },
                )
                .testTag(ChatInputTags.QUICK)
                .combinedClickable(onClick = { onExpandedChange(!expanded) }),
            contentAlignment = Alignment.Center,
        ) {
            Box(
                modifier = Modifier.size(ChatInputMetrics.IconSize),
                contentAlignment = Alignment.Center,
            ) {
                CompositionLocalProvider(
                    LocalContentColor provides if (expanded) {
                        MaterialTheme.colorScheme.primary
                    } else {
                        MaterialTheme.colorScheme.onSurfaceVariant
                    },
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
