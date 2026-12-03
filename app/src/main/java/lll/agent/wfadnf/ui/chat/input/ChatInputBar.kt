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
import androidx.compose.material.icons.rounded.CloseFullscreen
import androidx.compose.material.icons.rounded.Fullscreen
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
 * 附属区       —— 预警条 / 队列卡片 / 更多工具 FAB
 * 抽屉卡片     —— 底边与卡片对齐，卡片盖住它下半段
 * 输入栏卡片   —— 高度由输入框实测高度推导
 * 按钮行       —— 常驻，只跟随卡片下行
 * 全屏按钮     —— 跟随卡片顶边
 * 悬浮卡片     —— FAB 与队列的展开面板
 * ```
 *
 * ## 高度的唯一来源
 *
 * `morph` 是「收起 / 展开」的连续进度（384ms）。输入框的上、下、左、右
 * 内边距都由它插值，卡片高度 = 上 + 输入框高度 + 下，三者都是动画值，
 * 因此外轮廓是一条连续曲线，不存在两套高度互相裁剪。
 *
 * 输入框实例在收起 / 展开 / 全屏之间**不重建**：焦点不会丢，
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
        hideKeyboard()
        when (sendVisual) {
            SendVisual.Stop -> callbacks.onStop()
            SendVisual.Ready -> callbacks.onSend(state.value)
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
            if (!visible) {
                keyboardHold = true
                delay(ChatInputTime.CONTAINER.toLong())
                keyboardHold = false
            } else {
                keyboardHold = false
            }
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
    // 抽屉展开进度：drawerReserve 与抽屉高度共用这一个动画源。
    // 用 rememberContainerProgress（和 cardHeight 的 rememberContainerHeight 同一套
    // 节流机制），而不是 animateFloatAsState——两者更新频率不一致时，
    // cardHeight 滞后一拍，drawerHeight 就被带歪（关闭时先拉高再隐藏）。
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

    // ── 全屏 / 浮窗 ──────────────────────────────────────────────
    var fullscreen by remember { mutableStateOf(false) }
    var floatingOpen by remember { mutableStateOf(false) }
    var queueExpanded by remember { mutableStateOf(false) }
    var sheetKind by remember { mutableStateOf(SheetKind.None) }

    val expandedLayout = keyboardVisible || state.value.isNotEmpty() ||
        keyboardHold || state.editing || fullscreen

    val screenHeight = configuration.screenHeightDp.dp
    val statusBarHeight = with(density) { WindowInsets.statusBars.getTop(density).toDp() }

    // ── 形态进度 ─────────────────────────────────────────────────
    val morph by animateFloatAsState(
        targetValue = if (expandedLayout) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "morph",
    )
    val horizontalInset by animateDpAsState(
        targetValue = when {
            fullscreen -> ChatInputGeometry.FullscreenScreenInset
            expandedLayout -> ChatInputGeometry.ExpandedScreenInset
            else -> ChatInputGeometry.CollapsedScreenInset
        },
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "horizontalInset",
    )
    val bottomInset by animateDpAsState(
        targetValue = when {
            fullscreen -> ChatInputGeometry.FullscreenScreenInset
            keyboardVisible -> ChatInputGeometry.ExpandedScreenInset
            else -> ChatInputGeometry.CollapsedScreenInset
        },
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "bottomInset",
    )

    val cardWidth = (configuration.screenWidthDp.dp - horizontalInset * 2)
        .coerceAtLeast(ChatInputGeometry.ButtonSize)

    // ── 全屏高度（提前算，输入框全屏高度依赖它）───────────────────
    // 卡片底部距屏幕底的距离（IME / 导航栏 + 底部 inset），全屏高度要减掉它，
    // 否则 IME 唤起时卡片顶部会超出状态栏。
    val cardBottomFromScreen = windowBottomInset + bottomInset
    // 全屏：吃满屏幕；抽屉唤起时让出一段高度，键盘唤起时忽略这段让位。
    //
    // 让位高度 = 抽屉实际露出的高度，不是一刀切 256dp：
    // - 编辑中抽屉只露一条标题（EditDrawerReveal ≈ 30-40dp），给 256dp 会把
    //   全屏输入框压掉一大截，上半屏留白；
    // - 普通抽屉（列表）才给 FullscreenDrawerReserve。
    //
    // drawerReserve 跟随 drawerProgress（同一个动画源），保证与抽屉高度同步。
    val drawerRevealFixed = when (displayDrawer) {
        DrawerSource.Editing -> ChatInputGeometry.EditDrawerReveal
        DrawerSource.Quick, DrawerSource.Trigger -> FullscreenDrawerReserve
        DrawerSource.None -> 0.dp
    }
    val drawerReserve = if (fullscreen && !keyboardVisible) {
        drawerRevealFixed * drawerProgress
    } else {
        0.dp
    }
    val fullscreenHeight =
        (fullscreenCardHeight(screenHeight, statusBarHeight, cardBottomFromScreen) - drawerReserve)
            .coerceAtLeast(ChatInputGeometry.CollapsedCardHeight)

    // 四边内边距：收起 ↔ 展开之间连续插值（提前算，输入框全屏高度依赖 top/bottom）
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
    // 输入框实测的自然高度，是卡片高度的唯一输入
    var fieldNaturalHeight by remember { mutableStateOf(ChatInputGeometry.FieldMinHeight) }
    val fieldHeight by rememberContainerHeight(
        target = if (fullscreen) {
            // 全屏时输入框填满卡片，而不是钉死在 FieldMaxHeight。
            // 之前钉死导致输入框只有 FieldMaxHeight（约 82dp），卡片大片空白，
            // 点击空白区域不弹键盘，也没最大化利用空间。
            (fullscreenHeight - fieldTop - fieldBottom)
                .coerceAtLeast(ChatInputGeometry.FieldMinHeight)
        } else {
            fieldNaturalHeight.coerceIn(
                ChatInputGeometry.FieldMinHeight,
                ChatInputGeometry.FieldMaxHeight,
            )
        },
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
    val naturalCardHeight = fieldTop + fieldHeight + fieldBottom
    val cardHeight by rememberContainerHeight(
        target = if (fullscreen) fullscreenHeight else naturalCardHeight,
        durationMillis = if (fullscreen) ChatInputTime.FULLSCREEN else ChatInputTime.CONTAINER,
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
        else -> if (fullscreen) {
            FullscreenDrawerReserve
        } else {
            minOf(availableAboveCard, ChatInputGeometry.DrawerMaxReveal)
        }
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
                    collapsed = fullscreen,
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

            // ── 卡片栈：抽屉 / 卡片 / 按钮 / 全屏按钮 同底对齐 ────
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
                            maxHeight = ChatInputGeometry.FieldMaxHeight,
                            // 全屏时输入框高度跟随 fieldHeight（容器变换），行数放开；
                            // 否则它被 maxHeight=82dp 钳死，全屏了也只有一两行高。
                            fillHeight = if (fullscreen) fieldHeight else null,
                            // 全屏时输入框高度由 fillHeight 决定，量到的是它而非内容自然高度，
                            // 不回写，免得污染非全屏时的 naturalCardHeight。
                            onHeightChange = if (fullscreen) { {} } else {
                                { fieldNaturalHeight = it }
                            },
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
                        modelExpanded = expandedLayout && !fullscreen,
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

                // 图层 4：全屏按钮。独立成层，位置锚定**输入栏卡片**的顶边
                // （不是抽屉卡片的顶边——抽屉展开时它不该跟着上移）。
                // 收起时宽高 0dp，展开时长到正圆。
                val fullscreenReveal by animateFloatAsState(
                    targetValue = if (expandedLayout) 1f else 0f,
                    animationSpec = chatInputTween(ChatInputTime.CONTAINER),
                    label = "fullscreenReveal",
                )
                FullscreenButton(
                    reveal = fullscreenReveal,
                    expanded = fullscreen,
                    onClick = {
                        fullscreen = !fullscreen
                        if (!fullscreen && state.value.isEmpty()) hideKeyboard()
                    },
                    // 底边距 = 卡片高度 − 内边距 − 按钮高度，
                    // 于是按钮顶边正好落在卡片顶边内侧 8dp 处，
                    // 抽屉卡片再高也不会把它推上去
                    modifier = Modifier
                        .align(Alignment.BottomEnd)
                        .padding(
                            end = ChatInputGeometry.CardEdgePadding,
                            bottom = (cardHeight - ChatInputGeometry.CardEdgePadding -
                                ChatInputGeometry.ButtonSize).coerceAtLeast(0.dp),
                        ),
                )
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

/**
 * 全屏按钮。
 *
 * 宽度从 0dp 长到 48dp，按钮本身等比缩放保持正圆；
 * 图标在「进入全屏 / 退出全屏」之间纵向滚动切换。
 */
@Composable
private fun FullscreenButton(
    reveal: Float,
    expanded: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val progress = reveal.coerceIn(0f, 1f)
    if (progress <= 0f) return
    Box(
        modifier = modifier
            .height(ChatInputGeometry.ButtonSize)
            .width(ChatInputGeometry.ButtonSize * progress)
            .clipToBounds(),
        contentAlignment = Alignment.CenterEnd,
    ) {
        Box(
            modifier = Modifier
                .size(ChatInputGeometry.ButtonSize)
                .graphicsLayer {
                    scaleX = progress
                    scaleY = progress
                }
                .clip(RoundedCornerShape(ChatInputGeometry.ButtonOuterRadius))
                .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                .testTag(ChatInputTags.FULLSCREEN)
                .clickable(
                    interactionSource = remember { MutableInteractionSource() },
                    indication = null,
                    onClick = onClick,
                ),
            contentAlignment = Alignment.Center,
        ) {
            ScrollingContent(
                contentKey = expanded,
                modifier = Modifier.size(ChatInputGeometry.ButtonIconSize),
            ) { key ->
                val isFull = key as Boolean
                Icon(
                    imageVector = if (isFull) {
                        Icons.Rounded.CloseFullscreen
                    } else {
                        Icons.Rounded.Fullscreen
                    },
                    contentDescription = stringResource(
                        if (isFull) R.string.chat_input_exit_fullscreen
                        else R.string.chat_input_fullscreen,
                    ),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.size(ChatInputGeometry.ButtonIconSize),
                )
            }
        }
    }
}
