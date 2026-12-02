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
import androidx.compose.material.icons.rounded.Mic
import androidx.compose.material.icons.rounded.ChatBubbleOutline
import androidx.compose.material.icons.rounded.Memory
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
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.isSpecified
import androidx.compose.ui.draw.clipToBounds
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

/** 组内每个位置对应的外侧圆角系数：1 = 外圆角，0 = 内圆角。 */
internal fun ButtonSlot.outerStart(): Float = when (this) {
    ButtonSlot.SINGLE, ButtonSlot.START -> 1f
    else -> 0f
}

internal fun ButtonSlot.outerEnd(): Float = when (this) {
    ButtonSlot.SINGLE, ButtonSlot.END -> 1f
    else -> 0f
}

/**
 * 连续版拼接形状。
 *
 * 两个系数分别表示「左端 / 右端是不是组的外缘」。
 * 用系数而不是 [ButtonSlot] 枚举，是为了让组尾转移时圆角能插值，
 * 而不是在某一帧突然从内圆角跳成外圆角。
 */
internal fun segmentShape(
    outerStart: Float,
    outerEnd: Float,
    pressProgress: Float = 0f,
): Shape {
    val outer = ChatInputMetrics.ButtonRadius
    val inner = lerp(ChatInputMetrics.SegmentInnerRadius, outer, pressProgress)
    fun corner(outerness: Float) = lerp(inner, outer, outerness.coerceIn(0f, 1f))
    return RoundedCornerShape(
        topStart = corner(outerStart),
        bottomStart = corner(outerStart),
        topEnd = corner(outerEnd),
        bottomEnd = corner(outerEnd),
    )
}

/**
 * 拼接样式：外缘用 [ChatInputMetrics.ButtonRadius]，
 * 朝向相邻按钮的角收窄到 [ChatInputMetrics.SegmentInnerRadius]。
 *
 * 这是「外大圆内小圆」：组内只有两端朝外的角是完整圆角，
 * 中间所有相邻面都收窄，拼起来才像一整颗胶囊。
 *
 * [pressProgress] 从 0 到 1 时，所有角一起插值到外圆角，
 * 按下时按钮会“弹圆”一点。
 */
internal fun segmentShape(slot: ButtonSlot, pressProgress: Float = 0f): Shape =
    segmentShape(slot.outerStart(), slot.outerEnd(), pressProgress)

/**
 * 按组内兄弟按钮的可见进度，算出某个按钮两端的外缘系数。
 *
 * [before] / [after] 是左右两侧每个兄弟按钮的可见进度（1 = 完全可见，0 = 已收起）。
 * 当某一侧全部收起时，这一侧才成为组的外缘；收起过程中系数连续变化，
 * 因此组尾转移时圆角是平滑长开的，不会硬切。
 */
internal fun outerEdgeFactors(
    before: List<Float>,
    after: List<Float>,
): Pair<Float, Float> {
    fun product(list: List<Float>) =
        list.fold(1f) { acc, progress -> acc * (1f - progress.coerceIn(0f, 1f)) }
    return product(before) to product(after)
}

/**
 * 按组内实际可见的按钮重算槽位。
 *
 * 发送按钮禁用时会收起，此时它不再是组尾，最后一个可见按钮
 * 必须从 MIDDLE 变成 END，否则右侧会漏出一个内小圆，破坏外形。
 */
