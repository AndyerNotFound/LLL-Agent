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
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.Bolt
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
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

/**
 * 直径 32dp 的图标按钮（半径由同心圆得出：24 − 8 = 16dp）。
 *
 * 视觉尺寸就是 [ChatInputMetrics.ButtonSize]，它决定了按钮中心到卡片边缘为 16dp。
 */
@Composable
internal fun ActionIconButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    containerColor: Color = standardButtonColor(),
    contentColor: Color = MaterialTheme.colorScheme.onSurfaceVariant,
    content: @Composable () -> Unit,
) {
    Box(
        modifier = modifier
            .size(ChatInputMetrics.ButtonSize)
            .clip(CircleShape)
            .background(containerColor)
            .clickable(enabled = enabled, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier.size(ChatInputMetrics.IconSize),
            contentAlignment = Alignment.Center,
        ) {
            androidx.compose.runtime.CompositionLocalProvider(
                androidx.compose.material3.LocalContentColor provides contentColor,
            ) {
                content()
            }
        }
    }
}

/**
 * 相邻间距小于 [ChatInputMetrics.GroupGapThreshold] 的按钮并成一组：
 * 共用一块 Standard 背景，拼成一颗胶囊，而不是两个各自独立的圆。
 */
@Composable
internal fun ButtonGroup(
    modifier: Modifier = Modifier,
    content: @Composable RowScope.() -> Unit,
) {
    Row(
        modifier = modifier
            // 组的外圆角也用同心圆半径，而不是直径的一半
            .clip(RoundedCornerShape(ChatInputMetrics.ButtonRadius))
            .background(standardButtonColor()),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(0.dp),
        content = content,
    )
}

/** 组内按钮不再自己铺底，否则会在组背景上叠出两块更亮的圆。 */
@Composable
internal fun GroupedActionIconButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    ActionIconButton(
        onClick = onClick,
        modifier = modifier,
        containerColor = Color.Transparent,
        content = content,
    )
}

@Composable
internal fun MoreButton(onClick: () -> Unit, grouped: Boolean = false) {
    val icon: @Composable () -> Unit = {
        Icon(
            imageVector = Icons.Rounded.Add,
            contentDescription = stringResource(R.string.more_options),
        )
    }
    if (grouped) {
        GroupedActionIconButton(
            onClick = onClick,
            modifier = Modifier.testTag(ChatInputTags.MORE),
            content = icon,
        )
    } else {
        ActionIconButton(
            onClick = onClick,
            modifier = Modifier.testTag(ChatInputTags.MORE),
            content = icon,
        )
    }
}

@Composable
internal fun ModelButton(modelName: String?, onClick: () -> Unit, grouped: Boolean = false) {
    val icon: @Composable () -> Unit = {
        Icon(
            imageVector = Icons.Rounded.Tune,
            contentDescription = modelName ?: stringResource(R.string.model_list_select_model),
        )
    }
    if (grouped) {
        GroupedActionIconButton(
            onClick = onClick,
            modifier = Modifier.testTag(ChatInputTags.MODEL_BUTTON),
            content = icon,
        )
    } else {
        ActionIconButton(
            onClick = onClick,
            modifier = Modifier.testTag(ChatInputTags.MODEL_BUTTON),
            content = icon,
        )
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
internal fun SendButton(
    action: PrimaryAction,
    onClick: () -> Unit,
    onLongClick: (() -> Unit)?,
    grouped: Boolean = false,
) {
    val showStop = action == PrimaryAction.STOP
    val contentColor = when (action) {
        PrimaryAction.STOP -> MaterialTheme.colorScheme.error
        PrimaryAction.DISABLED -> MaterialTheme.colorScheme.onSurface.copy(alpha = 0.38f)
        PrimaryAction.SEND -> MaterialTheme.colorScheme.primary
    }
    val icon: @Composable () -> Unit = {
        Icon(
            imageVector = if (showStop) Icons.Rounded.Close else Icons.Rounded.ArrowUpward,
            contentDescription = stringResource(if (showStop) R.string.stop else R.string.send),
        )
    }

    if (grouped) {
        Box(
            modifier = Modifier
                .size(ChatInputMetrics.ButtonSize)
                .testTag(ChatInputTags.SEND)
                .clip(RoundedCornerShape(ChatInputMetrics.ButtonRadius))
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
                androidx.compose.runtime.CompositionLocalProvider(
                    androidx.compose.material3.LocalContentColor provides contentColor,
                ) {
                    icon()
                }
            }
        }
    } else {
        ActionIconButton(
            onClick = onClick,
            modifier = Modifier.testTag(ChatInputTags.SEND),
            enabled = action != PrimaryAction.DISABLED,
            contentColor = contentColor,
            content = icon,
        )
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
internal fun QuickMessageButton(
    quickMessages: List<QuickMessage>,
    value: String,
    onValueChange: (String) -> Unit,
    grouped: Boolean = false,
) {
    var expanded by remember { mutableStateOf(false) }
    val hapticFeedback = LocalHapticFeedback.current

    val trigger: @Composable () -> Unit = {
        Icon(
            imageVector = Icons.Rounded.Bolt,
            contentDescription = stringResource(R.string.quick_messages),
        )
    }

    Box {
        if (grouped) {
            Box(
                modifier = Modifier
                    .size(ChatInputMetrics.ButtonSize)
                    .clip(RoundedCornerShape(ChatInputMetrics.ButtonRadius))
                    .testTag(ChatInputTags.QUICK)
                    .combinedClickable(onClick = { expanded = !expanded }),
                contentAlignment = Alignment.Center,
            ) {
                Box(
                    modifier = Modifier.size(ChatInputMetrics.IconSize),
                    contentAlignment = Alignment.Center,
                ) {
                    trigger()
                }
            }
        } else {
            ActionIconButton(
                onClick = { expanded = !expanded },
                modifier = Modifier.testTag(ChatInputTags.QUICK),
                content = trigger,
            )
        }

        DropdownMenu(
            expanded = expanded,
            onDismissRequest = { expanded = false },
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
                                expanded = false
                            },
                            onLongClick = {
                                hapticFeedback.performHapticFeedback(HapticFeedbackType.LongPress)
                                onValueChange(quickMessage.content)
                                expanded = false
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
