package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.Dp

/**
 * 容器变换：同一个 View 的边界从起点形状长到终点形状。
 *
 * ## 为什么不能「起点淡出 + 终点出现」
 *
 * 那是两个 View 叠着，起点淡出时终点已经在长出来，视觉上永远是两层。
 * Material 的容器变换是**同一个 View 变形**：宽度、高度、圆角都插值，
 * 内容从起点切到终点，不存在第二个对象。
 *
 * ## 这个组件的两种形态
 *
 * - 收起：一颗 FAB，宽 = 高 = [collapsedSize]，圆角 = [collapsedRadius]，内容是图标；
 * - 展开：一张浮窗，宽 = [expandedWidth]，高贴合内容（上限 [expandedMaxHeight]），
 *   圆角 = [expandedRadius]，内容是列表。
 *
 * 中间形态由同一组插值给出，所以「从按钮长成卡片」是连续的。
 */
@Composable
internal fun ContainerTransformView(
    expanded: Boolean,
    collapsedSize: Dp,
    collapsedRadius: Dp,
    expandedWidth: Dp,
    expandedMaxHeight: Dp,
    expandedRadius: Dp,
    containerColor: Color,
    collapsedContent: @Composable () -> Unit,
    expandedContent: @Composable () -> Unit,
    modifier: Modifier = Modifier,
) {
    // 同一个 View 的边界插值
    val width by animateDpAsState(
        targetValue = if (expanded) expandedWidth else collapsedSize,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "containerTransformWidth",
    )
    val radius by animateDpAsState(
        targetValue = if (expanded) expandedRadius else collapsedRadius,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "containerTransformRadius",
    )
    // 高度由内容决定，用 animateContentSize 自动动画：
    // 收起时是 FAB 高度，展开时是列表高度，中间连续
    val heightModifier = if (expanded) {
        Modifier.heightIn(max = expandedMaxHeight)
    } else {
        Modifier.heightIn(min = collapsedSize, max = collapsedSize)
    }

    Box(
        modifier = modifier
            .width(width)
            .then(heightModifier)
            // 高度变化自动动画，不需要手动插值
            .animateContentSize()
            .clip(RoundedCornerShape(radius))
            .background(containerColor),
        contentAlignment = Alignment.Center,
    ) {
        // 同一个 View 的内容切换：图标 ↔ 列表
        if (expanded) {
            expandedContent()
        } else {
            collapsedContent()
        }
    }
}
