package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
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
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.lerp
import kotlinx.coroutines.delay
import lll.agent.wfadnf.R

/** 收起态内容带高度：等于按钮直径，卡片即 8 + 32 + 8 = 48dp。 */
private val CollapsedContentHeight = ChatInputMetrics.ButtonSize

/**
 * 卡片在两种形态下的目标高度。
 *
 * 收起：8 + 32 + 8 = 48dp。
 * 展开：8（上边距）+ 输入框 + 8（与按钮行间距）+ 4（抬高）+ 32（按钮行）+ 8（下边距）。
 * 输入框高度由内容决定，这里用最小高度估算下界，实际高度由 animateDpAsState 追赶。
 */
private fun cardHeightFor(expanded: Boolean): Dp =
    if (expanded) {
        ChatInputMetrics.EdgePadding * 2 +
            ChatInputMetrics.ButtonSize +
            ChatInputMetrics.FieldToActionsGap +
            ChatInputMetrics.ExpandedFieldLift +
            ChatInputMetrics.ButtonSize
    } else {
        ChatInputMetrics.CardHeight
    }

/**
 * 全屏按钮的独立占位。
 *
 * 占位宽度从 0 展开到 32dp（Container Transform），因此它出现或消失时
 * 不会挤压输入框文字。内部按钮固定 32dp，保持正圆，不被压缩。
 */
