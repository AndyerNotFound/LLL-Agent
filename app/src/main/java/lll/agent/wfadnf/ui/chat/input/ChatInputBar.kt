package lll.agent.wfadnf.ui.chat.input

import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.wrapContentHeight
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.lerp
import kotlinx.coroutines.delay
import lll.agent.wfadnf.R

/** 输入栏的完整外观状态，由调用方一次性给出。 */
@Immutable
data class ChatInputUiState(
    val value: String = "",
    val running: Boolean = false,
    val recording: Boolean = false,
    val asrConfigured: Boolean = false,
    val editing: Boolean = false,
    val modelName: String? = null,
    val thinkingLabel: String? = null,
    val quickMessages: List<QuickMessage> = emptyList(),
    val triggerItems: List<InputMenuItem> = emptyList(),
    val aux: InputAuxState = InputAuxState(),
    val moreSheetSections: List<SheetSection> = emptyList(),
    val modelSheetSections: List<SheetSection> = emptyList(),
    val moreToolsItems: List<InputMenuItem> = emptyList(),
)

/** 输入栏的全部出口，统一成一组回调。 */
@Immutable
data class ChatInputCallbacks(
    val onValueChange: (String) -> Unit = {},
    val onSend: (String) -> Unit = {},
    val onStop: () -> Unit = {},
    val onInterject: () -> Unit = {},
    val onStartRecording: () -> Unit = {},
    val onStopRecording: () -> Unit = {},
    val onEditingChange: (Boolean) -> Unit = {},
    val onModelClick: () -> Unit = {},
    val onSheetSelect: (SheetOption) -> Unit = {},
    val onAuxEvent: (InputAuxEvent) -> Unit = {},
)

/**
 * 输入栏。
 *
 * ## 图层顺序（自下而上）
 *
 * ```
 * 编辑中遮罩   —— 盖住聊天区，输入栏与抽屉在它之上，保持清晰
 * 抽屉遮罩     —— 下边贴输入栏卡片底边，卡片两侧更宽的部分不会露出来
 * 附属区       —— 预警条 / 队列卡片 / 更多工具 FAB（后两者自己长成浮窗）
 * 抽屉卡片     —— 底边与卡片对齐，卡片盖住它下半段
 * 输入栏卡片   —— 高度由输入框实测高度推导
 * 按钮行       —— 常驻，只跟随卡片下行
 * ```
 *
 * ## 高度的唯一来源
 *
 * `morph` 是「收起 / 展开」的连续进度（CONTAINER = 500ms）。输入框的上、下、左、右
 * 内边距都由它插值，卡片高度 = 上 + 输入框高度 + 下，三者都是动画值，
 * 因此外轮廓是一条连续曲线，不存在两套高度互相裁剪。
 *
 * 输入框实例在收起 / 展开之间**不重建**：焦点不会丢，
 * 键盘也不会因为重组而收起。
 */
