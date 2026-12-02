package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.scaleOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.State
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp

/** L3Hub 输入栏展开曲线：起手快、收尾慢。 */
internal val ChatInputExpandEasing = CubicBezierEasing(0.32f, 0.72f, 0f, 1f)

/** 进度只在文本字段内部读取，避免整条输入栏随动画逐帧重组。 */
internal data class SingleLineExpansion(
    val progress: State<Float>,
    val collapsedStart: Dp,
    val collapsedEnd: Dp,
    val bottom: Dp,
)

/** 占位文案切换只在变化期间保留动画节点，静止后仍是一条普通 Text。 */
@Composable
internal fun MorphingPlaceholder(
    target: String,
    modifier: Modifier = Modifier,
) {
    AnimatedContent(
        targetState = target,
        modifier = modifier,
        transitionSpec = {
            (
                slideInVertically(tween(220, easing = ChatInputExpandEasing)) { it / 2 } +
                    fadeIn(tween(180)) +
                    scaleIn(tween(220), initialScale = 0.96f)
                ) togetherWith (
                slideOutVertically(tween(220, easing = ChatInputExpandEasing)) { it / 2 } +
                    fadeOut(tween(180)) +
                    scaleOut(tween(220), targetScale = 0.96f)
                )
        },
        label = "inputPlaceholder",
    ) { text ->
        Text(
            text = text,
            style = inputTextStyle(),
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}