@Composable
private fun FullscreenSlot(
    visible: Boolean,
    onClick: () -> Unit,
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
            modifier = Modifier
                .width(width)
                .height(ChatInputMetrics.ButtonSize),
            contentAlignment = Alignment.CenterEnd,
        ) {
            Box(modifier = Modifier.alpha(alpha)) {
                ActionIconButton(
                    onClick = onClick,
                    modifier = Modifier.testTag(ChatInputTags.FULLSCREEN),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Fullscreen,
                        contentDescription = stringResource(R.string.chat_input_fullscreen),
                    )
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
    onMoreClick: () -> Unit = {},
    onModelClick: () -> Unit = {},
    onStop: () -> Unit = {},
    onLongSend: ((String) -> Unit)? = null,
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
    var keyboardVisible by remember { mutableStateOf(false) }
    LaunchedEffect(imeInsets, density) {
        snapshotFlow { imeInsets.getBottom(density) > 0 }
            .collect { visible ->
                keyboardVisible = visible
                // 键盘收起时主动退出焦点，避免收起后仍停在展开态
                if (!visible && fieldFocused) {
                    focusManager.clearFocus()
                }
            }
    }

    // 有内容时不收起，否则文字会被挤回单行胶囊
    val hasContent = value.isNotEmpty()
    val expandedLayout = keyboardVisible || hasContent

    // 全屏编辑器提到输入栏层级：挂在输入框内部会随实例重建而消失
    var fullScreenEditing by remember { mutableStateOf(false) }

    // 卡片层的容器变换进度：0 = 收起胶囊，1 = 展开卡片
    val morph by animateFloatAsState(
        targetValue = if (expandedLayout) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.MorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "chatInputMorph",
    )

    val horizontalInset by animateDpAsState(
        targetValue = if (expandedLayout) {
            ChatInputMetrics.FocusedScreenInset
        } else {
            ChatInputMetrics.RestingScreenInset
        },
        animationSpec = tween(ChatInputMetrics.MorphMillis, easing = ChatInputExpandEasing),
        label = "chatInputScreenInset",
    )
    val bottomInset by animateDpAsState(
        targetValue = if (expandedLayout) {
            ChatInputMetrics.FocusedBottomInset
        } else {
            ChatInputMetrics.RestingBottomInset
        },
        animationSpec = tween(ChatInputMetrics.MorphMillis, easing = ChatInputExpandEasing),
        label = "chatInputBottomInset",
    )

    // 输入框的 View 级变换：收起时让出左右两组按钮的宽度，展开时收回到 8dp。
    // 用 lerp 而不是布尔切换，位置连续变化。
    val buttonBandWidth = ChatInputMetrics.ButtonSize * 2 + ChatInputMetrics.ContentGap
    val fieldHorizontalPadding = lerp(buttonBandWidth, ChatInputMetrics.ExpandedFieldInset, morph)
    val fieldTopPadding = ChatInputMetrics.ExpandedFieldInset * morph
    val fieldContentPadding = PaddingValues(
        start = fieldHorizontalPadding,
        end = fieldHorizontalPadding,
        top = fieldTopPadding,
    )
    // 收起时输入框独占那一行；展开时下方才让出按钮行的高度
    val reservedButtonBand = ChatInputMetrics.ButtonSize * morph
    // 输入框下边缘以按钮行为基准，再抬高 4dp
    val fieldToBandGap = ChatInputMetrics.FieldToActionsGap * morph +
        ChatInputMetrics.ExpandedFieldLift * morph

    // 卡片高度用显式动画驱动，不用 animateContentSize：
    // 后者在测量期会裁切内容，卡片变矮时残留区域看起来像上方多了一块遮挡。
    val cardHeight by animateDpAsState(
        targetValue = cardHeightFor(expandedLayout),
        animationSpec = tween(
            durationMillis = ChatInputMetrics.HeightThrottleMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "chatInputCardHeight",
    )

    // 全屏按钮的时序：卡片完全展开后才出现，收起时先消失。
    // 用一个带延迟的独立状态，避免和卡片形态过渡同时发生而显得拥挤。
    var fullscreenVisible by remember { mutableStateOf(false) }
    LaunchedEffect(expandedLayout) {
        if (expandedLayout) {
            // 等卡片形态过渡跑完
            delay(ChatInputMetrics.MorphMillis.toLong())
            fullscreenVisible = true
        } else {
            // 先收起按钮，再让卡片收
            fullscreenVisible = false
        }
    }

    Surface(
        color = Color.Transparent,
        modifier = modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .then(
                    if (applyWindowInsets) {
                        Modifier.imePadding().navigationBarsPadding()
                    } else {
                        Modifier
                    },
                )
                .padding(horizontal = horizontalInset)
                .padding(bottom = bottomInset),
        ) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    // 贴底：卡片长高时顶边向上生长，按钮行屏幕坐标不动
                    .height(cardHeight),
            ) {
                // ── 图层一：卡片 ──────────────────────────────────────────
                Surface(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(cardHeight),
                    shape = RoundedCornerShape(style.cornerRadius),
                    tonalElevation = 0.dp,
                    border = BorderStroke(
                        1.dp,
                        MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f),
                    ),
                    color = containerColor,
                ) {
                    Column(modifier = Modifier.padding(style.edgePadding)) {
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
                            // 全屏按钮独立占位：它不参与输入框布局，宽度从 0 展开到 16dp，
                            // 因此出现/收起都不会挤压文字，也不会硬切。
                            FullscreenSlot(
                                visible = fullscreenVisible,
                                onClick = { fullScreenEditing = true },
                            )
                        }
                        // 展开时把按钮行的位置预留出来，收起时高度归零
                        if (fieldToBandGap > 0.dp) {
                            Spacer(Modifier.height(fieldToBandGap))
                        }
                        Spacer(Modifier.height(reservedButtonBand))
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
                    ButtonGroup {
                        QuickMessageButton(
                            quickMessages = quickMessages,
                            value = value,
                            onValueChange = onValueChange,
                            grouped = true,
                        )
                        ModelButton(
                            modelName = modelName,
                            onClick = onModelClick,
                            grouped = true,
                        )
                    }
                    ButtonGroup {
                        MoreButton(onClick = onMoreClick, grouped = true)
                        SendButton(
                            action = action,
                            onClick = ::submit,
                            onLongClick = longSendAction,
                            grouped = true,
                        )
                    }
                }
            }
        }
    }

    if (fullScreenEditing) {
        FullScreenEditor(
            value = value,
            onValueChange = onValueChange,
            onDone = { fullScreenEditing = false },
        )
    }
}
