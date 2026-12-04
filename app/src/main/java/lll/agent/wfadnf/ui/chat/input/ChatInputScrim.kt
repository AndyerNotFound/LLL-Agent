package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.traversalIndex

/**
 * 遮罩的基准不透明度。
 *
 * 0.32f 不是随手取的：material3 的 `ScrimTokens.ContainerOpacity` 就是 0.32f
 * （`tokens/ScrimTokens.kt:27`），官方 `Scrim` 默认色 = `colorScheme.scrim` @ 该值，
 * `ModalBottomSheet` 的默认 scrimColor 也走这一份。手写遮罩跟着它走，
 * 面板遮罩与抽屉遮罩叠在一起时层次才不会跳。
 */
internal const val ChatInputScrimOpacity: Float = 0.32f

/**
 * 通用遮罩：只负责变暗 + 拦截（或关闭）。
 *
 * 写法照官方 `Scrim`（material3 `Scrim.kt:57-70`）：
 * - 用 [detectTapGestures] 而不是 `clickable`。`detectTapGestures` 在
 *   `awaitFirstDown()` 之后立刻 `down.consume()`（foundation `TapGestureDetector.kt:131-132`），
 *   所以它能真正吃掉事件；`clickable(indication = null)` 靠 pointerInput 里的空 handler 不消费，
 *   内容区点下去会冒泡到父层。
 * - 语义上补 [contentDescription] 与 [traversalIndex]：原来两个遮罩都是没名字的 clickable，
 *   TalkBack 只会念出一个无名按钮。
 *
 * **它必须与内容做兄弟，不能当内容的父节点**：一旦遮罩包住面板 / 卡片，
 * 点在内容空白处就会冒泡到遮罩上，把整个面板关掉。
 * 调用方负责把它放在内容之前（先画 = 在下层）。
 *
 * @param alpha 当前不透明度，0..1，超出范围会被夹住。
 * @param onTap 点遮罩要做什么；为 null 表示**只拦截不响应**（例如「编辑中」遮罩），
 *   此时不提供 click 语义，避免给 TalkBack 一个按下去没反应的按钮。
 *   参数不叫 `onClick`：语义块里要调 `SemanticsPropertyReceiver.onClick { }`，
 *   同名会跟这个函数类型参数抢解析。
 * @param contentDescription 给无障碍读的描述，说明这一下会关掉什么；
 *   [onTap] 为 null 时应传 null（纯装饰 / 纯拦截，没有可描述的动作）。
 * @param testTag 语义 tag，测试用。
 */
@Composable
internal fun ChatInputScrim(
    modifier: Modifier = Modifier,
    alpha: Float = ChatInputScrimOpacity,
    onTap: (() -> Unit)? = null,
    contentDescription: String? = null,
    testTag: String? = null,
) {
    // 颜色必须在组合期取：Canvas 的绘制 lambda 不是 composable。
    val scrimColor = MaterialTheme.colorScheme.scrim
    // 这两个先落到不同名的局部：语义块里的 `contentDescription` 会同时指向
    // 本函数的同名参数和 SemanticsPropertyReceiver 的同名扩展属性，
    // 直接写是解析歧义；换个名字就没有二义。
    val description = contentDescription
    // 手势协程的 key 用 Unit、回调走 rememberUpdatedState，而不是照抄官方
    // `pointerInput(onClick)`。差别在 alpha 的读法：官方 Scrim 的 alpha 是
    // `() -> Float`，在绘制期才读，组合期不重组；这里 alpha 是 Float，
    // 淡入淡出的 384ms 里每帧都会重组，而调用方传的回调 lambda 每帧都是新对象
    // —— 拿它当 key 会让手势协程每帧重启，按下的手势在中途被取消。
    // 用 rememberUpdatedState 接住最新回调，key 恒为 Unit，协程只装一次。
    val latestTap = rememberUpdatedState(onTap)
    Canvas(
        modifier = modifier
            .fillMaxSize()
            .then(if (testTag != null) Modifier.testTag(testTag) else Modifier)
            .pointerInput(Unit) {
                // 即使回调为 null 也要装手势：detectTapGestures 会 consume 掉
                // down 事件，这就是「只拦截不响应」的实现方式。
                detectTapGestures { latestTap.value?.invoke() }
            }
            .semantics(mergeDescendants = true) {
                // -1f：排在本窗口所有可聚焦节点之前。
                // 官方 Scrim 在 Dialog 里用 1f（那边 0f 给了面板），
                // 这里遮罩和内容同在一个窗口，取 -1f 让它落在最前面，和官方
                // FloatingActionButtonMenu 对背景遮罩的取法一致（-0.9f 同思路）。
                traversalIndex = -1f
                if (description != null) {
                    this.contentDescription = description
                }
                if (onTap != null) {
                    onClick {
                        // 读最新值：语义树里的 action 可能比组合晚一拍。
                        latestTap.value?.invoke()
                        true
                    }
                }
            },
    ) {
        drawRect(color = scrimColor, alpha = alpha.coerceIn(0f, 1f))
    }
}

/**
 * 抽屉（快捷菜单）的底部遮罩。
 *
 * 只在抽屉展开时铺一层，盖满全屏：抽屉打开时输入栏卡片底部到屏幕底那一段也要变暗，
 * 和「编辑中」遮罩保持一致。卡片在遮罩上层，即使遮罩盖满，卡片依然亮。
 *
 * 淡入淡出 384ms（[ChatInputTime.CONTAINER]），与抽屉、卡片共用同一个节拍。
 * 动画归零后直接返回，避免留下一层全透明但仍然吃掉点击的节点。
 *
 * @param contentDescription 无障碍描述，建议传「收起快捷菜单」这类说明；
 *   不传就是一个无名按钮，TalkBack 念不出它要干什么。
 */
@Composable
internal fun ChatInputDrawerScrim(
    visible: Boolean,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
    contentDescription: String? = null,
) {
    val alpha by animateFloatAsState(
        targetValue = if (visible) ChatInputScrimOpacity else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "drawerScrimAlpha",
    )
    if (alpha <= 0f) return
    ChatInputScrim(
        modifier = modifier,
        alpha = alpha,
        onTap = onDismiss,
        contentDescription = contentDescription,
        testTag = ChatInputTags.DRAWER_SCRIM,
    )
}

/**
 * 「编辑中」时压在其他区域上的遮罩。
 *
 * 只负责变暗与拦截事件，点它**不关闭**编辑态：所以 [ChatInputScrim] 的 `onTap` 传 null，
 * 指针事件照样被吃掉（点不到后面的聊天区），但不会给 TalkBack 一个假按钮。
 *
 * **模糊不在这里**：给遮罩自身加 renderEffect 只会模糊遮罩自己的绘制内容（一层纯色），
 * 看不到底下的聊天区。真正的模糊由 [editModeBlur] 施加在聊天区上。
 *
 * 低版本（API < 31）没有 RenderEffect，[editModeBlur] 会退化成纯变暗，
 * 这里相应把变暗比例提到 48%，补偿没有模糊损失的层次。
 */
@Composable
internal fun ChatInputEditShield(
    visible: Boolean,
    modifier: Modifier = Modifier,
) {
    val progress by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "editShield",
    )
    if (progress <= 0f) return
    val supportsBlur = android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.S
    val baseAlpha = if (supportsBlur) ChatInputScrimOpacity else 0.48f
    ChatInputScrim(
        modifier = modifier,
        alpha = baseAlpha * progress,
        onTap = null,
        contentDescription = null,
        testTag = ChatInputTags.EDIT_SHIELD,
    )
}
