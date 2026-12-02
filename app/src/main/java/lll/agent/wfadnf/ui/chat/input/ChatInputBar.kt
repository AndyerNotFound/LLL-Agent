package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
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
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import lll.agent.wfadnf.R

/** 收起态内容带高度：卡片 48dp 减去上下各 8dp 边距，等于按钮直径。 */
private val CollapsedContentHeight = ChatInputMetrics.ButtonSize

/**
 * 从 L3Hub ChatInput 抽出的自包含输入栏。
 *
 * 几何按 48dp 直径的胶囊设计，内圆角由同心圆推导：
 * 外半径 24dp、边距 8dp，于是内半径 16dp、按钮直径 32dp。
 * 单行收起态即 8 + 32 + 8 = 48dp，按钮正好填满内容带，也正好是推荐触控尺寸。
 * [onSend] 收到原始文本，是否清空、排队或提交给引擎由调用方决定。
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

    // 容器变换的判据是输入法是否唤起，而不是焦点本身：
    // 键盘弹起就展开成双行、贴到 8dp；键盘收起就退回单行胶囊、离底 24dp。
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

    // 有内容时不收起：即使键盘临时收起，也保持双行展开，否则文字会被挤回单行胶囊
    val hasContent = value.isNotEmpty()
    val expandedLayout = keyboardVisible || hasContent

    // 全屏编辑器的开关提到这里：清空文字会让输入栏切回收起态、输入框实例被销毁，
    // 若对话框挂在输入框内部就会跟着消失。放在输入栏层级，编辑过程才稳定。
    var fullScreenEditing by remember { mutableStateOf(false) }

    val horizontalInset by animateDpAsState(
        targetValue = if (expandedLayout) {
            ChatInputMetrics.FocusedScreenInset
        } else {
            ChatInputMetrics.RestingScreenInset
        },
        animationSpec = tween(ChatInputMetrics.FocusTransitionMillis, easing = ChatInputExpandEasing),
        label = "chatInputScreenInset",
    )
    // 键盘收起时由这里给出 24dp；键盘弹起时 imePadding 已把卡片顶到键盘上方，
    // 此时只需要 8dp 的贴边间距。
    val bottomInset by animateDpAsState(
        targetValue = if (expandedLayout) {
            ChatInputMetrics.FocusedBottomInset
        } else {
            ChatInputMetrics.RestingBottomInset
        },
        animationSpec = tween(ChatInputMetrics.FocusTransitionMillis, easing = ChatInputExpandEasing),
        label = "chatInputBottomInset",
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
                    // 高度跟随输入内容，节流 128ms：打字时行数频繁变化，
                    // 直接跟随会逐帧抖动，用短动画吸收成连续长高。
                    .animateContentSize(
                        animationSpec = tween(
                            durationMillis = ChatInputMetrics.HeightThrottleMillis,
                            easing = ChatInputExpandEasing,
                        ),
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
                        if (expandedLayout) {
                            ChatInputMetrics.FieldToActionsGap
                        } else {
                            style.edgePadding
                        },
                    ),
                ) {
                    if (expandedLayout) {
                        // 聚焦态：输入框移到上行，下方是按钮行
                        ExpandedContent(
                            value = value,
                            onValueChange = onValueChange,
                            onSubmit = ::submit,
                            onFocusChange = { fieldFocused = it },
                            placeholder = expandedPlaceholder,
                            modelName = modelName,
                            quickMessages = quickMessages,
                            sendOnEnter = style.sendOnEnter,
                            action = action,
                            onMoreClick = onMoreClick,
                            onModelClick = onModelClick,
                            onLongSend = longSendAction,
                            onRequestFullscreen = { fullScreenEditing = true },
                        )
                    } else {
                        // 收起态：单行胶囊，文字夹在左右两组按钮之间
                        CollapsedContent(
                            value = value,
                            onValueChange = onValueChange,
                            onSubmit = ::submit,
                            onFocusChange = { fieldFocused = it },
                            placeholder = collapsedPlaceholder,
                            modelName = modelName,
                            quickMessages = quickMessages,
                            sendOnEnter = style.sendOnEnter,
                            action = action,
                            onMoreClick = onMoreClick,
                            onModelClick = onModelClick,
                            onLongSend = longSendAction,
                        )
                    }
                }
            }
        }
    }

    // 对话框挂在输入栏层级，不随收起/展开切换而销毁
    if (fullScreenEditing) {
        FullScreenEditor(
            value = value,
            onValueChange = onValueChange,
            onDone = { fullScreenEditing = false },
        )
    }
}

/** 收起态：单行胶囊，文字夹在左右两组按钮之间。 */
@Composable
private fun CollapsedContent(
    value: String,
    onValueChange: (String) -> Unit,
    onSubmit: () -> Unit,
    onFocusChange: (Boolean) -> Unit,
    placeholder: String,
    modelName: String?,
    quickMessages: List<QuickMessage>,
    sendOnEnter: Boolean,
    action: PrimaryAction,
    onMoreClick: () -> Unit,
    onModelClick: () -> Unit,
    onLongSend: (() -> Unit)?,
) {
    // 文字与两组按钮同处一行，文字用权重占中间：无论收起还是折行展开，
    // 按钮与卡片边缘的距离都不会变。行高至少 32dp（等于按钮直径），
    // 折行时向下长高而不是被裁掉。
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = CollapsedContentHeight),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        // 快捷消息 + 模型间距 0dp（小于 2dp），并成一组共用 Standard 背景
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

        ChatInputTextField(
            value = value,
            onValueChange = onValueChange,
            onSubmit = onSubmit,
            sendOnEnter = sendOnEnter,
            onFocusChange = onFocusChange,
            modifier = Modifier
                .weight(1f)
                .padding(horizontal = ChatInputMetrics.ContentGap),
            placeholder = { MorphingPlaceholder(target = placeholder) },
            // 单行布局里右下角是发送键，再叠一个全屏按钮会抢同一块点击区域。
            showFullscreenAction = false,
        )

        // 更多 + 发送同样间距 0dp，并成第二组
        ButtonGroup {
            MoreButton(onClick = onMoreClick, grouped = true)
            SendButton(
                action = action,
                onClick = onSubmit,
                onLongClick = onLongSend,
                grouped = true,
            )
        }
    }
}

