package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Outline
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.drawOutline
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.LayoutDirection

/**
 * 容器变换的形变蒙版。
 *
 * 这是整件事的核心：**浮窗不是「自己放大」，而是蒙版从起点容器的形状长出来**。
 *
 * - [progress] = 0：蒙版的位置、尺寸、圆角**完全等于起点容器**（FAB / 队列卡片）；
 * - [progress] = 1：蒙版等于浮窗自身；
 * - 中间连续插值。
 *
 * 因为蒙版起点与起点容器严丝合缝，视觉上就是「那颗按钮本身长成了浮窗」。
 * 这正是 Material `MaterialContainerTransform` 的观感，也是之前
 * 「原容器没有任何动作」的根因：那时蒙版一直是浮窗大小，只是整体缩放了。
 *
 * 坐标在浮窗自身的局部空间里，起点容器相对浮窗左上角的矩形由 [originLocal] 给出。
 */
internal data class ContainerTransformShape(
    /** 0 = 起点容器形状，1 = 浮窗形状。 */
    val progress: Float,
    /** 起点容器在浮窗局部坐标系里的矩形。 */
    val originLocal: Rect,
    val originRadiusPx: Float,
    val targetRadiusPx: Float,
) : Shape {

    override fun createOutline(
        size: Size,
        layoutDirection: LayoutDirection,
        density: Density,
    ): Outline {
        val p = progress.coerceIn(0f, 1f)
        // 终点矩形就是浮窗自己：(0, 0, width, height)
        val left = lerp(originLocal.left, 0f, p)
        val top = lerp(originLocal.top, 0f, p)
        val right = lerp(originLocal.right, size.width, p)
        val bottom = lerp(originLocal.bottom, size.height, p)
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
 * ## 起点矩形为什么要在布局阶段算
 *
 * 起点容器（FAB / 队列卡片）贴在浮窗的某个角上：
 * - 菜单：贴右下 → `Rect(w − fab, h − fab, w, h)`
 * - 队列：贴左下 → `Rect(0, h − fab, fab, h)`
 *
 * 而浮窗高度贴合内容，只有布局完成后才知道。所以这里先按最终尺寸布局，
 * 用 [onSizeChanged] 量到尺寸后再算起点矩形。
 *
 * ## 布局尺寸恒定
 *
 * 宽固定、高贴合内容（上限 [maxHeight]）。动画**只改蒙版**，不改布局，
 * 因此动画期间不触发重新测量，也不会抖动。
 *
 * ## 内容锚定
 *
 * 内容按最终尺寸排版，用位移跟着蒙版锚点走：p=0 时内容整体平移到那一角，
 * p=1 时归零。看起来就是「内容从按钮那一角展开」，而不是被裁掉一角。
 */
@Composable
internal fun ContainerTransformPanel(
    visible: Boolean,
    /** 浮窗最终宽度。 */
    width: Dp,
    /** 内容高度上限（你的 384dp）。 */
    maxHeight: Dp,
    /** 起点容器在浮窗局部坐标里的矩形；参数是浮窗当前尺寸。 */
    originLocal: (panelWidth: Float, panelHeight: Float) -> Rect,
    /** 起点容器圆角。 */
    originRadius: Dp,
    /** 浮窗圆角。 */
    targetRadius: Dp,
    containerColor: Color,
    borderColor: Color,
    /** true = 贴右下（菜单），false = 贴左下（队列）。 */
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
    val originRadiusPx = with(density) { originRadius.toPx() }
    val targetRadiusPx = with(density) { targetRadius.toPx() }

    // 浮窗最终尺寸，布局阶段回填；蒙版据此算起点矩形
    var panelWidth by remember { mutableFloatStateOf(0f) }
    var panelHeight by remember { mutableFloatStateOf(0f) }

    val origin = originLocal(panelWidth, panelHeight)
    // 布局第一帧尺寸未知，此时用终点形状，避免起点矩形算出负坐标
    val shape = if (panelWidth <= 0f || panelHeight <= 0f) {
        ContainerTransformShape(
            progress = 1f,
            originLocal = Rect.Zero,
            originRadiusPx = targetRadiusPx,
            targetRadiusPx = targetRadiusPx,
        )
    } else {
        ContainerTransformShape(
            progress = p,
            originLocal = origin,
            originRadiusPx = originRadiusPx,
            targetRadiusPx = targetRadiusPx,
        )
    }

    // 内容位移：p=0 时贴住蒙版锚点那一角，p=1 时归零
    val shiftX = if (anchorEnd) origin.right - panelWidth else origin.left
    val shiftY = origin.bottom - panelHeight

    Box(
        modifier = modifier
            .width(width)
            .heightIn(max = maxHeight)
            .onSizeChanged {
                val w = it.width.toFloat()
                val h = it.height.toFloat()
                if (w != panelWidth) panelWidth = w
                if (h != panelHeight) panelHeight = h
            }
            .clip(shape)
            .background(containerColor)
            .morphingStroke(
                shape = shape,
                color = borderColor,
                width = ChatInputGeometry.CardStrokeWidth,
            )
            .testTag(ChatInputTags.FLOATING_CARD),
    ) {
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .graphicsLayer {
                    translationX = if (p < 1f) shiftX * (1f - p) else 0f
                    translationY = if (p < 1f) shiftY * (1f - p) else 0f
                    alpha = p
                },
        ) {
            content()
        }
    }
}
