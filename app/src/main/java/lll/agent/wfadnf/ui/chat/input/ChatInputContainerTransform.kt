package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Outline
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.drawOutline
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.LayoutDirection

/**
 * 容器变换的形变蒙版。
 *
 * 核心：蒙版的位置、尺寸、圆角**从起点容器一路插值到浮窗**。
 * p=0 时蒙版就是起点容器（FAB / 队列卡片），p=1 时是浮窗。
 *
 * ## 关键：尺寸不依赖外部回填
 *
 * 之前我从外面传 panelWidth / panelHeight 进来算起点矩形，
 * 但这两个值在第一次组合时是 0，蒙版会算出无效矩形。
 *
 * 其实没必要：[createOutline] 的 [size] 参数就是浮窗的真实尺寸，
 * 起点矩形直接在函数内部按「贴在哪个角」算出来即可。
 * 这样第一次组合就正确，不存在尺寸未回填的窗口期。
 */
internal data class ContainerTransformShape(
    /** 0 = 起点容器形状，1 = 浮窗形状。 */
    val progress: Float,
    /** 起点容器的边长（FAB / 队列卡片的高度）。 */
    val originSizePx: Float,
    val originRadiusPx: Float,
    val targetRadiusPx: Float,
    /** true = 起点贴右下角（菜单），false = 贴左下角（队列）。 */
    val anchorEnd: Boolean,
) : Shape {

    override fun createOutline(
        size: Size,
        layoutDirection: LayoutDirection,
        density: Density,
    ): Outline {
        val p = progress.coerceIn(0f, 1f)
        val w = size.width
        val h = size.height

        // 起点矩形：起点容器贴在浮窗的某个角上
        val originLeft = if (anchorEnd) w - originSizePx else 0f
        val originTop = h - originSizePx
        val originRight = originLeft + originSizePx
        val originBottom = h

        // 终点矩形就是浮窗自己
        val left = lerp(originLeft, 0f, p)
        val top = lerp(originTop, 0f, p)
        val right = lerp(originRight, w, p)
        val bottom = lerp(originBottom, h, p)

        // 圆角同步插值，且不超过当前短边的一半，避免小尺寸时被压成畸形
        val half = minOf(right - left, bottom - top) / 2f
        val radius = lerp(originRadiusPx, targetRadiusPx, p).coerceIn(0f, half.coerceAtLeast(0f))

        return Outline.Rounded(
            RoundRect(
                left = left,
                top = top,
                right = right,
                bottom = bottom,
                cornerRadius = CornerRadius(radius, radius),
            ),
        )
    }

    private fun lerp(start: Float, stop: Float, fraction: Float) =
        start + (stop - start) * fraction
}

/**
 * 沿形变蒙版描边。
 *
 * 不能用 `Modifier.border`：它按组件静态边界画，
 * 形变过程中描边不会跟着蒙版走，会看到一条方框浮在变形中的卡片外面。
 * 这里直接取当前 shape 的 outline 来画，描边始终贴合蒙版。
 */
private fun Modifier.morphingStroke(shape: Shape, color: Color, width: Dp): Modifier =
    drawWithContent {
        drawContent()
        val outline = shape.createOutline(size, layoutDirection, this)
        drawOutline(
            outline = outline,
            color = color,
            style = Stroke(width = width.toPx()),
        )
    }

/**
 * 容器变换浮窗。
 *
 * ## 蒙版裁剪 + 背景填充
 *
 * 关键修饰符顺序：
 * ```
 * .clip(shape)              // 蒙版：裁剪后续所有绘制
 * .background(color)        // 背景：只在蒙版内填充
 * .morphingStroke(shape)    // 描边：沿蒙版轮廓
 * ```
 * 背景必须在 clip **之后**，否则背景会铺满整个组件边界，
 * 形变过程中就会看到「蒙版一层 + 背景一层」两个形状叠着。
 *
 * ## 内容锚定
 *
 * 内容按最终尺寸排版，用位移跟着蒙版锚点走：
 * p=0 时内容整体平移到蒙版那一角，p=1 时归零。
 * 看起来就是「内容从按钮那一角展开」，而不是被裁掉一角。
 */
@Composable
internal fun ContainerTransformPanel(
    visible: Boolean,
    /** 浮窗最终宽度。 */
    width: Dp,
    /** 内容高度上限（你的 384dp）。 */
    maxHeight: Dp,
    /** 起点容器的边长（FAB 尺寸）。 */
    originSize: Dp,
    /** 起点容器圆角。 */
    originRadius: Dp,
    /** 浮窗圆角。 */
    targetRadius: Dp,
    containerColor: Color,
    borderColor: Color,
    /** true = 起点贴右下（菜单），false = 贴左下（队列）。 */
    anchorEnd: Boolean,
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    val progress by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "containerTransformProgress",
    )
    val p = progress.coerceIn(0f, 1f)
    if (p <= 0f) return

    val density = LocalDensity.current
    val originSizePx = with(density) { originSize.toPx() }
    val originRadiusPx = with(density) { originRadius.toPx() }
    val targetRadiusPx = with(density) { targetRadius.toPx() }

    val shape = ContainerTransformShape(
        progress = p,
        originSizePx = originSizePx,
        originRadiusPx = originRadiusPx,
        targetRadiusPx = targetRadiusPx,
        anchorEnd = anchorEnd,
    )

    Box(
        modifier = modifier
            .width(width)
            .heightIn(max = maxHeight)
            // 顺序：蒙版 → 背景 → 描边。背景在蒙版之后，否则两层叠着
            .clip(shape)
            .background(containerColor)
            .morphingStroke(
                shape = shape,
                color = borderColor,
                width = ChatInputGeometry.CardStrokeWidth,
            )
            .testTag(ChatInputTags.FLOATING_CARD),
    ) {
        content()
    }
}
