package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.wrapContentHeight
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CloseFullscreen
import androidx.compose.material.icons.rounded.Fullscreen
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.lerp
import kotlinx.coroutines.delay
import lll.agent.wfadnf.R
import kotlin.math.abs

/** 收起态内容带高度：等于按钮直径，卡片即 8 + 32 + 8 = 48dp。 */
private val CollapsedContentHeight = ChatInputMetrics.ButtonSize
/**
 * 全屏按钮。
 *
 * 图标在「进入全屏 / 退出全屏」之间纵向滚动切换，
 * 与发送按钮的图标过渡保持同一套节奏。
 */
@Composable
private fun FullscreenSlot(
    visible: Boolean,
    expanded: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val width by animateDpAsState(
        targetValue = if (visible) ChatInputMetrics.FullscreenSlotWidth else 0.dp,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.FullscreenMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "fullscreenSlotWidth",
    )
    val alpha by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.FullscreenMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "fullscreenSlotAlpha",
    )
    if (width > 0.dp) {
        // 占位负责宽度动画，按钮自身尺寸固定，圆形不会被压扁
        Box(
            modifier = modifier
                .width(width)
                .height(ChatInputMetrics.ButtonSize),
            contentAlignment = Alignment.CenterEnd,
        ) {
            Box(modifier = Modifier.alpha(alpha)) {
                ActionIconButton(
                    onClick = onClick,
                    modifier = Modifier.testTag(ChatInputTags.FULLSCREEN),
                ) {
                    AnimatedContent(
                        targetState = expanded,
                        transitionSpec = {
                            (slideInVertically(
                                animationSpec = tween(
                                    ChatInputMetrics.FullscreenMorphMillis,
                                    easing = ChatInputExpandEasing,
                                ),
                                initialOffsetY = { it },
                            ) + fadeIn()) togetherWith (slideOutVertically(
                                animationSpec = tween(
                                    ChatInputMetrics.FullscreenMorphMillis,
                                    easing = ChatInputExpandEasing,
                                ),
                                targetOffsetY = { -it },
                            ) + fadeOut())
                        },
                        label = "fullscreenIcon",
                    ) { isExpanded ->
                        Icon(
                            imageVector = if (isExpanded) {
                                Icons.Rounded.CloseFullscreen
                            } else {
                                Icons.Rounded.Fullscreen
                            },
                            contentDescription = stringResource(
                                if (isExpanded) {
                                    R.string.chat_input_exit_fullscreen
                                } else {
                                    R.string.chat_input_fullscreen
                                },
                            ),
                        )
                    }
                }
            }
        }
    }
}

/**
 * 从 L3Hub ChatInput 抽出的自包含输入栏。
 *
 * 几何按 48dp 直径的胶囊设计，内圆角由同心圆推导：
 * 外半径 24dp、边距 8dp，于是内半径 16dp、按钮直径 32dp。
 *
 * ## 两层结构
 *
 * 按钮和卡片是两个独立图层：
 *
 * ```
 * Box
 * ├── 卡片层   Surface —— 整体容器变换，高度在收起/展开之间连续变化
 * │            └── 输入框 —— 尺寸与位置在卡片内变换
 * └── 按钮层   常驻，只跟随卡片下行
 * ```
 *
 * 按钮**只被组合一次**，从不因为卡片展开或收起而重建。它们的位置只取决于
 * 卡片下行的屏幕坐标；而卡片是贴底对齐的，所以按钮在屏幕上完全不动。
 *
 * 之前的写法把同一组按钮在收起态塞进 decorationBox、在展开态换成独立 Row，
 * 切换时必然销毁重建，位置随之跳动——这正是要避免的。
 *
 * 输入框同样只被组合一次：收起与展开的差异全部通过内边距表达，
 * 绝不切换成两个不同的 Composable 分支，否则 TextField 实例被销毁重建，
 * 焦点丢失后键盘立刻收起，形成死循环。
 */