internal fun slotForIndex(index: Int, visibleCount: Int): ButtonSlot = when {
    visibleCount <= 1 -> ButtonSlot.SINGLE
    index <= 0 -> ButtonSlot.START
    index >= visibleCount - 1 -> ButtonSlot.END
    else -> ButtonSlot.MIDDLE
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
@OptIn(ExperimentalFoundationApi::class)
internal fun ActionIconButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    slot: ButtonSlot = ButtonSlot.SINGLE,
    // 连续的外缘系数；给了就用它，否则退回 slot 的枚举值
    outerStart: Float = slot.outerStart(),
    outerEnd: Float = slot.outerEnd(),
    toggled: Boolean = false,
    onLongClick: (() -> Unit)? = null,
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
            .clip(segmentShape(outerStart, outerEnd, cornerProgress))
            .background(resolvedContainer)
            .combinedClickable(
                interactionSource = interactionSource,
                indication = ripple(color = resolvedContent),
                enabled = enabled,
                onClick = onClick,
                onLongClick = onLongClick,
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
    /**
     * 组内间距。
     *
     * 含可收起按钮的组要传 [Dp.Unspecified]，
     * 改由每个按钮自带「按可见进度缩放的间隔」。
     * 因为固定间距不会跟着按钮一起消失，补位瞬间会留下一条缝，看起来是硬切。
     */
    spacing: Dp = ChatInputMetrics.SegmentGap,
    content: @Composable RowScope.() -> Unit,
) {
    Row(
        modifier = modifier,
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = if (spacing.isSpecified) {
            Arrangement.spacedBy(spacing)
        } else {
            Arrangement.Start
        },
        content = content,
    )
}

/**
 * 组内间隔：宽度随按钮的可见进度一起收缩。
 *
 * 按钮缩到 0 时这条间隔也到 0，邻居才能无缝补位；
 * 用固定 Spacer 的话，按钮消失了缝还在，会瞬移一下。
 */
@Composable
internal fun SegmentGapSpacer(reveal: Float) {
    val width by animateDpAsState(
        targetValue = ChatInputMetrics.SegmentGap * reveal.coerceIn(0f, 1f),
        animationSpec = tween(
            durationMillis = ChatInputMetrics.MorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "segmentGap",
    )
    Box(Modifier.width(width))
}

@Composable
internal fun MoreButton(
    onClick: () -> Unit,
    slot: ButtonSlot = ButtonSlot.SINGLE,
    outerStart: Float = slot.outerStart(),
    outerEnd: Float = slot.outerEnd(),
    toggled: Boolean = false,
) {
    ActionIconButton(
        onClick = onClick,
        modifier = Modifier.testTag(ChatInputTags.MORE),
        slot = slot,
        outerStart = outerStart,
        outerEnd = outerEnd,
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
 * 收起态是一颗圆，只显示模型图标；展开时图标位置不动，
 * 后面的文本以容器变换插值从图标右侧「滚」出来。
 * 宽度上限按卡片最窄时测算，屏幕变宽不会无限拉长，超长内容省略号截断。
 */
@Composable
internal fun ModelChipButton(
    label: String,
    expanded: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    slot: ButtonSlot = ButtonSlot.SINGLE,
    outerStart: Float = slot.outerStart(),
    outerEnd: Float = slot.outerEnd(),
) {
    val maxWidth = modelChipMaxWidth()
    val width by animateDpAsState(
        targetValue = if (expanded) maxWidth else ChatInputMetrics.ButtonSize,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.MorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "modelChipWidth",
    )
    // 文本以裁剪方式滚出：容器变宽时才露出，避免提前压瘦图标
    val labelWidth by animateDpAsState(
        targetValue = if (expanded) maxWidth - ChatInputMetrics.ButtonSize else 0.dp,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.MorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "modelChipLabelWidth",
    )

    // 点按反馈与图标按钮同款：圆角插值到外圆角，图标同步缩放
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val cornerProgress by animateFloatAsState(
        targetValue = if (pressed) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.PressMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "modelChipPressCorners",
    )
    val iconScale by animateFloatAsState(
        targetValue = if (pressed) ChatInputMetrics.PressIconScale else 1f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.PressMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "modelChipPressIcon",
    )

    Row(
        modifier = modifier
            .height(ChatInputMetrics.ButtonSize)
            .width(width)
            .clip(segmentShape(outerStart, outerEnd, cornerProgress))
            .background(standardButtonColor())
            .clickable(interactionSource = interactionSource, indication = null, onClick = onClick)
            .testTag(ChatInputTags.MODEL_BUTTON),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // 图标固定占一颗圆的宽度，展开时位置不动
        Box(
            modifier = Modifier.size(ChatInputMetrics.ButtonSize),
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
                Icon(
                    imageVector = Icons.Rounded.Memory,
                    contentDescription = stringResource(R.string.model_list_select_model),
                )
            }
        }
        // 文本区随宽度展开，超出即被裁掉，形成滚动回显
        Box(
            modifier = Modifier
                .widthIn(max = maxWidth - ChatInputMetrics.ButtonSize)
                .width(labelWidth)
                .clipToBounds(),
            contentAlignment = Alignment.CenterStart,
        ) {
            if (labelWidth > 0.dp) {
                Text(
                    text = label,
                    modifier = Modifier.padding(
                        end = ChatInputMetrics.ModelChipHorizontalPadding,
                        top = ChatInputMetrics.ModelChipVerticalPadding,
                        bottom = ChatInputMetrics.ModelChipVerticalPadding,
                    ),
                    fontSize = MaterialTheme.typography.labelSmall.fontSize,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

/** 插话：在助手输出过程中追加一句，不打断当前回合。 */
@Composable
internal fun InterjectButton(
    onClick: () -> Unit,
    slot: ButtonSlot = ButtonSlot.SINGLE,
    outerStart: Float = slot.outerStart(),
    outerEnd: Float = slot.outerEnd(),
    enabled: Boolean = true,
) {
    ActionIconButton(
        onClick = onClick,
        modifier = Modifier.testTag(ChatInputTags.INTERJECT),
        slot = slot,
        outerStart = outerStart,
        outerEnd = outerEnd,
        enabled = enabled,
        contentColor = if (enabled) {
            MaterialTheme.colorScheme.onSurfaceVariant
        } else {
            MaterialTheme.colorScheme.onSurface.copy(alpha = 0.38f)
        },
    ) {
        Icon(
            imageVector = Icons.Rounded.ChatBubbleOutline,
            contentDescription = stringResource(R.string.interject),
        )
    }
}

/**
 * 录音按钮。
 *
 * 三个约束：
 * 1. 只有长按才进入录音，短按什么都不做 —— 避免误触把麦克风打开；
 * 2. 进入后保持 Toggle 态，再长按一次或由外部把 [recording] 置回 false 结束；
 * 3. 未配置 ASR 时整块收起：宽度归零并把邻居推开，恢复时从 0 长到 32dp，
 *    与发送按钮的隐藏/恢复是同一套处理。
 */
@Composable
internal fun RecordButton(
    onStartRecording: () -> Unit,
    onStopRecording: () -> Unit,
    slot: ButtonSlot = ButtonSlot.SINGLE,
    outerStart: Float = slot.outerStart(),
    outerEnd: Float = slot.outerEnd(),
    recording: Boolean = false,
    /** ASR 是否已配置；false 时按钮不出现。 */
    asrConfigured: Boolean = false,
    /** 可见进度 0..1，与组内间隔同源。 */
    reveal: Float = if (asrConfigured) 1f else 0f,
    modifier: Modifier = Modifier,
) {
    val revealFraction = reveal.coerceIn(0f, 1f)
    val width = ChatInputMetrics.ButtonSize * revealFraction

    if (width <= 0.dp) return

    Box(
        modifier = modifier
            .height(ChatInputMetrics.ButtonSize)
            .width(width)
            .clipToBounds()
            .testTag(ChatInputTags.RECORD),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .size(ChatInputMetrics.ButtonSize)
                .graphicsLayer {
                    // 宽度没长开时等比缩小，保持正圆
                    scaleX = revealFraction
                    scaleY = revealFraction
                },
        ) {
            ActionIconButton(
                onClick = {
                    // 短按不触发录音，只有长按才算
                },
                onLongClick = {
                    if (recording) onStopRecording() else onStartRecording()
                },
                slot = slot,
                outerStart = outerStart,
                outerEnd = outerEnd,
                toggled = recording,
                contentColor = if (recording) {
                    MaterialTheme.colorScheme.primary
                } else {
                    MaterialTheme.colorScheme.onSurfaceVariant
                },
            ) {
                Icon(
                    imageVector = Icons.Rounded.Mic,
                    contentDescription = stringResource(R.string.record),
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
    outerStart: Float = slot.outerStart(),
    outerEnd: Float = slot.outerEnd(),
    /**
     * 可见进度 0..1，由调用方统一持有。
     *
     * 宽度和组内间隔必须来自同一个数值，否则两者各跑各的动画，
     * 补位时会出现一帧的错位。
     */
    reveal: Float = 1f,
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

    // 禁用态不是把自己压暗，而是从布局里收掉：
    // 宽度归零，两侧按钮随之被推开/收拢，形成容器变换。
    val visible = action != PrimaryAction.DISABLED
    // 宽度直接由 reveal 缩放，与间隔同源，不会错拍
    val revealFraction = reveal.coerceIn(0f, 1f)
    val width = ChatInputMetrics.ButtonSize * revealFraction

    if (width <= 0.dp) return

    Box(
        modifier = Modifier
            .height(ChatInputMetrics.ButtonSize)
            .width(width)
            .clipToBounds()
            .testTag(ChatInputTags.SEND),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .size(ChatInputMetrics.ButtonSize)
                .graphicsLayer {
                    // 宽度还没长开时按比例缩，保持正圆不被压扁
                    scaleX = revealFraction
                    scaleY = revealFraction
                }
                .clip(segmentShape(outerStart, outerEnd, cornerProgress))
                .background(container)
                .combinedClickable(
                    interactionSource = interactionSource,
                    indication = ripple(color = contentColor),
                    enabled = visible,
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
}

@Composable
internal fun QuickMessageButton(
    onClick: () -> Unit,
    slot: ButtonSlot = ButtonSlot.SINGLE,
    outerStart: Float = slot.outerStart(),
    outerEnd: Float = slot.outerEnd(),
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
            .clip(segmentShape(outerStart, outerEnd, cornerProgress))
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
