package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.ContentTransform
import androidx.compose.animation.SizeTransform
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.AnimationSpec
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.Easing
import androidx.compose.animation.core.TweenSpec
import androidx.compose.animation.core.VectorConverter
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.Dp
import kotlinx.coroutines.flow.MutableStateFlow

/**
 * 全项目唯一的时间刻度。
 *
 * 只保留六档：再多的档位在实现时就会开始「凭手感挑一个数」，
 * 最后同一类动作在不同组件里跑着不同频率，看起来就是散的。
 *
 * 每一档只对应一类语义，选档看语义，不看「觉得快不快」：
 * - [PRESS]      点按反馈（涟漪、按下高亮）
 * - [MORPH]      单颗按钮自身的形变（圆角插值、图标缩放）
 * - [COLOR]      颜色渐变、图标与内容的滚动替换
 * - [CONTAINER]  尺寸 / 位置 / 显隐 / 进退场，主节拍
 * - [FULLSCREEN] 全屏进出
 * - [WAVE]       预警条波浪，只做周期，不做进度
 */
internal object ChatInputTime {
    const val PRESS = 90
    const val MORPH = 160
    const val COLOR = 240
    const val CONTAINER = 384
    const val FULLSCREEN = 512

    /** 波浪周期；相位连续推进，不随状态重置。 */
    const val WAVE_PERIOD = 2400
}

/**
 * M3 emphasized 曲线。
 *
 * 原来那套 (0.32, 0.72, 0, 1) 起手太冲：在 384ms 这个长度上，
 * 前半段像在赶、后半段像在拖。emphasized 在长时长下更稳。
 */
internal val ChatInputEasing: Easing = CubicBezierEasing(0.2f, 0f, 0f, 1f)

/** 内容滚动的出入曲线：比主曲线略快，收尾才不至于钝。 */
internal val ChatInputScrollEasing: Easing = CubicBezierEasing(0.3f, 0f, 0.1f, 1f)

internal fun <T> chatInputTween(
    durationMillis: Int,
    easing: Easing = ChatInputEasing,
): TweenSpec<T> = tween(durationMillis = durationMillis, easing = easing)

/**
 * 容器变换的尺寸节流器。
 *
 * 语义是「每 [durationMillis] 内只重新计算一次」：
 * - 目标变化时立刻从当前值开始变换；
 * - 变换途中目标又变，新目标被合并，等这一段跑完再补一段；
 * - 因此**永远是当前形状变换到新形状**，不会跳回起点重来。
 *
 * 这里用 [MutableStateFlow] 的合并特性实现：collect 正在
 * `animateTo` 时新值只会覆盖待取值，跑完才被消费 —— 正好是节流，
 * 而且不需要任何墙上时钟，测试里跟着 compose 时钟走。
 */
@Composable
internal fun rememberContainerHeight(
    target: Dp,
    durationMillis: Int = ChatInputTime.CONTAINER,
): State<Dp> {
    val animatable = remember { Animatable(target, Dp.VectorConverter) }
    val flow = remember { MutableStateFlow(target to durationMillis) }
    SideEffect { flow.value = target to durationMillis }
    LaunchedEffect(Unit) {
        flow.collect { (goal, duration) ->
            if (goal != animatable.value) {
                animatable.animateTo(goal, chatInputTween(duration))
            }
        }
    }
    return animatable.asState()
}

/** 浮点版容器变换节流器，用于 0..1 的进度量。 */
@Composable
internal fun rememberContainerProgress(
    target: Float,
    durationMillis: Int = ChatInputTime.CONTAINER,
): State<Float> {
    val animatable = remember { Animatable(target) }
    val flow = remember { MutableStateFlow(target to durationMillis) }
    SideEffect { flow.value = target to durationMillis }
    LaunchedEffect(Unit) {
        flow.collect { (goal, duration) ->
            if (goal != animatable.value) {
                animatable.animateTo(goal, chatInputTween(duration))
            }
        }
    }
    return animatable.asState()
}

/**
 * 把右组的离散目标进度驱动成动画值。
 *
 * 组内按钮的**宽度、间隔、圆角**必须共用同一个动画进度：
 * 只要有一处读了离散目标值，那一处就会在切换帧硬跳，
 * 表现为「邻居补位了但圆角没跟上」。
 */
@Composable
internal fun rememberAnimatedReveal(
    target: RightGroupReveal,
    durationMillis: Int = ChatInputTime.CONTAINER,
): RightGroupReveal {
    val interject by animateFloatAsState(
        targetValue = target.interject,
        animationSpec = chatInputTween(durationMillis),
        label = "interjectReveal",
    )
    val record by animateFloatAsState(
        targetValue = target.record,
        animationSpec = chatInputTween(durationMillis),
        label = "recordReveal",
    )
    val send by animateFloatAsState(
        targetValue = target.send,
        animationSpec = chatInputTween(durationMillis),
        label = "sendReveal",
    )
    return RightGroupReveal(interject = interject, record = record, send = send)
}

/**
 * 内容纵向滚动的过渡：旧内容向上退出、新内容从下方进入。
 *
 * 发送按钮的图标切换、队列消息的文字更新、抽屉选项卡的标题更新，
 * 都走这一套 —— 内容变了要让眼睛看见「换了」，而不是原地变字。
 */
internal fun verticalScrollTransform(
    durationMillis: Int = ChatInputTime.COLOR,
): ContentTransform = (
    slideInVertically(
        animationSpec = tween(durationMillis, easing = ChatInputScrollEasing),
        initialOffsetY = { it },
    ) + fadeIn(tween(durationMillis))
    ) togetherWith (
    slideOutVertically(
        animationSpec = tween(durationMillis, easing = ChatInputScrollEasing),
        targetOffsetY = { -it },
    ) + fadeOut(tween(durationMillis))
    )

/** 用滚动过渡替换内容的容器；高度变化由 [SizeTransform] 吸收，避免换行时硬跳。 */
@Composable
internal fun ScrollingContent(
    contentKey: Any,
    modifier: Modifier = Modifier,
    durationMillis: Int = ChatInputTime.COLOR,
    content: @Composable (Any) -> Unit,
) {
    AnimatedContent(
        targetState = contentKey,
        modifier = modifier,
        transitionSpec = {
            verticalScrollTransform(durationMillis).using(SizeTransform(clip = true))
        },
        label = "scrollingContent",
    ) { key -> content(key) }
}
