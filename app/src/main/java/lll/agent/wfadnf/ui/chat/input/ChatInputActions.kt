package lll.agent.wfadnf.ui.chat.input

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.ui.unit.lerp
import androidx.compose.runtime.remember
import androidx.compose.runtime.getValue
import androidx.compose.material3.ripple
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.animation.core.tween
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.ExperimentalAnimationApi
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material3.Text
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.Bolt
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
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

/**
 * 模型选择按钮。
 *
 * 收起态只是一个圆；输入框展开时通过容器变换插值拉长成一条胶囊，
 * 显示「思考强度 + 当前模型」。宽度上限按卡片最窄时测算，
 * 屏幕变宽不会无限拉长，超长内容省略号截断。
 */
@Composable
internal fun ModelChipButton(
    label: String,
    expanded: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val maxWidth = modelChipMaxWidth()
    // 收起时保留按钮直径，展开时插值到上限
    val width by animateDpAsState(
        targetValue = if (expanded) maxWidth else ChatInputMetrics.ButtonSize,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.MorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "modelChipWidth",
    )
    // 文字同步淡入，避免宽度还没起来就先露出半个字
    val labelAlpha by animateFloatAsState(
        targetValue = if (expanded) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.MorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "modelChipAlpha",
    )

    Box(
        modifier = modifier
            .height(ChatInputMetrics.ButtonSize)
            .widthIn(max = maxWidth)
            .width(width)
            .clip(RoundedCornerShape(ChatInputMetrics.ButtonRadius))
            .background(standardButtonColor())
            .clickable(onClick = onClick)
            .testTag(ChatInputTags.MODEL_BUTTON),
        contentAlignment = Alignment.CenterStart,
    ) {
        Box(
            modifier = Modifier.padding(
                horizontal = ChatInputMetrics.ModelChipHorizontalPadding,
                vertical = ChatInputMetrics.ModelChipVerticalPadding,
            ),
        ) {
            if (labelAlpha > 0f) {
                Text(
                    text = label,
                    modifier = Modifier.graphicsLayer { alpha = labelAlpha },
                    fontSize = MaterialTheme.typography.labelSmall.fontSize,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

@OptIn(ExperimentalFoundationApi::class, ExperimentalAnimationApi::class)
@Composable
internal fun SendButton(
    action: PrimaryAction,
    onClick: () -> Unit,
    onLongClick: (() -> Unit)?,
    slot: ButtonSlot = ButtonSlot.SINGLE,
) {
    val showStop = action == PrimaryAction.STOP
    val visual = sendVisualFor(action)

    // 三态：Toggled 混主色、Error 混错误色、Disabled 不混
    val accent = when (visual) {
        SendVisual.Toggled -> MaterialTheme.colorScheme.primary
        SendVisual.Error -> MaterialTheme.colorScheme.error
        SendVisual.Disabled -> MaterialTheme.colorScheme.onSurface
    }
    val targetTint = when (visual) {
        SendVisual.Toggled, SendVisual.Error -> ChatInputMetrics.ToggleTintAlpha
        SendVisual.Disabled -> 0f
    }
    val targetContent = when (visual) {
        SendVisual.Toggled -> MaterialTheme.colorScheme.primary
        SendVisual.Error -> MaterialTheme.colorScheme.error
        SendVisual.Disabled -> MaterialTheme.colorScheme.onSurface.copy(alpha = 0.38f)
    }

    // 颜色渐变：容器与图标共用同一段时长
    val tint by animateFloatAsState(
        targetValue = targetTint,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.SendMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "sendTint",
    )
    val contentColor by animateColorAsState(
        targetValue = targetContent,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.SendMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "sendContentColor",
    )
    val container = androidx.compose.ui.graphics.lerp(standardButtonColor(), accent, tint)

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
            .background(container)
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
            // 内容滚动过渡：旧图标向上退出，新图标从下方进入
            AnimatedContent(
                targetState = showStop,
                transitionSpec = {
                    (slideInVertically(
                        animationSpec = tween(
                            ChatInputMetrics.SendMorphMillis,
                            easing = ChatInputExpandEasing,
                        ),
                        initialOffsetY = { it },
                    ) + fadeIn()) togetherWith (slideOutVertically(
                        animationSpec = tween(
                            ChatInputMetrics.SendMorphMillis,
                            easing = ChatInputExpandEasing,
                        ),
                        targetOffsetY = { -it },
                    ) + fadeOut())
                },
                label = "sendIcon",
            ) { stop ->
                CompositionLocalProvider(
                    LocalContentColor provides contentColor,
                ) {
                    Icon(
                        imageVector = if (stop) Icons.Rounded.Close else Icons.Rounded.ArrowUpward,
                        contentDescription = stringResource(
                            if (stop) R.string.stop else R.string.send,
                        ),
                    )
                }
            }
        }
    }
}

@Composable
internal fun QuickMessageButton(
    onClick: () -> Unit,
    slot: ButtonSlot = ButtonSlot.SINGLE,
    /** 面板是否展开；展开期间按钮保持 Toggle 态。 */
    expanded: Boolean,
) {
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

    Box(
        modifier = Modifier
            .size(ChatInputMetrics.ButtonSize)
            .clip(segmentShape(slot, cornerProgress))
            .background(container)
            .testTag(ChatInputTags.QUICK)
            .clickable(
                interactionSource = interactionSource,
                indication = ripple(color = content),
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
                LocalContentColor provides content,
            ) {
                Icon(
                    imageVector = Icons.Rounded.Bolt,
                    contentDescription = stringResource(R.string.quick_messages),
                )
            }
        }
    }
}
