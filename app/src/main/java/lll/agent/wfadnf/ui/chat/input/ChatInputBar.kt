package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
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
import androidx.compose.material.icons.Icons
import androidx.compose.material3.Icon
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
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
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
 * `morph` 是「收起 / 展开」的连续进度（384ms）。输入框的上、下、左、右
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
    // 这里自己把 IME 高度做成 384ms 动画，收起键盘也走同一段过渡。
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
    // 键盘收起后 384ms 内又弹起时，keyboardVisible 一直停在 false，
    // bottomInset 就按「键盘没开」算，卡片会被顶到错误位置一整个节拍。
    LaunchedEffect(keyboardHold) {
        if (keyboardHold) {
            delay(ChatInputTime.CONTAINER.toLong())
            keyboardHold = false
        }
    }

    // ── 抽屉 ─────────────────────────────────────────────────────
    var drawerSource by remember { mutableStateOf(DrawerSource.None) }
    var triggerDismissed by remember { mutableStateOf(false) }
    LaunchedEffect(state.value) { triggerDismissed = false }
    val trigger = if (triggerDismissed) null else menuTriggerFor(state.value)
    // 编辑中优先级最高；其次是 @ / 触发；最后是手动点开
    val resolvedDrawer = when {
        state.editing -> DrawerSource.Editing
        trigger != null -> DrawerSource.Trigger
        drawerSource == DrawerSource.Quick -> DrawerSource.Quick
        else -> DrawerSource.None
    }
    val drawerOpen = resolvedDrawer != DrawerSource.None
    // 抽屉展开进度。
    // 用 rememberContainerProgress（384ms 节流）而不是 animateFloatAsState：
    // 抽屉是「容器变换」，节流才能保证被打断时以当前形状变换到新形状。
    val drawerProgress by rememberContainerProgress(
        target = if (drawerOpen) 1f else 0f,
    )
    // 粘性抽屉类型：收起动画期间（progress > 0）保持最后显示的内容。
    // 否则关闭编辑中时 editing 先变 false、抽屉内容瞬跳成空快捷消息列表
    // （"No Quick Message"），然后才收起。
    var lastDrawer by remember { mutableStateOf(DrawerSource.None) }
    if (resolvedDrawer != DrawerSource.None) {
        lastDrawer = resolvedDrawer
    }
    val displayDrawer = if (drawerProgress > 0f) lastDrawer else resolvedDrawer
    val drawerItems = when (displayDrawer) {
        DrawerSource.Quick -> state.quickMessages.map { InputMenuItem(it.title, it.content) }
        DrawerSource.Trigger -> state.triggerItems
        else -> emptyList()
    }

    fun closeDrawer() {
        drawerSource = DrawerSource.None
        triggerDismissed = true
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

    // 四边内边距：收起 ↔ 展开之间连续插值（提前算，输入框高度上限依赖 top/bottom）
    val fieldTop = lerp(
        ChatInputGeometry.CardEdgePadding,
        ChatInputGeometry.FieldExpandedTop,
        morph,
    )
    val fieldBottom = lerp(
        ChatInputGeometry.CardEdgePadding,
        ChatInputGeometry.FieldExpandedBottomTotal,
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
    // 用 animateDpAsState 而不是 rememberContainerHeight：
    // 后者是 384ms 节流（每 384ms 才重算一次目标），打字时每敲一个字符
    // 就重起一段动画，尺寸永远滞后一截，手感不跟手。
    // 打字场景要的是连续跟手，这里不能用容器变换的节流器。
    val fieldHeight by animateDpAsState(
        targetValue = fieldNaturalHeight.coerceIn(
            ChatInputGeometry.FieldMinHeight,
            fieldMaxHeightValue,
        ),
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "fieldHeight",
    )

    val leftGroupCollapsed =
        ChatInputGeometry.ButtonSize * 2 + ChatInputGeometry.ButtonGap
    val fieldStart = lerp(
        ChatInputGeometry.CardEdgePadding + leftGroupCollapsed + ChatInputGeometry.FieldCollapsedGap,
        ChatInputGeometry.FieldExpandedStart,
        morph,
    )
    val fieldEnd = lerp(
        ChatInputGeometry.CardEdgePadding + rightWidth + ChatInputGeometry.FieldCollapsedGap,
        ChatInputGeometry.FieldExpandedEndTotal,
        morph,
    )

    // ── 卡片高度 ─────────────────────────────────────────────────
    // 卡片高度由输入框推导，也要跟手：打字时它若走 384ms 节流，
    // 卡片会比输入框慢一截，看起来就是「输入框先长、卡片后撑」。
    val naturalCardHeight = fieldTop + fieldHeight + fieldBottom
    val cardHeight by animateDpAsState(
        targetValue = naturalCardHeight,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "cardHeight",
    )

    // ── 抽屉可用高度 ─────────────────────────────────────────────
    val drawerCeiling = drawerTopLimit(statusBarHeight)
    val drawerTotalMax = (screenHeight - cardBottomFromScreen - drawerCeiling)
        .coerceAtLeast(cardHeight)
    val availableAboveCard = (drawerTotalMax - cardHeight).coerceAtLeast(0.dp)

    // 抽屉实际露出高度。
    // 编辑中抽屉永远只露一条标题（EditDrawerReveal），与是否全屏无关——
    // 之前非全屏时它退化成 minOf(availableAboveCard, DrawerMaxReveal)，
    // 和普通抽屉一样占 256/327dp，所以编辑中也「占位很高」。
    // 普通抽屉：全屏用固定值（与 drawerReserve 一致），非全屏受可用空间限制。
    val drawerReveal = when (displayDrawer) {
        DrawerSource.Editing -> ChatInputGeometry.EditDrawerReveal
        else -> minOf(availableAboveCard, ChatInputGeometry.DrawerMaxReveal)
    }
    // 卡片栈（含抽屉）的占用高度：抽屉关闭时只占卡片高，打开时露出 reveal。
    // 抽屉本体用固定全展开高度 + translationY 滑动，外层 Box 用这个高度裁剪。
    val drawerStackHeight = cardHeight + drawerReveal * drawerProgress

    // ── 模型 chip ────────────────────────────────────────────────
    val chipMaxWidth = modelChipMaxWidth(cardWidth, rightWidth)
    val modelLabel = buildString {
        state.thinkingLabel?.let { append(it).append(" · ") }
        append(state.modelName.orEmpty())
    }

    // ── 附属区是否需要出现 ───────────────────────────────────────
    // 高度由 InputAuxBlock 自己按容器变换收放，这里只决定要不要组合它
    val auxVisible = state.aux.queued.isNotEmpty() ||
        state.aux.moreTools.visible ||
        state.aux.warning.visible

    Box(modifier = modifier.fillMaxSize()) {
        // ── 图层 -2：编辑中遮罩 ───────────────────────────────────
        // 盖住聊天区；输入栏与抽屉后画，因此它们保持清晰
        EditModeShield(visible = state.editing, modifier = Modifier.fillMaxSize())

        // ── 图层 -1：抽屉遮罩 ─────────────────────────────────────
        // 下边贴输入栏卡片底边，卡片两侧更宽的部分不会被漏出来。
        // 抽屉展开时它同时承担「点外部关闭」，因此不必再叠一层透明层。
        DrawerScrim(
            visible = drawerOpen && !state.editing,
            onDismiss = { closeDrawer() },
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
            // 全屏时传 collapsed，让它自己收拢到 0 高度，
            // 这样卡片顶边的位移是连续的，而不是整块突然消失
            if (auxVisible) {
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
                    modifier = Modifier.fillMaxWidth(),
                )
            }

            // ── 卡片栈：抽屉 / 卡片 / 按钮 同底对齐 ────
            // 高度用动画的 drawerStackHeight，但**不在这一层裁剪**——卡片的
            // outwardStroke 是向外描边，若在卡片栈层 clip 会连描边一起裁掉。
            // 裁剪只收进抽屉自己的容器里（下面那个 Box）。
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(drawerStackHeight),
                contentAlignment = Alignment.BottomCenter,
            ) {
                // 图层 1：抽屉单独的裁剪容器（抽屉滑出部分只在这里被裁）
                Box(
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .height(drawerStackHeight)
                        .clipToBounds(),
                    contentAlignment = Alignment.BottomCenter,
                ) {
                    ChatInputDrawer(
                        progress = drawerProgress,
                        reveal = drawerReveal,
                        items = drawerItems,
                        cardWidth = cardWidth,
                        cardHeight = cardHeight,
                        editing = displayDrawer == DrawerSource.Editing,
                        onDismiss = { closeDrawer() },
                        onSelect = { item ->
                            when (resolvedDrawer) {
                                DrawerSource.Quick -> callbacks.onValueChange(
                                    appendQuickMessage(state.value, item.subtitle),
                                )

                                DrawerSource.Trigger -> callbacks.onValueChange(
                                    insertTriggerSelection(state.value, item.title),
                                )

                                else -> Unit
                            }
                            drawerSource = DrawerSource.None
                            triggerDismissed = true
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
                            color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f),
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
                            value = state.value,
                            onValueChange = callbacks.onValueChange,
                            onSubmit = ::submit,
                            sendOnEnter = false,
                            onFocusChange = {},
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
                        modelExpanded = expandedLayout,
                        modelMaxWidth = chipMaxWidth,
                        moreToggled = sheetKind == SheetKind.More,
                        onMoreClick = {
                            floatingOpen = false
                            queueExpanded = false
                            sheetKind = SheetKind.More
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
                            triggerDismissed = true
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
                        onSendLongClick = null,
                    )
                }

            }
        }

        // 浮窗由 InputAuxBlock 内部的容器变换承担：FAB / 队列卡片自己长成浮窗，
        // 不再存在独立的浮窗 View，因此不会出现两层叠着。

        // ── 图层 6：Sheet ────────────────────────────────────────
        val activeSections = when (sheetKind) {
            SheetKind.More -> state.moreSheetSections
            SheetKind.Model -> state.modelSheetSections
            SheetKind.None -> emptyList()
        }
        if (activeSections.isNotEmpty()) {
            SheetStyleA(
                visible = sheetKind != SheetKind.None,
                sections = activeSections,
                maxHeight = (screenHeight - statusBarHeight - 128.dp).coerceAtLeast(56.dp),
                style = when (sheetKind) {
                    SheetKind.More -> SheetStyleB
                    SheetKind.Model -> SheetStyleC
                    SheetKind.None -> SheetStyleA
                },
                onDismiss = { sheetKind = SheetKind.None },
                onSelect = { option ->
                    sheetKind = SheetKind.None
                    callbacks.onSheetSelect(option)
                },
            )
        }
    }
}

