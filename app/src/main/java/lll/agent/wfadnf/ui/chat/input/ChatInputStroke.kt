package lll.agent.wfadnf.ui.chat.input

import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.unit.Dp

/**
 * 向外描边。
 *
 * 与 `Modifier.border` 的区别：border 画在组件内侧，2dp 会吃掉内边距，
 * 使 8dp 的视觉留白变成 6dp。这里把描边整体向外扩半个线宽，
 * 组件尺寸与内部布局完全不受影响。
 *
 * 描边本身不参与命中测试，也不裁剪内容。
 */
internal fun Modifier.outwardStroke(
    radius: Dp,
    color: Color,
    width: Dp,
): Modifier = drawWithContent {
    drawContent()
    val strokePx = width.toPx()
    // 外扩半个线宽：线宽的外沿正好落在组件边界之外
    val half = strokePx / 2f
    val corner = radius.toPx() + half
    val path = Path().apply {
        addRoundRect(
            RoundRect(
                left = -half,
                top = -half,
                right = size.width + half,
                bottom = size.height + half,
                cornerRadius = CornerRadius(corner, corner),
            ),
        )
    }
    drawPath(path = path, color = color, style = Stroke(width = strokePx))
}
