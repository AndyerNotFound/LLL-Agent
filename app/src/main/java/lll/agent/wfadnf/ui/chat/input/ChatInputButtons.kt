package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.Bolt
import androidx.compose.material.icons.rounded.ChatBubbleOutline
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Memory
import androidx.compose.material.icons.rounded.Mic
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.ripple
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.lerp as dpLerp
import lll.agent.wfadnf.R

/** 所有动作按钮共用的底色。 */
@Composable
internal fun standardButtonColor(): Color = MaterialTheme.colorScheme.surfaceContainerHigh

/**
 * 拼接形状。
 *
 * [outerStart] / [outerEnd] 为 1 时该端用外缘圆角（24 − 4 = 20dp），
 * 为 0 时用内缘圆角（4dp）。用连续系数而不是枚举，
 * 组尾转移时圆角才能插值，不会在某一帧硬跳。
 *
 * [pressProgress] 从 0 到 1 时四个角一起插值到外缘圆角，
 * 也就是「把按钮 Container transform 成四边圆角」。
 */
internal fun segmentShape(
    outerStart: Float,
    outerEnd: Float,
    pressProgress: Float = 0f,
): Shape {
    val outer = ChatInputGeometry.ButtonOuterRadius
    val inner = dpLerp(ChatInputGeometry.ButtonInnerRadius, outer, pressProgress)
    fun corner(outerness: Float) = dpLerp(inner, outer, outerness.coerceIn(0f, 1f))
    return RoundedCornerShape(
        topStart = corner(outerStart),
        bottomStart = corner(outerStart),
        topEnd = corner(outerEnd),
        bottomEnd = corner(outerEnd),
    )
}

/**
 * 组内间隔：宽度直接由可见进度缩放，补位时不留缝。
 *
 * 这里**不再自己跑动画**。传进来的 `reveal` 已经是
 * `rememberAnimatedReveal` 的动画值，再套一层 `animateDpAsState`
 * 等于给同一个量接了两级阻尼：间隔永远比按钮慢半拍，
 * 展开时缝先张开、收起时缝后合上，看起来就是「先错位再对齐」。
 * 节奏交给上游那一个进度值，这里只做乘法和夹取。
 */
@Composable
internal fun SegmentGapSpacer(reveal: Float) {
    Box(Modifier.width(ChatInputGeometry.ButtonGap * reveal.coerceIn(0f, 1f)))
}

/**
 * 40dp 图标按钮（[ChatInputGeometry.ButtonSize]，M3 small FAB 那一档，
 * 比 48dp 触控下限小一档）。
 *
 * 交互态：
 * - [toggled]：容器混入主色，走 300ms 色彩渐变，不瞬间换色；
 * - 按下：四角向外缘圆角插值（300ms），图标缩到 0.92。
 *
 * 只有单击，没有长按分支：录音按钮原来把动作挂在长按上、单击是空 lambda，
 * 短按只给涟漪不给结果，TalkBack 也读不出「长按可以录音」。
 * 现在录音改成单击切换，`onLongClick` 参数随之删掉。
 */
@Composable
internal fun ActionIconButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    outerStart: Float = 1f,
    outerEnd: Float = 1f,
    toggled: Boolean = false,
    containerColor: Color = standardButtonColor(),
    contentColor: Color = MaterialTheme.colorScheme.onSurfaceVariant,
    tag: String? = null,
    content: @Composable () -> Unit,
) {
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()

    val tint by animateFloatAsState(
        targetValue = if (toggled) ChatInputGeometry.ToggleTintAlpha else 0f,
        animationSpec = chatInputTween(ChatInputTime.COLOR),
        label = "buttonToggleTint",
    )
    val resolvedContainer = lerp(containerColor, MaterialTheme.colorScheme.primary, tint)
    val resolvedContent = lerp(
        contentColor,
        MaterialTheme.colorScheme.primary,
        (tint / ChatInputGeometry.ToggleTintAlpha).coerceIn(0f, 1f),
    )
    val cornerProgress by animateFloatAsState(
        targetValue = if (pressed) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "buttonPressCorners",
    )
    val iconScale by animateFloatAsState(
        targetValue = if (pressed) ChatInputGeometry.PressIconScale else 1f,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "buttonPressIconScale",
    )

    Box(
        modifier = modifier
            .size(ChatInputGeometry.ButtonSize)
            .then(if (tag != null) Modifier.testTag(tag) else Modifier)
            .clip(segmentShape(outerStart, outerEnd, cornerProgress))
            .background(resolvedContainer)
            .clickable(
                interactionSource = interactionSource,
                indication = ripple(color = resolvedContent),
                enabled = enabled,
                role = Role.Button,
                onClick = onClick,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .size(ChatInputGeometry.ButtonIconSize)
                .graphicsLayer {
                    scaleX = iconScale
                    scaleY = iconScale
                },
            contentAlignment = Alignment.Center,
        ) {
            CompositionLocalProvider(LocalContentColor provides resolvedContent) {
                content()
            }
        }
    }
}

