package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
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
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import lll.agent.wfadnf.R

/** 收起态内容带高度：等于按钮直径，卡片即 8 + 32 + 8 = 48dp。 */
private val CollapsedContentHeight = ChatInputMetrics.ButtonSize

/**
 * 从 L3Hub ChatInput 抽出的自包含输入栏。
 *
 * 几何按 48dp 直径的胶囊设计，内圆角由同心圆推导：
 * 外半径 24dp、边距 8dp，于是内半径 16dp、按钮直径 32dp。
 *
 * 形态有两种：
 * - 收起：单行胶囊，文字夹在左右两组按钮之间，距屏幕边缘与底部各 24dp。
 * - 展开（键盘弹起或有内容）：输入框移到上行、按钮行在下，距屏幕边缘与底部各 8dp。
 *
 * 所有过渡共用同一条曲线（[ChatInputExpandEasing]）与同一个时长
 * （[ChatInputMetrics.MorphMillis]），因此外边距、内边距、按钮行进出是同步的。
 *
 * **输入框在整个生命周期里只被组合一次。** 收起与展开的差异全部通过
 * 内边距和装饰内容表达，绝不切换成两个不同的 Composable 分支——
 * 那样会让 TextField 实例被销毁重建，焦点丢失后键盘立刻收起，形成死循环。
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

    // 形态进度：0 = 收起，1 = 展开。位置与尺寸都从它派生，保证同步过渡。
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
    // 输入框内边距随进度连续插值，而不是瞬间切换
    val fieldInset = ChatInputMetrics.ExpandedFieldInset * morph
    val fieldContentPadding = PaddingValues(
        start = fieldInset,
        end = fieldInset,
        top = fieldInset,
    )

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
            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    // 关键：alignment = BottomCenter。
                    // 默认是 TopStart，卡片长高时顶边钉住、底边向下推，下方内容被顶开重绘；
                    // 贴底对齐后顶边向上生长，按钮行的屏幕位置保持不动。
                    .animateContentSize(
                        animationSpec = tween(
                            durationMillis = ChatInputMetrics.HeightThrottleMillis,
                            easing = ChatInputExpandEasing,
                        ),
                        alignment = Alignment.BottomCenter,
                    ),
                shape = RoundedCornerShape(style.cornerRadius),
                tonalElevation = 0.dp,
                border = BorderStroke(
                    1.dp,
                    MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f),
                ),
                color = containerColor,
            ) {
                Column(
                    modifier = Modifier.padding(style.edgePadding),
                    verticalArrangement = Arrangement.spacedBy(
                        ChatInputMetrics.FieldToActionsGap * morph,
                    ),
                ) {
                    ChatInputTextField(
                        value = value,
                        onValueChange = onValueChange,
                        onSubmit = ::submit,
                        sendOnEnter = style.sendOnEnter,
                        onFocusChange = { fieldFocused = it },
                        contentPadding = fieldContentPadding,
                        placeholder = {
                            MorphingPlaceholder(
                                target = if (expandedLayout) expandedPlaceholder else collapsedPlaceholder,
                            )
                        },
                        // 收起态：两侧按钮画在输入框装饰层里，输入框实例不变。
                        // 用 alpha 随形态进度淡出，避免硬切造成的跳变。
                        leadingContent = if (expandedLayout) {
                            null
                        } else {
                            {
                                Box(modifier = Modifier.alpha(1f - morph)) {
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
                                }
                            }
                        },
                        trailingContent = if (expandedLayout) {
                            null
                        } else {
                            {
                                Box(modifier = Modifier.alpha(1f - morph)) {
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
                        },
                        fullscreenWhenFocused = expandedLayout,
                        showFullscreenAction = expandedLayout,
                        onRequestFullscreen = { fullScreenEditing = true },
                    )

                    // 展开态按钮行：从下方滑入并淡入，与内边距同步
                    AnimatedVisibility(
                        visible = expandedLayout,
                        enter = fadeIn(tween(ChatInputMetrics.MorphMillis)) + slideInVertically(
                            animationSpec = tween(
                                ChatInputMetrics.MorphMillis,
                                easing = ChatInputExpandEasing,
                            ),
                        ) { height -> height / 2 },
                        exit = fadeOut(tween(ChatInputMetrics.MorphMillis)) + slideOutVertically(
                            animationSpec = tween(
                                ChatInputMetrics.MorphMillis,
                                easing = ChatInputExpandEasing,
                            ),
                        ) { height -> height / 2 },
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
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
