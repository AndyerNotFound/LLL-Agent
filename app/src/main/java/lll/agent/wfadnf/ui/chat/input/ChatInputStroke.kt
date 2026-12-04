package lll.agent.wfadnf.ui.chat.input

import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.unit.Dp

/**
 * 向外描边。
 *
 * 与 `Modifier.border` 的区别：border 画在组件内侧，2dp 会吃掉内边距，
 * 使 4dp 的视觉留白变成 2dp。这里把描边整体向外扩半个线宽，
 * 组件尺寸与内部布局完全不受影响。
 *
 * 描边本身不参与命中测试，也不裁剪内容。
 *
 * 画法用 [drawRoundRect] 而不是先建 `Path` 再 `drawPath`：卡片在 384ms 形变期间
 * 每一帧尺寸都在变，`drawWithCache` 的缓存也会每帧失效，而 `drawRoundRect`
 * 直接由 DrawScope 画，不需要为每一帧分配 Path / RoundRect。
 */
internal fun Modifier.outwardStroke(
    radius: Dp,
    color: Color,
    width: Dp,
): Modifier = drawWithContent {
    drawContent()
    val strokePx = width.toPx()
    // 外扩半个线宽：描边的**内沿**贴组件边界，外沿落在边界外 strokePx 处。
    val half = strokePx / 2f
    // 圆角矩形外扩 half 后，半径也要加 half，才是等距偏移；
    // 否则四角会比直边细一圈。
    val corner = radius.toPx() + half
    drawRoundRect(
        color = color,
        topLeft = Offset(-half, -half),
        size = Size(size.width + strokePx, size.height + strokePx),
        cornerRadius = CornerRadius(corner, corner),
        style = Stroke(width = strokePx),
    )
}