/**
 * 展开态：输入框移到上行，按钮行在下。
 *
 * 输入框上边距距卡片边缘 8dp（由外层 padding 给出），
 * 下边距距按钮行顶部 8dp（由外层 spacedBy 给出），高度随内容变化，最高 128dp。
 */
@Composable
private fun ExpandedContent(
    value: String,
    onValueChange: (String) -> Unit,
    onSubmit: () -> Unit,
    onFocusChange: (Boolean) -> Unit,
    placeholder: String,
    modelName: String?,
    quickMessages: List<QuickMessage>,
    sendOnEnter: Boolean,
    action: PrimaryAction,
    onMoreClick: () -> Unit,
    onModelClick: () -> Unit,
    onLongSend: (() -> Unit)?,
    onRequestFullscreen: () -> Unit,
) {
    ChatInputTextField(
        value = value,
        onValueChange = onValueChange,
        onSubmit = onSubmit,
        sendOnEnter = sendOnEnter,
        onFocusChange = onFocusChange,
        placeholder = { MorphingPlaceholder(target = placeholder) },
        fullscreenWhenFocused = true,
        onRequestFullscreen = onRequestFullscreen,
    )

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(CollapsedContentHeight),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        // 快捷消息 + 模型并成一组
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
        // 更多 + 发送并成第二组
        ButtonGroup {
            MoreButton(onClick = onMoreClick, grouped = true)
            SendButton(
                action = action,
                onClick = onSubmit,
                onLongClick = onLongSend,
                grouped = true,
            )
        }
    }
}
