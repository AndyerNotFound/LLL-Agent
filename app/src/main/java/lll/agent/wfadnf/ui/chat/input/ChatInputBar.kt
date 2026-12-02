package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.State
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import lll.agent.wfadnf.R

private val ActionRowHeight = 48.dp
private val ActionRowInset = 4.dp
private val ExpansionHeight = 56.dp

/**
 * 从 L3Hub ChatInput 抽出的自包含输入栏。
 *
 * 保留布局、动效和文本交互；助手、附件、语音、Haze、消息队列及模型业务均由上层负责。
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
    val expandProgress = animateFloatAsState(
        targetValue = if (expanded) 1f else 0f,
        animationSpec = tween(380, easing = ChatInputExpandEasing),
        label = "chatInputExpand",
    )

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
                .padding(horizontal = 8.dp)
                .padding(bottom = 8.dp),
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
                    modifier = Modifier.padding(
                        horizontal = style.inputPadding,
                        vertical = 4.dp,
                    ),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    when (style.layout) {
                        ChatInputLayout.SINGLE -> SingleLineContent(
                            value = value,
                            onValueChange = onValueChange,
                            onSubmit = ::submit,
                            onFocusChange = { fieldFocused = it },
                            expanded = expanded,
                            expandProgress = expandProgress,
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
    expanded: Boolean,
    expandProgress: State<Float>,
    placeholder: String,
    modelName: String?,
    quickMessages: List<QuickMessage>,
    sendOnEnter: Boolean,
    action: PrimaryAction,
    onMoreClick: () -> Unit,
    onModelClick: () -> Unit,
    onLongSend: (() -> Unit)?,
) {
    Box(modifier = Modifier.fillMaxWidth()) {
        ChatInputTextField(
            value = value,
            onValueChange = onValueChange,
            onSubmit = onSubmit,
            sendOnEnter = sendOnEnter,
            onFocusChange = onFocusChange,
            expansion = SingleLineExpansion(
                progress = expandProgress,
                // 收起时文字要夹在左右两组按钮中间，否则会从图标底下穿过去
                collapsedStart = 96.dp,
                collapsedEnd = 52.dp,
                bottom = ExpansionHeight,
            ),
            placeholder = { MorphingPlaceholder(target = placeholder) },
            // 单行布局里右下角是发送键，再叠一个全屏按钮会抢同一块点击区域。
            showFullscreenAction = false,
        )

        Row(
            modifier = Modifier
                .align(Alignment.BottomStart)
                .fillMaxWidth()
                .padding(bottom = ActionRowInset)
                .height(ActionRowHeight),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            MoreButton(onMoreClick)
            QuickMessageButton(quickMessages, value, onValueChange)
            Box(
                modifier = Modifier.weight(1f),
                contentAlignment = Alignment.CenterStart,
            ) {
                ChatInputModelPill(
                    modelName = modelName,
                    visible = expanded,
                    onClick = onModelClick,
                )
            }
            SendButton(
                action = action,
                onClick = onSubmit,
                onLongClick = onLongSend,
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
            .padding(horizontal = 4.dp)
            .height(ActionRowHeight),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        ModelButton(modelName, onModelClick)
        Spacer(Modifier.weight(1f))
        MoreButton(onMoreClick)
        SendButton(
            action = action,
            onClick = onSubmit,
            onLongClick = onLongSend,
        )
    }
}