/** 左组：`更多` → `模型选择`，间距固定 2dp。 */
@Composable
internal fun LeftButtonGroup(
    modelLabel: String,
    modelExpanded: Boolean,
    modelMaxWidth: Dp,
    moreToggled: Boolean,
    onMoreClick: () -> Unit,
    onModelClick: () -> Unit,
    modelLogo: (@Composable () -> Unit)? = null,
) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        ActionIconButton(
            onClick = onMoreClick,
            outerStart = 1f,
            outerEnd = 0f,
            toggled = moreToggled,
            tag = ChatInputTags.MORE,
        ) {
            Icon(
                imageVector = Icons.Rounded.Add,
                contentDescription = stringResource(R.string.more_options),
            )
        }
        Spacer(Modifier.width(ChatInputGeometry.ButtonGap))
        // 放不下就整个不组合：chip 宽度收到 0 时若仍然组合，
        // 它会动画到 0 宽，把 40dp 的 logo 位压扁。
        if (modelMaxWidth > 0.dp) {
            ModelChipButton(
                label = modelLabel,
                expanded = modelExpanded,
                maxWidth = modelMaxWidth,
                outerStart = 0f,
                outerEnd = 1f,
                onClick = onModelClick,
                logo = modelLogo,
            )
        }
    }
}

/**
 * 模型选择按钮。
 *
 * 收起：一颗 40dp 的圆（[ChatInputGeometry.ButtonSize] 就是 40dp，M3 small FAB 那一档，
 * 比 48dp 触控下限小一档），
 * 只显示模型 Logo。
 * 展开：Logo 位置不动，右侧以容器变换把「思考强度 + 模型名称」滚出来，
 * 最大宽度到右组左边缘前 2dp 处；右组变宽时实时收窄。
 *
 * 文字用裁切而不是淡入：淡入会让文字看起来是浮上去的，
 * 裁切才是「从 Logo 后面长出来」。
 */
