package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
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
    val expanded = style.layout == ChatInputLayout.SINGLE &&
        shouldExpandSingleLine(fieldFocused, value)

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
    // 键盘弹起就展开到 8dp，键盘收起就退回 24dp。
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

    // 只动外边距：卡片内部的 8dp 内边距、圆角和同心圆几何都不参与。
    val horizontalInset by animateDpAsState(
        targetValue = if (keyboardVisible) {
            ChatInputMetrics.FocusedScreenInset
        } else {
            ChatInputMetrics.RestingScreenInset
        },
        animationSpec = tween(ChatInputMetrics.FocusTransitionMillis, easing = ChatInputExpandEasing),
        label = "chatInputScreenInset",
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
                .padding(bottom = ChatInputMetrics.EdgePadding),
        ) {
            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .animateContentSize(tween(220)),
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
                    verticalArrangement = Arrangement.spacedBy(style.edgePadding),
                ) {
                    when (style.layout) {
                        ChatInputLayout.SINGLE -> SingleLineContent(
                            value = value,
                            onValueChange = onValueChange,
                            onSubmit = ::submit,
                            onFocusChange = { fieldFocused = it },
                            placeholder = if (expanded) expandedPlaceholder else collapsedPlaceholder,
                            modelName = modelName,
                            quickMessages = quickMessages,
                            sendOnEnter = style.sendOnEnter,
                            action = action,
                            onMoreClick = onMoreClick,
                            onModelClick = onModelClick,
                            onLongSend = longSendAction,
                        )

                        ChatInputLayout.DOUBLE -> DoubleLineContent(
                            value = value,
                            onValueChange = onValueChange,
                            onSubmit = ::submit,
                            onFocusChange = { fieldFocused = it },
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
}

@Composable
private fun SingleLineContent(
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

@Composable
private fun DoubleLineContent(
    value: String,
    onValueChange: (String) -> Unit,
    onSubmit: () -> Unit,
    onFocusChange: (Boolean) -> Unit,
    modelName: String?,
    quickMessages: List<QuickMessage>,
    sendOnEnter: Boolean,
    action: PrimaryAction,
    onMoreClick: () -> Unit,
    onModelClick: () -> Unit,
    onLongSend: (() -> Unit)?,
) {
    ChatInputTextField(
        value = value,
        onValueChange = onValueChange,
        onSubmit = onSubmit,
        sendOnEnter = sendOnEnter,
        onFocusChange = onFocusChange,
        leadingIcon = {
            QuickMessageButton(quickMessages, value, onValueChange)
        },
        fullscreenWhenFocused = true,
    )

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(CollapsedContentHeight),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(ChatInputMetrics.ContentGap),
    ) {
        ModelButton(modelName, onModelClick)
        Spacer(Modifier.weight(1f))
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