@Composable
fun ChatInputBar(
    value: String,
    onValueChange: (String) -> Unit,
    onSend: (String) -> Unit,
    modifier: Modifier = Modifier,
    modelName: String? = null,
    quickMessages: List<QuickMessage> = emptyList(),
    running: Boolean = false,
    style: ChatInputStyle = ChatInputStyle(),
    applyWindowInsets: Boolean = true,
    /** 「更多」面板内容，使用样式 B。 */
    moreSheetSections: List<SheetSection> = emptyList(),
    /** 「模型选择」面板内容，使用样式 C。 */
    modelSheetSections: List<SheetSection> = emptyList(),
    /** 任意 sheet 里选中一项。 */
    onSheetSelect: (SheetOption) -> Unit = {},
    onModelClick: () -> Unit = {},
    onStop: () -> Unit = {},
    onLongSend: ((String) -> Unit)? = null,
    /** 编辑模式：展示「编辑中」面板，关闭时清空输入框。 */
    editingMode: Boolean = false,
    onEditingModeChange: (Boolean) -> Unit = {},
    /** @ / 触发的菜单候选；由调用方提供。 */
    triggerItems: List<InputMenuItem> = emptyList(),
    /** 模型按钮上显示的思考强度，如「深度思考」。 */
    thinkingLabel: String? = null,
    /** 插话：运行中追加一句，不打断当前回合。 */
    onInterject: () -> Unit = {},
    /** 长按开始录音。 */
    onStartRecording: () -> Unit = {},
    /** 再次长按或外部结束时调用。 */
    onStopRecording: () -> Unit = {},
    /** 录音进行中，按钮保持 Toggle 态。 */
    recording: Boolean = false,
    /** ASR 是否已配置；未配置时录音按钮整块收起。 */
    asrConfigured: Boolean = false,
    /** 卡片上方附属区（预警进度条 / 队列消息 / 更多工具）的状态。 */
    auxState: InputAuxState = InputAuxState(),
    /** 附属区的交互出口。 */
    onAuxEvent: (InputAuxEvent) -> Unit = {},
    /** 队列消息回填：把某条队列消息写回输入框继续编辑。 */
    onRefillQueued: (QueuedMessage) -> Unit = {},
) {
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    val action = primaryActionFor(running, value)
    var fieldFocused by remember { mutableStateOf(false) }
    fun hideKeyboard() {
        // 与 L3Hub 一致：先交还焦点再收键盘，避免部分输入法吞掉这次点击。
        focusManager.clearFocus(force = true)
        keyboardController?.hide()
    }
    fun submit() {
        hideKeyboard()
        when (action) {
            PrimaryAction.STOP -> onStop()
            PrimaryAction.SEND -> onSend(value)
            PrimaryAction.DISABLED -> Unit
        }
    }
    val longSendAction: (() -> Unit)? = onLongSend?.let { callback ->
        {
            hideKeyboard()
            if (value.isNotBlank()) callback(value)
        }
    }
    val containerColor = style.containerColor.takeIf { it != Color.Unspecified }
        ?: MaterialTheme.colorScheme.surfaceContainerLow
    val collapsedPlaceholder = stringResource(R.string.chat_input_placeholder)
    val expandedPlaceholder = modelName?.let {
        stringResource(R.string.chat_input_placeholder_expanded, it)
    } ?: collapsedPlaceholder
    // 判据是输入法是否唤起，而不是焦点本身
    val imeInsets = WindowInsets.ime
    val density = LocalDensity.current
    // imePadding() 是瞬间归零的修饰符：键盘一收，输入栏会硬切下移，
    // 与卡片形态过渡对不上。这里自己把 IME 高度做成动画，
    // 时长与缓动沿用容器变换那一套，收起键盘也走同一段过渡。
    val imeBottomPx = imeInsets.getBottom(density)
    val navBottomPx = WindowInsets.navigationBars.getBottom(density)
    // 键盘弹起时 IME 已包含导航栏高度，取较大值避免叠加
    val targetWindowBottom = with(density) { maxOf(imeBottomPx, navBottomPx).toDp() }
    val windowBottomInset by animateDpAsState(
        targetValue = targetWindowBottom,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.MorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "chatInputWindowBottom",
    )
    var keyboardVisible by remember { mutableStateOf(false) }
    // 键盘收起后先保持展开，等节流时间过去再真正收回。
    // 这样点快捷消息等「收键盘但不结束编辑」的操作也能看到完整的容器变换，
    // 而不是键盘一收、卡片立刻跳回收起形态。
    var keyboardHoldExpanded by remember { mutableStateOf(false) }
    LaunchedEffect(imeInsets, density) {
        snapshotFlow { imeInsets.getBottom(density) > 0 }
            .collect { visible ->
                keyboardVisible = visible
                if (!visible) {
                    // 先压住展开态，等容器变换的节流时间再放行
                    keyboardHoldExpanded = true
                    delay(ChatInputMetrics.HeightThrottleMillis.toLong())
                    keyboardHoldExpanded = false
                    if (fieldFocused) {
                        focusManager.clearFocus()
                    }
                } else {
                    keyboardHoldExpanded = false
                }
            }
    }
    // 有内容时不收起，否则文字会被挤回单行胶囊
    val hasContent = value.isNotEmpty()
    val expandedLayout = keyboardVisible || hasContent || keyboardHoldExpanded
    // 全屏编辑器提到输入栏层级：挂在输入框内部会随实例重建而消失
    var fullScreenMode by remember { mutableStateOf(false) }
    // 退出全屏时要把卡片高度钉住，等它缩回自然高度再放开。
    // 这个标记必须在**切换的那一帧**同步置位：放到 LaunchedEffect 里会晚一帧，
    // 那一帧高度已经跳完了，看起来就是上方闪一下。
    var cardHeightPinned by remember { mutableStateOf(false) }
    // 未接管高度时实测到的自然高度：进入全屏的起点，也是退出全屏的终点。
    var restingCardHeight by remember { mutableStateOf(ChatInputMetrics.CardHeight) }
    fun setFullScreen(target: Boolean) {
        if (target == fullScreenMode) return
        if (!target) cardHeightPinned = true
        fullScreenMode = target
    }

    // 当前打开的 sheet 来源；按来源挑不同样式
    var sheetKind by remember { mutableStateOf(SheetKind.None) }
    // sheet 的实际高度由它自己回写；输入栏据此上移，两者不会互相挡
    var sheetHeight by remember { mutableStateOf(0.dp) }
    val sheetLift by animateDpAsState(
        targetValue = if (sheetKind != SheetKind.None) {
            sheetHeight + ChatInputMetrics.SheetLiftGap
        } else {
            0.dp
        },
        animationSpec = tween(
            durationMillis = ChatInputMetrics.SheetMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "sheetLift",
    )

    // 全屏态既没有内容、也失去了焦点 —— 说明用户已经不想再写了。
    // 这时自动退回收起形态，避免停在空白大卡片上。
    // 加一点延迟：切换全屏本身会让焦点短暂抖动，不能立刻把状态打回去。
    LaunchedEffect(fullScreenMode, value, fieldFocused) {
        if (fullScreenMode && value.isBlank() && !fieldFocused) {
            delay(ChatInputMetrics.FullscreenAutoExitMillis.toLong())
            if (value.isBlank() && !fieldFocused) {
                setFullScreen(false)
            }
        }
    }
    // 快捷消息菜单的展开状态提到这里：
    // 一是菜单按钮要在展开期间保持 Toggle 态，二是点击它不能收起键盘，
    // 否则菜单一开、键盘一收，卡片会立刻切回收起形态。
    var quickMenuExpanded by remember { mutableStateOf(false) }

    // @ / 触发式菜单：由输入内容里的符号唤起，选过或删掉符号后不再弹出
    var triggerMenuDismissed by remember { mutableStateOf(false) }
    val trigger = if (triggerMenuDismissed) null else menuTriggerFor(value)
    val activeMenu = when {
        quickMenuExpanded -> MenuState.Quick
        trigger != null -> MenuState.Trigger
        else -> MenuState.None
    }
    // 输入内容变了就允许重新触发
    LaunchedEffect(value) { triggerMenuDismissed = false }

    val menuItems = when (activeMenu) {
        MenuState.Quick -> quickMessages.map { InputMenuItem(it.title, it.content) }
        MenuState.Trigger -> triggerItems
        MenuState.None -> emptyList()
    }
    val modelChipLabel = buildString {
        thinkingLabel?.let { append(it).append(" · ") }
        append(modelName.orEmpty())
    }

    // 形态切换拆成两段，两个方向顺序相反：
    //   展开：容器先到位，内部组件同步展开；
    //   收起：内部组件先收，容器再动。
    // 展开时不能再让内部等一段 —— 之前那 180ms 的等待正是「卡片先不动、
    // 隔一拍才长高」的来源，看起来就是一格一格跳。
    val expanding = expandedLayout
    val containerDelay = if (expanding) 0 else ChatInputMetrics.ContentMorphMillis

    // 全屏切换的瞬间要把两段式延迟清零：
    // 否则高度先自己缩完、底边距再慢慢跟，看起来就是「先缩矮再移动」。
    var fullscreenToggling by remember { mutableStateOf(false) }
    LaunchedEffect(fullScreenMode) {
        fullscreenToggling = true
        delay((ChatInputMetrics.ContentMorphMillis * 2).toLong())
        fullscreenToggling = false
    }
    val insetDelay = if (fullscreenToggling) 0 else containerDelay

    // 内部：输入框留白、按钮带、行间距。
    // 这一条是卡片高度的唯一驱动，节流到 256ms：动画在跑时新的目标会被合并，
    // 打字时行数频繁变化也不会让输入栏逐帧抖动。
    val morph by animateFloatAsState(
        targetValue = if (expandedLayout) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.HeightThrottleMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "chatInputMorph",
    )
    val horizontalInset by animateDpAsState(
        targetValue = when {
            // 全屏态四周统一 8dp
            fullScreenMode -> ChatInputMetrics.FullscreenInset
            expandedLayout -> ChatInputMetrics.FocusedScreenInset
            else -> ChatInputMetrics.RestingScreenInset
        },
        animationSpec = tween(
            durationMillis = ChatInputMetrics.ContainerMorphMillis,
            delayMillis = insetDelay,
            easing = ChatInputExpandEasing,
        ),
        label = "chatInputScreenInset",
    )
    // 底边距只看键盘，不看是否展开：
    // 有内容但键盘收起时，卡片同样距屏幕底边 24dp，不会贴到底部。
    val bottomInset by animateDpAsState(
        targetValue = when {
            fullScreenMode -> ChatInputMetrics.FullscreenInset
            keyboardVisible -> ChatInputMetrics.FocusedBottomInset
            else -> ChatInputMetrics.RestingBottomInset
        },
        animationSpec = tween(
            durationMillis = ChatInputMetrics.ContainerMorphMillis,
            delayMillis = insetDelay,
            easing = ChatInputExpandEasing,
        ),
        label = "chatInputBottomInset",
    )

    // 面板可用高度：屏幕高度扣掉状态栏、8dp 安全间距与底部让位，
    // 再与 512dp 取小，避免面板顶到状态栏。
    val screenHeight = LocalConfiguration.current.screenHeightDp.dp
    val statusBarHeight = with(density) {
        WindowInsets.statusBars.getTop(density).toDp()
    }
    val availableAboveCard = (
        screenHeight - statusBarHeight - ChatInputMetrics.StatusBarGap -
            bottomInset - ChatInputMetrics.CardHeight
        ).coerceAtLeast(0.dp)

    // 面板最大高度：顶端不能高过「状态栏下 128dp」
    val sheetMaxHeight = (
        screenHeight - statusBarHeight - ChatInputMetrics.SheetTopGap
        ).coerceAtLeast(ChatInputMetrics.SheetItemMinHeight)

    // 全屏态：卡片四周 8dp，顶部额外让出状态栏。
    // 高度由屏幕高度推导，因此这一步是真正的容器变换，不是换一个页面。
    val fullscreenTopInset = statusBarHeight + ChatInputMetrics.FullscreenInset
    val fullscreenHeight = (
        screenHeight - fullscreenTopInset - ChatInputMetrics.FullscreenInset
        ).coerceAtLeast(ChatInputMetrics.CardHeight)
    // 唤起选单卡片时让出空间，最多 256dp。
    // 这一截也要跟着动画走：目标高度如果突变，下面的高度动画会直接跳过去。
    val menuReserveTarget = if (activeMenu != MenuState.None) {
        minOf(ChatInputMetrics.FullscreenMenuReserve, fullscreenHeight / 2)
    } else {
        0.dp
    }
    val menuReserve by animateDpAsState(
        targetValue = menuReserveTarget,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.HeightThrottleMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "fullscreenMenuReserve",
    )
    // 全屏态的目标高度：屏幕高度扣掉状态栏与四周 8dp，
    // 再让出打开选单时要保留的那一截。
    val fullscreenTargetHeight = fullscreenHeight - menuReserve

    // 卡片高度的唯一来源。
    //
    // 平时不接管高度：卡片贴着内容自然撑开，而内容本身由同一条 morph 连续驱动，
    // 所以外轮廓也是一条连续曲线，不存在「两套高度动画互相裁剪」的遮挡。
    //
    // 只在进出全屏时接管：那一帧如果直接把 height() 换掉，高度就会瞬跳，
    // 视觉上是上方凭空盖上一层东西。这里让目标值随全屏状态切换，
    // 动画从当前高度插到新高度，256ms，结束才把控制权还给内容。
    // 退出全屏要缩到哪：收起态高度是定值，展开态按进入全屏前实测的高度。
    // 不能一律用实测值 —— 收起态下那个值可能还是展开时的旧高度，
    // 缩过去会停在半空，解锁那一帧再掉下去。
    val cardHeightTarget = when {
        fullScreenMode -> fullscreenTargetHeight
        expandedLayout -> restingCardHeight
        else -> ChatInputMetrics.CardHeight
    }
    val animatedCardHeight by animateDpAsState(
        targetValue = cardHeightTarget,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.HeightThrottleMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "animatedCardHeight",
        // 缩回自然高度的那段跑完才放开约束；放开那一帧两者相等，不会回弹
        finishedListener = { cardHeightPinned = false },
    )
    // 全屏态与「正在缩回去」的这一段才由动画值说了算。
    // 注意别用「动画值 != 目标值」来判断：平时打字也会让目标值变化，
    // 一旦因此钉住高度，量到的自然高度就永远是钉住的那个值，卡片再也长不开。
    val cardHeightLocked = fullScreenMode || cardHeightPinned

    // 兜底：万一目标值和当前值刚好相等，animateDpAsState 不会跑动画、
    // finishedListener 也就不会回调，高度会被永久钉住。这里按同样的节流时间强拆。
    LaunchedEffect(cardHeightPinned) {
        if (cardHeightPinned) {
            delay(ChatInputMetrics.HeightThrottleMillis.toLong() + 64)
            cardHeightPinned = false
        }
    }

    // 输入框的 View 级变换：收起时让出左右两组按钮的宽度，展开时收回到 8dp。
    // 用 lerp 而不是布尔切换，位置连续变化。
    // 收起态要给两侧按钮让出宽度：两个按钮 + 组内间距（不是 ContentGap，
    // 否则按 8dp 算会多留 6dp 空白）
    val buttonBandWidth = ChatInputMetrics.ButtonSize * 2 + ChatInputMetrics.SegmentGap
    // 左右各留 4dp，避免文字贴着两侧按钮
    val fieldHorizontalPadding = lerp(buttonBandWidth, ChatInputMetrics.ExpandedFieldInset, morph) +
        ChatInputMetrics.FieldSideInset
    val fieldTopPadding = ChatInputMetrics.ExpandedFieldInset * morph
    // 收起时输入框独占那一行；展开时下方才让出按钮行的高度
    val reservedButtonBand = ChatInputMetrics.ButtonSize * morph
    // 输入框下边缘以按钮行为基准，再抬高 4dp
    val fieldToBandGap = ChatInputMetrics.FieldToActionsGap * morph +
        ChatInputMetrics.ExpandedFieldLift * morph
    // 全屏按钮的时序：卡片完全展开后才出现，收起时先消失。
    // 用一个带延迟的独立状态，避免和卡片形态过渡同时发生而显得拥挤。
    // 注意：依赖应该是 expandedLayout，不是 fullScreenMode —— 只有卡片展开时按钮才能显示。
    var fullscreenVisible by remember { mutableStateOf(false) }
    LaunchedEffect(expandedLayout) {
        if (expandedLayout) {            // 等卡片形态过渡跑完
            delay(ChatInputMetrics.MorphMillis.toLong())
            fullscreenVisible = true
        } else {
            // 先收起按钮，再让卡片收
            fullscreenVisible = false
        }
    }
    // 全屏按钮压在卡片右上角，文字要给它让位，否则长文本会一路钻到按钮底下。
    // 让位量跟着 morph 走，而不是等按钮出现时再补 32dp ——
    // 那样文字会在 260ms 后突然重排一次，又是一处离散。
    val fieldContentPadding = PaddingValues(
        start = fieldHorizontalPadding,
        end = fieldHorizontalPadding + ChatInputMetrics.FullscreenSlotWidth * morph,
        top = fieldTopPadding,
    )

    // 面板需要知道卡片当前的实际高度：它的底边和卡片底边对齐，
    // 只有减去卡片高度，露在卡片上方的那段才正好是 256dp。
    var cardHeightForPanel by remember { mutableStateOf(ChatInputMetrics.CardHeight) }

    // 根容器撑满可用空间：面板展开时才能在其余区域铺一层遮罩，
    // 点空白处关闭面板。收起时这层 Box 透明且不接收事件，不影响布局。
    Box(modifier = modifier.fillMaxSize()) {
        if (quickMenuExpanded) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    // 不显示涟漪，只负责接住点击
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                    ) { quickMenuExpanded = false }
                    .testTag(ChatInputTags.QUICK_PANEL_SCRIM),
            )
        }

        Surface(
            color = Color.Transparent,
            modifier = Modifier
                .fillMaxWidth()
                .then(
                    if (fullScreenMode) {
                        Modifier.fillMaxHeight()
                    } else {
                        Modifier
                    },
                )
                .align(Alignment.BottomCenter),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .then(
                        if (fullScreenMode) {
                            Modifier.fillMaxHeight()
                        } else {
                            Modifier
                        },
                    )
                    .then(
                        if (applyWindowInsets) {
                            // 用动画后的高度代替 imePadding()，键盘收起也走同一段过渡
                            Modifier.padding(bottom = windowBottomInset)
                        } else {
                            Modifier
                        },
                    )
                    .padding(horizontal = horizontalInset)
                    .padding(bottom = bottomInset)
                    // sheet 拉起时整条输入栏上移到 sheet 上方 8dp
                    .padding(bottom = sheetLift)
                    // 全屏时整个 Column 顶部 padding，把卡片顶边推到状态栏下 8dp
                    .then(
                        if (fullScreenMode) {
                            Modifier.padding(top = fullscreenTopInset)
                        } else {
                            Modifier
                        },
                    ),
                verticalArrangement = if (fullScreenMode) {
                    Arrangement.Top
                } else {
                    Arrangement.Bottom
                },
            ) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    // 关键：内容变高时向上生长，而不是向下溢出。
                    // wrapContentHeight(Bottom) 把内容贴到底边，多出来的高度全部长在顶边。
                    .wrapContentHeight(Alignment.Bottom),
            ) {
                // ── 图层负一：卡片上方附属区 ──────────────────────────────
                // 位置在卡片顶边之上 8dp；先画，所以层叠低于卡片与滑出面板。
                // 全屏输入时整块滑入收起。
                InputAuxBlock(
                    state = auxState,
                    onEvent = { event ->
                        // 队列消息回填是输入栏自己就能完成的动作：
                        // 把内容写进输入框并清掉这一条，其余事件交给调用方
                        if (event is InputAuxEvent.RefillQueued) {
                            onValueChange(event.message.content)
                            onRefillQueued(event.message)
                        } else {
                            onAuxEvent(event)
                        }
                    },
                    collapsed = fullScreenMode,
                    // 位置直接跟随卡片的当前高度：卡片顶边上移多少，它就跟多少。
                    // 用实测值 cardHeightForPanel 而不是估算，避免动画中途对不上。
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .padding(
                            bottom = cardHeightForPanel + auxState.warning.gapToCard,
                        ),
                )

                // ── 图层零：输入栏菜单 ────────────────────────────────────
                // 快捷消息与 @ / 触发的菜单共用一套卡片；两者互斥，取当前生效的那个。
                InputMenuPanel(
                    visible = activeMenu != MenuState.None,
                    items = menuItems,
                    cardHeight = cardHeightForPanel,
                    availableAboveCard = availableAboveCard,
                    onSelect = { item ->
                        when (activeMenu) {
                            MenuState.Quick -> onValueChange(
                                appendQuickMessage(value, item.subtitle),
                            )

                            MenuState.Trigger -> onValueChange(insertTriggerSelection(value, item.title))
                            MenuState.None -> Unit
                        }
                        quickMenuExpanded = false
                        triggerMenuDismissed = true
                    },
                    modifier = Modifier.align(Alignment.BottomCenter),
                )

                // ── 编辑模式面板 ──────────────────────────────────────────
                // 与快捷消息面板同款样式，因此同样贴底、同宽、同圆角。
                EditModePanel(
                    visible = editingMode,
                    cardHeight = cardHeightForPanel,
                    onClose = {
                        // 结束编辑并清空输入框
                        onValueChange("")
                        onEditingModeChange(false)
                    },
                    modifier = Modifier.align(Alignment.BottomCenter),
                )

                // ── 图层一：卡片 ──────────────────────────────────────────
                Surface(
                    modifier = Modifier
                        .fillMaxWidth()
                        // 与面板一起贴底：面板在上、卡片在下，
                        // 卡片自然盖住面板下部。
                        .align(Alignment.BottomCenter)
                        // 把卡片实际高度回写给面板与附属区：
                        // 它们的底边对齐卡片底边，减去这段高度后露在上方的那截才正好是目标高度。
                        // 锁高度期间不再回写自然高度 —— 那时量到的是被约束后的值，
                        // 写回去就成了「量到多少就锁到多少」的死循环，卡片永远长不开。
                        // 加去抖：高度变化小于 1dp 时不写，避免动画每一帧都触发重组。
                        .onSizeChanged {
                            val h = with(density) { it.height.toDp() }
                            if (abs((h - cardHeightForPanel).value) >= 1f) {
                                cardHeightForPanel = h
                            }
                            if (!cardHeightLocked && abs((h - restingCardHeight).value) >= 1f) {
                                restingCardHeight = h
                            }
                        }
                        // 平时不写死高度：卡片贴着内容自然撑开，外形由 morph 连续驱动。
                        // 只有进出全屏时临时接管，用 256ms 的容器变换长到目标高度。
                        .then(
                            if (cardHeightLocked) {
                                Modifier.height(animatedCardHeight)
                            } else {
                                Modifier
                            },
                        ),
                    shape = RoundedCornerShape(style.cornerRadius),
                    tonalElevation = 0.dp,
                    border = BorderStroke(
                        1.dp,
                        MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f),
                    ),
                    color = containerColor,
                ) {
                    Box(
                        // 锁高度期间撑满卡片，否则 Surface 会把较矮的内容贴到顶上，
                        // 贴底对齐就失效了。未锁高度时卡片本来就裹着内容，不能撑满。
                        modifier = if (cardHeightLocked) {
                            Modifier.fillMaxSize()
                        } else {
                            Modifier.fillMaxWidth()
                        },
                        // 退出全屏时内容已经回到自然高度、卡片还在往下缩：
                        // 内容贴底，视觉上就是卡片从上方合下来盖住它。
                        // 若贴顶，内容会先跳到顶上再被压回来。
                        contentAlignment = Alignment.BottomCenter,
                    ) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(style.edgePadding)
                                .then(
                                    if (fullScreenMode) Modifier.fillMaxHeight() else Modifier,
                                ),
                        ) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                ChatInputTextField(
                                    value = value,
                                    onValueChange = onValueChange,
                                    onSubmit = ::submit,
                                    sendOnEnter = style.sendOnEnter,
                                    onFocusChange = { fieldFocused = it },
                                    modifier = Modifier.weight(1f),
                                    contentPadding = fieldContentPadding,
                                    // 收起时用按钮直径兜底，卡片才会正好 48dp，
                                    // 与按钮层的高度对齐，不会溢出 8dp。
                                    minHeight = ChatInputMetrics.ButtonSize,
                                    // 全屏态把输入框高度上限放开，让文字区吃满卡片
                                    maxHeight = if (fullScreenMode) {
                                        fullscreenTargetHeight
                                    } else {
                                        ChatInputMetrics.FieldMaxHeight
                                    },
                                    placeholder = {
                                        MorphingPlaceholder(
                                            target = if (expandedLayout) {
                                                expandedPlaceholder
                                            } else {
                                                collapsedPlaceholder
                                            },
                                        )
                                    },
                                )
                            }
                            // 展开时把按钮行的位置预留出来，收起时高度归零
                            if (fieldToBandGap > 0.dp) {
                                Spacer(Modifier.height(fieldToBandGap))
                            }
                            // 全屏态让底部按钮行也贴到卡片底部，因此剩余空间用 weight 吃掉
                            if (fullScreenMode) {
                                Spacer(Modifier.weight(1f))
                            } else {
                                Spacer(Modifier.height(reservedButtonBand))
                            }
                        }
                    }
                }

                // ── 图层二：按钮 ──────────────────────────────────────────
                // 常驻图层，只跟随卡片下行。卡片展开/收起不会重建这些按钮，
                // 因此它们在屏幕上的位置始终不变。
                Row(
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .fillMaxWidth()
                        .padding(horizontal = style.edgePadding)
                        .padding(bottom = style.edgePadding)
                        .height(CollapsedContentHeight),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    // 左侧：更多 → 模型选择
                    ButtonGroup {
                        MoreButton(
                            onClick = { sheetKind = SheetKind.More },
                            slot = slotForIndex(0, 2),
                        )
                        ModelChipButton(
                            label = modelChipLabel,
                            expanded = expandedLayout,
                            onClick = {
                                // 有模型候选时开面板，否则交回调用方处理
                                if (modelSheetSections.isNotEmpty()) {
                                    sheetKind = SheetKind.Model
                                } else {
                                    onModelClick()
                                }
                            },
                            slot = slotForIndex(1, 2),
                        )
                    }
                    // 右侧：快捷消息 → 插话 → 录音 → 发送
                    // 录音和发送都可能隐藏（ASR 未配置、输入为空）。
                    // 不能按「谁可见」直接切槽位，那样组尾转移的一瞬间
                    // 圆角会从内圆角硬跳成外圆角。
                    // 这里改成按可见**进度**连续计算外缘系数：
                    // 某一侧全部收起时系数才到 1，收起过程中是插值。
                    val sendProgress = if (action != PrimaryAction.DISABLED) 1f else 0f
                    val recordProgress = if (asrConfigured) 1f else 0f

                    // 宽度与间隔共用同一组进度，补位时不会错拍
                    val sendReveal by animateFloatAsState(
                        targetValue = sendProgress,
                        animationSpec = tween(
                            durationMillis = ChatInputMetrics.MorphMillis,
                            easing = ChatInputExpandEasing,
                        ),
                        label = "sendReveal",
                    )
                    val recordReveal by animateFloatAsState(
                        targetValue = recordProgress,
                        animationSpec = tween(
                            durationMillis = ChatInputMetrics.RecordRevealMillis,
                            easing = ChatInputExpandEasing,
                        ),
                        label = "recordReveal",
                    )
                    // 每个位置左侧 / 右侧的兄弟可见进度。
                    // 必须用**动画后的** sendReveal / recordReveal，
                    // 不能用 sendProgress / recordProgress 的 0-1 离散值 ——
                    // 那样圆角只在切换的那一帧跳变，正是硬切的来源。
                    val progressAt = listOf(1f, 1f, recordReveal, sendReveal)

                    fun cornersOf(index: Int): Pair<Float, Float> = outerEdgeFactors(
                        before = progressAt.take(index),
                        after = progressAt.drop(index + 1),
                    )

                    // 间距交给每个按钮自带的 SegmentGapSpacer：
                    // 固定间距不会随按钮消失，补位时会留下一条缝
                    ButtonGroup(spacing = Dp.Unspecified) {
                        val quickCorners = cornersOf(0)
                        QuickMessageButton(
                            onClick = {
                                triggerMenuDismissed = true
                                quickMenuExpanded = !quickMenuExpanded
                            },
                            outerStart = quickCorners.first,
                            outerEnd = quickCorners.second,
                            expanded = quickMenuExpanded,
                        )
                        SegmentGapSpacer(reveal = 1f)
                        val interjectCorners = cornersOf(1)
                        InterjectButton(
                            onClick = onInterject,
                            outerStart = interjectCorners.first,
                            outerEnd = interjectCorners.second,
                            // 插话只在助手运行中有意义
                            enabled = running,
                        )
                        SegmentGapSpacer(reveal = recordReveal)
                        val recordCorners = cornersOf(2)
                        RecordButton(
                            onStartRecording = onStartRecording,
                            onStopRecording = onStopRecording,
                            outerStart = recordCorners.first,
                            outerEnd = recordCorners.second,
                            recording = recording,
                            asrConfigured = asrConfigured,
                            reveal = recordReveal,
                        )
                        SegmentGapSpacer(reveal = sendReveal)
                        val sendCorners = cornersOf(3)
                        SendButton(
                            action = action,
                            onClick = ::submit,
                            onLongClick = longSendAction,
                            outerStart = sendCorners.first,
                            outerEnd = sendCorners.second,
                            reveal = sendReveal,
                        )
                    }
                }

                // ── 图层三：全屏按钮 ──────────────────────────────────────
                // 单独一层，位置由卡片的实际高度算出来：
                // 底边距 = 卡片高度 − 8dp 边距 − 按钮直径，所以它永远坐在卡片顶边内侧。
                // 之前把它放在输入行里，全屏时输入框长得比按钮高得多，
                // 按钮就被居中带到了卡片中间，看起来完全没有跟着顶边走。
                Box(
                    modifier = Modifier
                        .align(Alignment.BottomEnd)
                        .padding(
                            end = style.edgePadding,
                            bottom = (cardHeightForPanel - style.edgePadding -
                                ChatInputMetrics.ButtonSize).coerceAtLeast(0.dp),
                        ),
                ) {
                    FullscreenSlot(
                        visible = fullscreenVisible,
                        expanded = fullScreenMode,
                        onClick = { setFullScreen(!fullScreenMode) },
                    )
                }
            }
            }
        }

        // ── 通用样式 A ────────────────────────────────────────────────
        // 盖在整条输入栏之上：点外部、点关闭按钮都能收起。
        // 面板本身禁用滑动关闭，避免和输入栏的上下手势打架。
        // 按来源挑样式：更多 → B，模型选择 → C，其余走 A。
        // 样式只是几何规格，内容由各自的 sections 决定。
        val activeSheet = when (sheetKind) {
            SheetKind.More -> SheetStyleB
            SheetKind.Model -> SheetStyleC
            SheetKind.None -> SheetStyleA
        }
        val activeSections = when (sheetKind) {
            SheetKind.More -> moreSheetSections
            SheetKind.Model -> modelSheetSections
            SheetKind.None -> emptyList()
        }
        if (activeSections.isNotEmpty()) {
            SheetStyleA(
                visible = sheetKind != SheetKind.None,
                sections = activeSections,
                maxHeight = sheetMaxHeight,
                style = activeSheet,
                onHeightChange = { sheetHeight = it },
                onDismiss = { sheetKind = SheetKind.None },
                onSelect = { option ->
                    sheetKind = SheetKind.None
                    onSheetSelect(option)
                },
            )
        }
    }
}