@Composable
internal fun ModelChipButton(
    label: String,
    expanded: Boolean,
    maxWidth: Dp,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    outerStart: Float = 0f,
    outerEnd: Float = 1f,
    logo: (@Composable () -> Unit)? = null,
) {
    val targetWidth = if (expanded) maxWidth else ChatInputGeometry.ButtonSize
    val width by animateDpAsState(
        targetValue = targetWidth,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "modelChipWidth",
    )
    val labelWidth by animateDpAsState(
        targetValue = (targetWidth - ChatInputGeometry.ButtonSize).coerceAtLeast(0.dp),
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "modelChipLabelWidth",
    )

    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val cornerProgress by animateFloatAsState(
        targetValue = if (pressed) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "modelChipPressCorners",
    )
    val iconScale by animateFloatAsState(
        targetValue = if (pressed) ChatInputGeometry.PressIconScale else 1f,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "modelChipPressIcon",
    )

    Row(
        modifier = modifier
            .height(ChatInputGeometry.ButtonSize)
            .width(width)
            .clip(segmentShape(outerStart, outerEnd, cornerProgress))
            .background(standardButtonColor())
            .testTag(ChatInputTags.MODEL_BUTTON)
            .clickable(
                interactionSource = interactionSource,
                indication = ripple(color = MaterialTheme.colorScheme.onSurfaceVariant),
                role = Role.Button,
                onClick = onClick,
            ),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // Logo 固定占一颗圆的宽度：展开时它一格都不动
        Box(
            modifier = Modifier.size(ChatInputGeometry.ButtonSize),
            contentAlignment = Alignment.Center,
        ) {
            Box(
                modifier = Modifier
                    .size(ChatInputGeometry.ButtonIconSize)
                    .graphicsLayer {
                        scaleX = iconScale
                        scaleY = iconScale
                    },
                contentAlignment = Alignment.Center,
            ) {
                if (logo != null) {
                    logo()
                } else {
                    Icon(
                        imageVector = Icons.Rounded.Memory,
                        contentDescription = stringResource(R.string.model_list_select_model),
                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
        Box(
            modifier = Modifier
                .width(labelWidth)
                .fillMaxHeight()
                .clipToBounds(),
            contentAlignment = Alignment.CenterStart,
        ) {
            if (labelWidth > 0.dp) {
                Text(
                    text = label,
                    // 右侧留 8dp：文字不能贴到按钮右边缘，
                    // 否则展开动画结束时省略号会顶着圆角
                    modifier = Modifier.padding(
                        end = ChatInputGeometry.ModelChipTextEndInset,
                    ),
                    fontSize = MaterialTheme.typography.labelMedium.fontSize,
                    lineHeight = MaterialTheme.typography.labelMedium.fontSize,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

/**
 * 右组：`快捷消息` `插话` `录音` `发送`，全部按可见进度连续补位。
 *
 * [reveal] 必须是**动画后的**进度，不能直接传 0/1 的目标值：
 * 目标值只在切换那一帧变化，拿它算圆角就会硬切。
 * 由 [rememberAnimatedReveal] 统一驱动，宽度与圆角共用同一个值。
 */
@Composable
internal fun RightButtonGroup(
    reveal: RightGroupReveal,
    interjectToggled: Boolean,
    recording: Boolean,
    sendVisual: SendVisual,
    quickToggled: Boolean,
    onQuickClick: () -> Unit,
    onInterjectClick: () -> Unit,
    onStartRecording: () -> Unit,
    onStopRecording: () -> Unit,
    onSendClick: () -> Unit,
) {
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.Start,
    ) {
        val progressAt = listOf(1f, reveal.interject, reveal.record, reveal.send)

        fun cornersOf(index: Int): Pair<Float, Float> = outerEdgeFactors(
            before = progressAt.take(index),
            after = progressAt.drop(index + 1),
        )

        val quick = cornersOf(0)
        ActionIconButton(
            onClick = onQuickClick,
            outerStart = quick.first,
            outerEnd = quick.second,
            toggled = quickToggled,
            tag = ChatInputTags.QUICK,
        ) {
            Icon(
                imageVector = Icons.Rounded.Bolt,
                contentDescription = stringResource(R.string.quick_messages),
            )
        }

        RevealingSlot(reveal = reveal.interject) {
            val c = cornersOf(1)
            ActionIconButton(
                onClick = onInterjectClick,
                outerStart = c.first,
                outerEnd = c.second,
                toggled = interjectToggled,
                tag = ChatInputTags.INTERJECT,
            ) {
                Icon(
                    imageVector = Icons.Rounded.ChatBubbleOutline,
                    contentDescription = stringResource(R.string.interject),
                )
            }
        }

        RevealingSlot(reveal = reveal.record) {
            val c = cornersOf(2)
            ActionIconButton(
                // 短按切换录音：点一下开始、再点一下停止。
                // 原来单击是空 lambda、只认长按，TalkBack 读不出任何可用动作，
                // 短按也只给涟漪不给结果。录音是「开关」而不是「按住说话」，
                // 所以单击就是它的主操作，长按分支随之删掉。
                onClick = { if (recording) onStopRecording() else onStartRecording() },
                outerStart = c.first,
                outerEnd = c.second,
                toggled = recording,
                tag = ChatInputTags.RECORD,
            ) {
                Icon(
                    imageVector = Icons.Rounded.Mic,
                    // 录音中要读成「停止录音」，否则 TalkBack 只会重复「录音」，
                    // 用户无法判断这一下按下去会发生什么。
                    contentDescription = stringResource(
                        if (recording) R.string.record_stop else R.string.record,
                    ),
                )
            }
        }

        RevealingSlot(reveal = reveal.send) {
            val c = cornersOf(3)
            SendButton(
                visual = sendVisual,
                outerStart = c.first,
                outerEnd = c.second,
                onClick = onSendClick,
            )
        }
    }
}

/**
 * 0dp ↔ 40dp 的进退场槽位。
 *
 * 宽度直接由可见进度缩放，按钮本身等比缩小保持正圆，
 * 所以它是「从 0 长出来」而不是淡入淡出。间隔由 [SegmentGapSpacer] 同源驱动：
 * 两边读的是**同一个** `reveal` 动画值，中间没有第二级动画，
 * 因此间隔与按钮的宽度在同一帧里同进同退。
 */
@Composable
private fun RowScope.RevealingSlot(
    reveal: Float,
    content: @Composable () -> Unit,
) {
    val progress = reveal.coerceIn(0f, 1f)
    if (progress <= 0f) return
    SegmentGapSpacer(reveal = progress)
    Box(
        modifier = Modifier
            .height(ChatInputGeometry.ButtonSize)
            .width(ChatInputGeometry.ButtonSize * progress)
            .clipToBounds(),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier.graphicsLayer {
                scaleX = progress
                scaleY = progress
            },
        ) {
            content()
        }
    }
}

/**
 * 发送按钮。
 *
 * 三态：
 * - [SendVisual.Hidden]：宽度 0dp，被上层 [RevealingSlot] 整块收掉；
 * - [SendVisual.Ready]：待发送，混主色；
 * - [SendVisual.Stop]：中止，混错误色。
 *
 * 状态之间换色走 300ms 渐变（`DurationMedium2`），图标纵向滚动替换，两者同帧起跑。
 */
@Composable
internal fun SendButton(
    visual: SendVisual,
    outerStart: Float,
    outerEnd: Float,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val isStop = visual == SendVisual.Stop
    val accent = when (visual) {
        SendVisual.Ready -> MaterialTheme.colorScheme.primary
        SendVisual.Stop -> MaterialTheme.colorScheme.error
        SendVisual.Hidden -> MaterialTheme.colorScheme.onSurface
    }
    val targetTint = when (visual) {
        SendVisual.Ready, SendVisual.Stop -> ChatInputGeometry.ToggleTintAlpha
        SendVisual.Hidden -> 0f
    }
    val targetContent = when (visual) {
        SendVisual.Ready -> MaterialTheme.colorScheme.primary
        SendVisual.Stop -> MaterialTheme.colorScheme.error
        SendVisual.Hidden -> MaterialTheme.colorScheme.onSurface.copy(alpha = 0.38f)
    }

    val tint by animateFloatAsState(
        targetValue = targetTint,
        animationSpec = chatInputTween(ChatInputTime.COLOR),
        label = "sendTint",
    )
    val contentColor by animateColorAsState(
        targetValue = targetContent,
        animationSpec = chatInputTween(ChatInputTime.COLOR),
        label = "sendContentColor",
    )
    val container = lerp(standardButtonColor(), accent, tint)

    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val cornerProgress by animateFloatAsState(
        targetValue = if (pressed) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "sendPressCorners",
    )
    val iconScale by animateFloatAsState(
        targetValue = if (pressed) ChatInputGeometry.PressIconScale else 1f,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "sendPressIconScale",
    )

    Box(
        modifier = modifier
            .size(ChatInputGeometry.ButtonSize)
            .testTag(ChatInputTags.SEND)
            .clip(segmentShape(outerStart, outerEnd, cornerProgress))
            .background(container)
            .clickable(
                interactionSource = interactionSource,
                indication = ripple(color = contentColor),
                enabled = visual != SendVisual.Hidden,
                role = Role.Button,
                onClick = onClick,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .size(ChatInputGeometry.ButtonIconSize)
                .graphicsLayer {
                    scaleX = iconScale
                    scaleY = iconScale
                },
            contentAlignment = Alignment.Center,
        ) {
            ScrollingContent(
                contentKey = isStop,
                modifier = Modifier.size(ChatInputGeometry.ButtonIconSize),
            ) { key ->
                val stop = key as Boolean
                CompositionLocalProvider(LocalContentColor provides contentColor) {
                    Icon(
                        imageVector = if (stop) Icons.Rounded.Close else Icons.Rounded.ArrowUpward,
                        contentDescription = stringResource(
                            if (stop) R.string.stop else R.string.send,
                        ),
                        modifier = Modifier.size(ChatInputGeometry.ButtonIconSize),
                    )
                }
            }
        }
    }
}