@Composable
fun ChatInputBar(
    state: ChatInputUiState,
    callbacks: ChatInputCallbacks,
    modifier: Modifier = Modifier,
    applyWindowInsets: Boolean = true,
    modelLogo: (@Composable () -> Unit)? = null,
) {
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    val density = LocalDensity.current
    val configuration = LocalConfiguration.current

    // 输入框的真实状态：文字来自 state.value，光标位置只存在这里。
    // 触发词要按「光标前那个 token」判断，选完候选项要插在光标处，
    // 所以必须用 TextFieldValue —— String 拿不到光标。
    var fieldValue by remember { mutableStateOf(TextFieldValue(state.value)) }
    // 外部改了文字（发送清空、回填队列消息）时同步过来，光标落在末尾
    LaunchedEffect(state.value) {
        if (fieldValue.text != state.value) {
            fieldValue = TextFieldValue(state.value, TextRange(state.value.length))
        }
    }
    // 焦点态由输入框上报，卡片描边据此变色（M3 的焦点指示）
    var fieldFocused by remember { mutableStateOf(false) }

    val action = InputActionState(
        hasContent = state.value.isNotEmpty(),
        running = state.running,
        asrConfigured = state.asrConfigured,
        queuedCount = state.aux.queued.size,
    )
    val sendVisual = sendVisualFor(action)
    val reveal = rememberAnimatedReveal(rightGroupRevealFor(action))
    val rightWidth = rightGroupWidth(reveal)

    fun hideKeyboard() {
        // 先交还焦点再收键盘，避免部分输入法吞掉这次点击
        focusManager.clearFocus(force = true)
        keyboardController?.hide()
    }

    fun submit() {
        when (sendVisual) {
            // 中止生成不该收键盘：用户多半还要接着改这句话
            SendVisual.Stop -> callbacks.onStop()
            SendVisual.Ready -> {
                hideKeyboard()
                callbacks.onSend(state.value)
            }
            SendVisual.Hidden -> Unit
        }
    }

    // ── 键盘与窗口内边距 ─────────────────────────────────────────
    val imeInsets = WindowInsets.ime
    val navBottomPx = WindowInsets.navigationBars.getBottom(density)
    val imeBottomPx = imeInsets.getBottom(density)
    val targetWindowBottom = with(density) { maxOf(imeBottomPx, navBottomPx).toDp() }
    // imePadding() 是瞬间归零的：键盘一收，输入栏硬切下移，与卡片形变对不上。
    // 这里自己把 IME 高度做成 CONTAINER 动画，收起键盘也走同一段过渡。
    val windowBottomInset by animateDpAsState(
        targetValue = if (applyWindowInsets) targetWindowBottom else 0.dp,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "windowBottomInset",
    )
    var keyboardVisible by remember { mutableStateOf(false) }
    // 键盘收起后先压住展开态一个节拍，让容器变换跑完再真正收回
    var keyboardHold by remember { mutableStateOf(false) }
    LaunchedEffect(imeInsets, density) {
        snapshotFlow { imeInsets.getBottom(density) > 0 }.collect { visible ->
            keyboardVisible = visible
            keyboardHold = !visible
        }
    }
    // 压住的节拍单独计时。原先 delay 写在 collect 里，会**阻塞后续事件**：
    // 键盘收起后 CONTAINER 内又弹起时，keyboardVisible 一直停在 false，
    // bottomInset 就按「键盘没开」算，卡片会被顶到错误位置一整个节拍。
    LaunchedEffect(keyboardHold) {
        if (keyboardHold) {
            delay(ChatInputTime.CONTAINER.toLong())
            keyboardHold = false
        }
    }

    // ── 抽屉 ─────────────────────────────────────────────────────
    var drawerSource by remember { mutableStateOf(DrawerSource.None) }
    // 选完候选项后那个 token 视为「已解析」，抽屉不再为它重开。
    // 记 token 而不是布尔：光标挪走或 token 变了，触发词重新生效；
    // 用布尔 +「文字一变就复位」的话，插入候选本身就会把抽屉弹回来。
    var dismissedToken by remember { mutableStateOf<String?>(null) }
    val tokenBeforeCaret = triggerTokenBeforeCaret(fieldValue)
    val trigger = if (tokenBeforeCaret == dismissedToken) null else menuTriggerFor(fieldValue)
    // 编辑中优先级最高；其次是 @ / 触发；最后是手动点开
    val resolvedDrawer = resolveDrawerSource(
        editing = state.editing,
        trigger = trigger,
        manual = drawerSource,
    )
    val drawerOpen = resolvedDrawer != DrawerSource.None
    // 抽屉展开进度。
    // 用 rememberContainerProgress（容器节流）而不是 animateFloatAsState：
    // 抽屉是「容器变换」，节流才能保证被打断时以当前形状变换到新形状。
    val drawerProgress by rememberContainerProgress(
        target = if (drawerOpen) 1f else 0f,
    )
    // 粘性抽屉类型：收起动画期间（progress > 0）保持最后显示的内容。
    // 否则关闭编辑中时 editing 先变 false、抽屉内容瞬跳成空快捷消息列表
    // （"No Quick Message"），然后才收起。
    // 先算 displayDrawer 再更新 lastDrawer：本帧有新来源时新来源压过粘性值，
    // 否则从快捷消息切到 @ 的那一帧会闪一下旧内容。
    var lastDrawer by remember { mutableStateOf(DrawerSource.None) }
    val displayDrawer = stickyDrawerSource(resolvedDrawer, lastDrawer, drawerProgress)
    if (displayDrawer != DrawerSource.None) {
        lastDrawer = displayDrawer
    }
    val drawerItems = when (displayDrawer) {
        DrawerSource.Quick -> state.quickMessages.map { InputMenuItem(it.title, it.content) }
        DrawerSource.Trigger -> state.triggerItems
        else -> emptyList()
    }

    fun closeDrawer() {
        drawerSource = DrawerSource.None
        dismissedToken = tokenBeforeCaret
        if (state.editing) {
            // 关闭编辑中：结束编辑并清空输入框
            callbacks.onValueChange("")
            callbacks.onEditingChange(false)
        }
    }

    // ── 浮窗 ─────────────────────────────────────────────────────
    var floatingOpen by remember { mutableStateOf(false) }
    var queueExpanded by remember { mutableStateOf(false) }
    var sheetKind by remember { mutableStateOf(SheetKind.None) }

    // 系统返回键先收最上层的浮层，全收完才交还给系统（退出页面）。
    // 之前整个输入栏没有 BackHandler：抽屉 / 浮窗开着时按返回，直接把 Activity 退掉了。
    //
    // Sheet 不参与：ModalBottomSheet 自带返回键处理（播完退场才回调 onDismiss），
    // 这里再置一次 None 会把退场动画掐断。
    BackHandler(enabled = drawerOpen || floatingOpen || queueExpanded) {
        if (drawerOpen) {
            closeDrawer()
        } else {
            floatingOpen = false
            queueExpanded = false
        }
    }

    val expandedLayout = keyboardVisible || state.value.isNotEmpty() ||
        keyboardHold || state.editing

    val screenHeight = configuration.screenHeightDp.dp
    val statusBarHeight = with(density) { WindowInsets.statusBars.getTop(density).toDp() }

    // ── 形态进度 ─────────────────────────────────────────────────
    val morph by animateFloatAsState(
        targetValue = if (expandedLayout) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "morph",
    )
    val horizontalInset by animateDpAsState(
        targetValue = if (expandedLayout) {
            ChatInputGeometry.ExpandedScreenInset
        } else {
            ChatInputGeometry.CollapsedScreenInset
        },
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "horizontalInset",
    )
    val bottomInset by animateDpAsState(
        targetValue = if (keyboardVisible) {
            ChatInputGeometry.ExpandedScreenInset
        } else {
            ChatInputGeometry.CollapsedScreenInset
        },
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "bottomInset",
    )

    val cardWidth = (configuration.screenWidthDp.dp - horizontalInset * 2)
        .coerceAtLeast(ChatInputGeometry.ButtonSize)

    // ── 底部占用（提前算，输入框高度上限依赖它）───────────────────
    // 卡片底部距屏幕底的距离（IME / 导航栏 + 底部 inset）
    val cardBottomFromScreen = windowBottomInset + bottomInset

    // 上边距：收起 ↔ 展开之间连续插值（提前算，输入框高度上限依赖它）。
    // 下边距不再单独插值：卡片高度走 cardChrome(morph)，它已经含了上下两边。
    val fieldTop = lerp(
        ChatInputGeometry.CardEdgePadding,
        ChatInputGeometry.FieldExpandedTop,
        morph,
    )

    // ── 输入框尺寸 ───────────────────────────────────────────────
    // 输入框上限：卡片顶边不能越过状态栏下 8dp。
    // 内容变多时输入框自然长高、推挤卡片，最高长到这里。
    val fieldMaxHeightValue = fieldMaxHeight(
        screenHeight = screenHeight,
        statusBarHeight = statusBarHeight,
        bottomOccupied = cardBottomFromScreen,
    )
    // 输入框实测的自然高度，是卡片高度的唯一输入
    var fieldNaturalHeight by remember { mutableStateOf(ChatInputGeometry.FieldMinHeight) }
    // 打字场景要连续跟手，所以用 animateDpAsState 而不是容器变换的节流器：
    // 节流器每 CONTAINER 才重算一次目标，每敲一个字符就重起一段动画，
    // 尺寸永远滞后一截。
    val fieldHeight by animateDpAsState(
        targetValue = fieldNaturalHeight.coerceIn(
            ChatInputGeometry.FieldMinHeight,
            fieldMaxHeightValue,
        ),
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "fieldHeight",
    )

    // 模型 chip 的最大宽度要先算出来：左边留多少位取决于 chip 在不在，
    // 而「在不在」正是由这个宽度定的（0dp = 放不下，整颗不组合）。
    val chipMaxWidth = modelChipMaxWidth(cardWidth, rightWidth)

    // 左边只按**真的画出来的东西**留位：更多按钮 + 组内间距，
    // chip 放不下时它整颗不画，就不能替它留一格 40dp ——
    // 否则收起态的 placeholder 凭空少 40dp，窄屏上直接被硬切。
    val leftGroupCollapsed = ChatInputGeometry.ButtonSize + ChatInputGeometry.ButtonGap +
        if (chipMaxWidth > 0.dp) ChatInputGeometry.ButtonSize else 0.dp
    // 水平滑动整体推迟到文字带与按钮带垂直分离之后（见 fieldSlideProgress）：
    // 之前输入框保持收起态的左右边距，文字不会钻到 chip 圆 / 右组按钮的底下。
    val fieldSlide = fieldSlideProgress(morph)
    val fieldStart = lerp(
        ChatInputGeometry.CardEdgePadding + leftGroupCollapsed + ChatInputGeometry.FieldCollapsedGap,
        ChatInputGeometry.FieldExpandedStart,
        fieldSlide,
    )
    val fieldEnd = lerp(
        ChatInputGeometry.CardEdgePadding + rightWidth + ChatInputGeometry.FieldCollapsedGap,
        ChatInputGeometry.FieldExpandedEndTotal,
        fieldSlide,
    )

    // ── 卡片高度 ─────────────────────────────────────────────────
    // chrome 由 morph 插值（纯函数 cardChrome），输入框高度已经是动画值，
    // 两者相加就是卡片高度 —— **不再套第二层动画**：原先 fieldHeight 缓动一次、
    // cardHeight 再缓动一次，卡片会比输入框慢整整一拍，看起来就是
    //「输入框先长、卡片后撑」。
    val cardHeight = cardChrome(morph) + fieldHeight

    // ── 抽屉可用高度 ─────────────────────────────────────────────
    val availableAboveCard = drawerAvailableAboveCard(
        screenHeight = screenHeight,
        cardBottomFromScreen = cardBottomFromScreen,
        cardHeight = cardHeight,
        ceiling = drawerTopLimit(statusBarHeight),
    )
    // 抽屉实际露出高度：编辑中恒为一条标题的高度，普通抽屉受可用空间限制。
    // 编辑中那条要跟着字号长（标题行高是 sp），所以把当前字号传进去；
    // 行为层保持纯函数，字号在调用点读。
    val drawerRevealHeight = drawerReveal(
        availableAboveCard = availableAboveCard,
        editing = displayDrawer == DrawerSource.Editing,
        fontScale = density.fontScale,
    )
    // 卡片栈（含抽屉）的占用高度：抽屉关闭时只占卡片高，打开时露出 reveal。
    // 抽屉本体用固定全展开高度 + translationY 滑动，外层 Box 用这个高度裁剪。
    val drawerStack = drawerStackHeight(cardHeight, drawerRevealHeight, drawerProgress)

    // ── 模型 chip ────────────────────────────────────────────────
    // chipMaxWidth 在上面算好了（左边留位要用它）
    val modelLabel = buildString {
        state.thinkingLabel?.let { append(it).append(" · ") }
        append(state.modelName.orEmpty())
    }

    Box(modifier = modifier.fillMaxSize()) {
        // ── 图层 -2：编辑中遮罩 ───────────────────────────────────
        // 盖住聊天区；输入栏与抽屉后画，因此它们保持清晰。
        // 只拦截不关闭：点它不会结束编辑态。
        ChatInputEditShield(visible = state.editing, modifier = Modifier.fillMaxSize())

        // ── 图层 -1：抽屉遮罩 ─────────────────────────────────────
        // 盖满全屏；卡片在它上层，所以卡片依然亮。
        // 抽屉展开时它同时承担「点外部关闭」，因此不必再叠一层透明层。
        ChatInputDrawerScrim(
            visible = drawerOpen && !state.editing,
            onDismiss = { closeDrawer() },
            contentDescription = stringResource(R.string.input_scrim_close_drawer),
        )

        // 浮窗（队列卡片 / FAB 面板）展开时铺一层透明层接点击。
        // 与抽屉互斥，所以两层不会同时出现。
        OutsideClickCatcher(
            visible = !drawerOpen && (floatingOpen || queueExpanded),
            onDismiss = {
                floatingOpen = false
                queueExpanded = false
            },
            modifier = Modifier.fillMaxSize(),
        )

        // ── 输入栏本体 ───────────────────────────────────────────
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .align(Alignment.BottomCenter)
                .padding(
                    start = horizontalInset,
                    end = horizontalInset,
                    bottom = cardBottomFromScreen,
                ),
            verticalArrangement = Arrangement.Bottom,
        ) {
            // ── 图层 0：卡片上方附属区 ────────────────────────────
            // 始终组合：附属区的高度由 InputAuxBlock 自己按容器变换收放。
            // 之前这里用 if (auxVisible) 决定要不要组合，结果附属区一隐藏
            // 就被摘出组合，它自己的收起动画永远跑不到，整块瞬跳消失。
            InputAuxBlock(
                state = state.aux,
                running = state.running,
                collapsed = false,
                onEvent = { event ->
                    when (event) {
                        InputAuxEvent.QueueClick -> {
                            queueExpanded = !queueExpanded
                            if (queueExpanded) floatingOpen = false
                        }

                        InputAuxEvent.MoreToolsClick -> {
                            floatingOpen = !floatingOpen
                            if (floatingOpen) queueExpanded = false
                        }

                        else -> callbacks.onAuxEvent(event)
                    }
                },
                toolsExpanded = floatingOpen,
                queueExpanded = queueExpanded,
                toolsItems = state.moreToolsItems,
                // 浮窗最高只能长到「卡片顶边到状态栏下沿」这段空间，
                // 否则横屏 / 键盘弹起时会画到状态栏上面
                availableHeight = availableAboveCard,
                modifier = Modifier.fillMaxWidth(),
            )

            // ── 卡片栈：抽屉 / 卡片 / 按钮 同底对齐 ────
            // 高度用动画的 drawerStack，但**不在这一层裁剪**——卡片的
            // outwardStroke 是向外描边，若在卡片栈层 clip 会连描边一起裁掉。
            // 裁剪只收进抽屉自己的容器里（下面那个 Box）。
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(drawerStack),
                contentAlignment = Alignment.BottomCenter,
            ) {
                // 图层 1：抽屉单独的裁剪容器（抽屉滑出部分只在这里被裁）
                Box(
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .height(drawerStack)
                        .clipToBounds(),
                    contentAlignment = Alignment.BottomCenter,
                ) {
                    ChatInputDrawer(
                        progress = drawerProgress,
                        reveal = drawerRevealHeight,
                        items = drawerItems,
                        cardWidth = cardWidth,
                        cardHeight = cardHeight,
                        editing = displayDrawer == DrawerSource.Editing,
                        onDismiss = { closeDrawer() },
                        onSelect = { item ->
                            // 用 displayDrawer 而不是 resolvedDrawer：收起动画期间
                            // 用户仍可能点中列表项，那时 resolvedDrawer 已经是 None，
                            // 原来的 when 会静默吞掉这次点击。
                            val next = when (displayDrawer) {
                                DrawerSource.Quick ->
                                    appendQuickMessage(fieldValue, item.subtitle)

                                DrawerSource.Trigger ->
                                    insertTriggerSelection(fieldValue, item.title)

                                else -> null
                            }
                            if (next != null) {
                                fieldValue = next
                                callbacks.onValueChange(next.text)
                                // 记下插入后的 token：抽屉不再为它重开
                                dismissedToken = triggerTokenBeforeCaret(next)
                            }
                            drawerSource = DrawerSource.None
                        },
                        modifier = Modifier.align(Alignment.BottomCenter),
                    )
                }

                // 图层 2：输入栏卡片
                Surface(
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .fillMaxWidth()
                        .height(cardHeight)
                        .outwardStroke(
                            radius = ChatInputGeometry.CardRadius,
                            // 焦点指示：聚焦时描边换成主色（M3 的文字栏聚焦时
                            // indicator 必须变色），失焦回到 outlineVariant
                            color = if (fieldFocused) {
                                MaterialTheme.colorScheme.primary
                            } else {
                                MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f)
                            },
                            width = ChatInputGeometry.CardStrokeWidth,
                        )
                        .testTag(ChatInputTags.CARD),
                    shape = RoundedCornerShape(ChatInputGeometry.CardRadius),
                    color = MaterialTheme.colorScheme.surfaceContainerLow,
                    tonalElevation = 0.dp,
                ) {
                    // 输入框：显示高度用动画值，测量高度不受它约束。
                    // 若把动画高度直接当约束传下去，onSizeChanged 量到的就是
                    // 被夹过的值，写回目标高度后形成自反馈，卡片再也长不开。
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = fieldStart, end = fieldEnd, top = fieldTop)
                            .height(fieldHeight)
                            .clipToBounds(),
                        contentAlignment = Alignment.TopStart,
                    ) {
                        ChatInputTextField(
                            value = fieldValue,
                            onValueChange = { next ->
                                fieldValue = next
                                callbacks.onValueChange(next.text)
                            },
                            onFocusChange = { fieldFocused = it },
                            // 显示高度由外层 Box 裁切，这里按内容自然测量；
                            // 若把动画高度当约束传下去，量到的就是被夹过的值，
                            // 写回目标高度后形成自反馈，卡片再也长不开。
                            modifier = Modifier.wrapContentHeight(unbounded = true),
                            maxHeight = fieldMaxHeightValue,
                            onHeightChange = { fieldNaturalHeight = it },
                            placeholder = {
                                Text(
                                    text = stringResource(R.string.chat_input_placeholder),
                                    style = inputTextStyle(),
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    maxLines = 1,
                                    // 不给 overflow 就是 Clip：收起态可用宽度装不下整句时，
                                    // 字形会被硬切一半（不是省略号），看着像渲染坏了。
                                    overflow = TextOverflow.Ellipsis,
                                )
                            },
                        )
                    }
                }

                // 图层 3：按钮行。常驻图层，只跟随卡片下行；
                // 卡片展开 / 收起不重建按钮，屏幕位置因此始终不动。
                Row(
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .fillMaxWidth()
                        .padding(
                            start = ChatInputGeometry.CardEdgePadding,
                            end = ChatInputGeometry.CardEdgePadding,
                            bottom = ChatInputGeometry.CardEdgePadding,
                        )
                        .height(ChatInputGeometry.ButtonSize),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    LeftButtonGroup(
                        modelLabel = modelLabel,
                        // chip 等卡片长高之后再展开。
                        //
                        // 按钮行画在卡片**上层**，chip 一展开就横向伸到输入文字
                        // 那一行，surfaceContainerHigh 的不透明底色会把第一行
                        // 左端盖掉。
                        //
                        // 垂直方向（单行、fieldHeight = 40dp）：
                        //   文字带 = [fieldTop + 8, fieldTop + 32]
                        //     fieldTop = 4 + 8 · morph
                        //     字形在 40dp 高的输入框里垂直居中：外层 Box 的
                        //     TopStart 只把输入框本身顶到上沿，居中由 decorationBox
                        //     的 CenterStart 决定。
                        //   按钮带 = [cardHeight − 44, cardHeight − 4]
                        //     cardHeight = 8 + 60 · morph + 40
                        //   两带分开 ⇔ 36 + 8·morph ≤ 4 + 60·morph ⇔ morph ≥ 0.615
                        // 取 0.8 作阈值：此时文字带已高出按钮带约 9.6dp
                        // （文字带底 42.4dp、按钮带顶 52dp），
                        // chip 再怎么往右长也碰不到字。
                        // 水平滑动同理：FieldSlideStart = 0.62 > 0.615，
                        // 输入框左沿开始往左走时两带已经分开。
                        modelExpanded = expandedLayout && morph > 0.8f,
                        modelMaxWidth = chipMaxWidth,
                        moreToggled = sheetKind == SheetKind.More,
                        onMoreClick = {
                            floatingOpen = false
                            queueExpanded = false
                            // 没内容就别开：ModalBottomSheet 会显示一条空白面板，
                            // 而且意图留着关不掉（按钮看着是选中态却什么都没有）。
                            // 关闭只走 scrim / 返回键 / 关闭按钮 / 选中项，
                            // 这样退场动画才播得完。
                            if (state.moreSheetSections.isNotEmpty()) {
                                sheetKind = SheetKind.More
                            }
                        },
                        onModelClick = {
                            if (state.modelSheetSections.isNotEmpty()) {
                                sheetKind = SheetKind.Model
                            } else {
                                callbacks.onModelClick()
                            }
                        },
                        modelLogo = modelLogo,
                    )
                    RightButtonGroup(
                        reveal = reveal,
                        interjectToggled = action.interjectToggled,
                        recording = state.recording,
                        sendVisual = sendVisual,
                        quickToggled = resolvedDrawer == DrawerSource.Quick,
                        onQuickClick = {
                            // 手动开关抽屉时把当前 token 记成「已解析」，
                            // 否则点一下关掉会立刻被触发词再弹开
                            dismissedToken = tokenBeforeCaret
                            drawerSource = if (resolvedDrawer == DrawerSource.Quick) {
                                DrawerSource.None
                            } else {
                                floatingOpen = false
                                queueExpanded = false
                                DrawerSource.Quick
                            }
                        },
                        onInterjectClick = callbacks.onInterject,
                        onStartRecording = callbacks.onStartRecording,
                        onStopRecording = callbacks.onStopRecording,
                        onSendClick = ::submit,
                    )
                }

            }
        }

        // 浮窗由 InputAuxBlock 内部的容器变换承担：FAB / 队列卡片自己长成浮窗，
        // 不再存在独立的浮窗 View，因此不会出现两层叠着。

        // ── 图层 6：Sheet ────────────────────────────────────────
        // 条件以「打开意图」为准：ModalBottomSheet 的退场动画由它自己的
        // sheetState.hide() 驱动，动画期间 composable 必须留在组合里。
        // 旧实现只用 if (activeSections.isNotEmpty())，sheetKind 一变 None 就把它
        // 摘出组合，退场当场断掉 —— 这正是「选完一项面板硬切消失」的根因。
        // 再叠一个「内容非空」是为了不弹一条空白面板。
        val activeSections = when (sheetKind) {
            SheetKind.More -> state.moreSheetSections
            SheetKind.Model -> state.modelSheetSections
            SheetKind.None -> emptyList()
        }
        if (sheetKind != SheetKind.None && activeSections.isNotEmpty()) {
            SheetStyleA(
                sections = activeSections,
                // maxHeight 只约束内容列；面板顶边就是内容列顶边 ——
                // 官方拖拽把手已移除，不再有那 48dp 要扣。
                maxHeight = (
                    screenHeight - statusBarHeight - 128.dp
                    ).coerceAtLeast(56.dp),
                onDismiss = { sheetKind = SheetKind.None },
                onSelect = { option ->
                    sheetKind = SheetKind.None
                    callbacks.onSheetSelect(option)
                },
            )
        }
    }
}

