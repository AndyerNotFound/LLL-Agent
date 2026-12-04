package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.ContentTransform
import androidx.compose.animation.SizeTransform
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.Easing
import androidx.compose.animation.core.TweenSpec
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
import kotlinx.coroutines.flow.MutableStateFlow

/**
 * 全项目唯一的时间刻度。
 *
 * 只保留五档：再多的档位在实现时就会开始「凭手感挑一个数」，
 * 最后同一类动作在不同组件里跑着不同频率，看起来就是散的。
 *
 * 每一档都直接落在 Material 3 的 motion token 上，不再自己编毫秒数
 * （对应 `MotionTokens.DurationShort2/Medium2/Medium4/Long2`）。
 *
 * 每一档只对应一类语义，选档看语义，不看「觉得快不快」：
 * - [PRESS]           点按反馈（涟漪、按下高亮）
 * - [MORPH]           单颗按钮自身的形变（圆角插值、图标缩放）
 * - [COLOR]           颜色渐变、图标与内容的滚动替换
 * - [CONTAINER]       尺寸 / 位置 / 显隐 / 进场，主节拍
 * - [CONTAINER_EXIT]  同一类容器变换的退场
 *
 * [MORPH] 与 [COLOR] 取同一档不是笔误：M3 里按钮级形变与颜色过渡
 * 共用 medium2，只有容器级变换才升到 long 档。进场比退场长一档
 * 也是官方的容器变换节奏（进场 long2、退场 medium4）。
 */
internal object ChatInputTime {
    /** `DurationShort2` = 100ms。 */
    const val PRESS = 100

    /** `DurationMedium2` = 300ms。 */
    const val MORPH = 300

    /** `DurationMedium2` = 300ms。 */
    const val COLOR = 300

    /** `DurationLong2` = 500ms；容器变换进场。 */
    const val CONTAINER = 500

    /**
     * `DurationMedium4` = 400ms；容器变换退场。
     *
     * 退场比进场短一档：收起来要利落，展开才值得看。
     * 方向由调用方判断，[chatInputTween] 的默认值仍是 [CONTAINER]。
     */
    const val CONTAINER_EXIT = 400
}

/**
 * M3 `EasingEmphasized` = cubic-bezier(0.2, 0, 0, 1)。
 *
 * 起手不冲、末段拉长；在 500ms 的容器变换上不会前半段像在赶、后半段像在拖。
 */
internal val ChatInputEasing: Easing = CubicBezierEasing(0.2f, 0f, 0f, 1f)

/**
 * M3 `EasingEmphasizedDecelerate` = cubic-bezier(0.05, 0.7, 0.1, 1)。
 *
 * 只给「内容替换」用：起手就把位移走掉大半、末段拉长减速。
 * 原来那条 (0.3, 0, 0.1, 1) 不在 M3 曲线表里，而且整段都比主曲线**慢**
 * （x = 0.25 时进度 0.434，主曲线 0.607），和同一段 slide 抢节拍。
 */
internal val ChatInputScrollEasing: Easing = CubicBezierEasing(0.05f, 0.7f, 0.1f, 1f)

internal fun <T> chatInputTween(
    durationMillis: Int,
    easing: Easing = ChatInputEasing,
): TweenSpec<T> = tween(durationMillis = durationMillis, easing = easing)

/**
 * 容器变换的浮点节流器，用于 0..1 的进度量。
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
    ) + fadeIn(tween(durationMillis, easing = ChatInputScrollEasing))
    ) togetherWith (
    slideOutVertically(
        animationSpec = tween(durationMillis, easing = ChatInputScrollEasing),
        targetOffsetY = { -it },
    ) + fadeOut(tween(durationMillis, easing = ChatInputScrollEasing))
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
