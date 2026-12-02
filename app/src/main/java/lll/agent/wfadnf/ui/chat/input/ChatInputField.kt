package lll.agent.wfadnf.ui.chat.input

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Fullscreen
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.lerp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import lll.agent.wfadnf.R

/** 输入文字的排版：16sp / 24sp 行高，落在 32dp 的内容带里居中。 */
@Composable
internal fun inputTextStyle(): TextStyle = LocalTextStyle.current.copy(
    fontSize = 16.sp,
    lineHeight = 24.sp,
)

/**
 * 输入框本体。
 *
 * 用 [BasicTextField] 而不是 Material 的 TextField：后者自带 56dp 的最小高度和内部
 * 装饰留白，会把这个胶囊顶开。这里所有尺寸都由调用方给定。
 *
 * 全屏编辑器不在这里渲染：清空文字会让输入栏从展开态切回收起态，
 * 输入框实例被销毁，挂在它内部的全屏对话框会跟着消失。
 * 因此这里只负责发出请求，由 [ChatInputBar] 持有并渲染对话框。
 *
 * 重要：调用方必须保证这个 Composable 在收起/展开之间是同一个实例。
 * 一旦换成不同的分支，TextField 会被销毁重建，焦点丢失，键盘立刻收起。
 */
@Composable
internal fun ChatInputTextField(
    value: String,
    onValueChange: (String) -> Unit,
    onSubmit: () -> Unit,
    sendOnEnter: Boolean,
    onFocusChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
    contentPadding: PaddingValues = PaddingValues(0.dp),
    expansion: SingleLineExpansion? = null,
    placeholder: (@Composable () -> Unit)? = null,
    leadingIcon: (@Composable () -> Unit)? = null,
    trailingIcon: (@Composable () -> Unit)? = null,
    /** 收起态画在输入框左侧的按钮组；与输入框同处一个实例，不会导致焦点丢失。 */
    leadingContent: (@Composable () -> Unit)? = null,
    /** 收起态画在输入框右侧的按钮组。 */
    trailingContent: (@Composable () -> Unit)? = null,
    fullscreenWhenFocused: Boolean = false,
    showFullscreenAction: Boolean = true,
    onRequestFullscreen: () -> Unit = {},
) {
    var focused by remember { mutableStateOf(false) }
    val showFullscreen = showFullscreenAction &&
        (value.isNotEmpty() || (fullscreenWhenFocused && focused))
    val fieldContentPadding = expansion?.let {
        val progress = it.progress.value
        PaddingValues(
            start = lerp(it.collapsedStart, 0.dp, progress),
            end = lerp(it.collapsedEnd, 0.dp, progress),
            bottom = it.bottom * progress,
        )
    } ?: contentPadding
    val textStyle = inputTextStyle()
    val placeholderContent: @Composable () -> Unit = placeholder ?: {
        Text(
            text = stringResource(R.string.chat_input_placeholder),
            style = textStyle,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 1,
        )
    }

    BasicTextField(
        value = value,
        onValueChange = onValueChange,
        modifier = modifier
            .fillMaxWidth()
            .padding(fieldContentPadding)
            .heightIn(max = ChatInputMetrics.FieldMaxHeight)
            .testTag(ChatInputTags.FIELD)
            .onFocusChanged {
                focused = it.isFocused
                onFocusChange(it.isFocused)
            },
        textStyle = textStyle.copy(color = MaterialTheme.colorScheme.onSurface),
        cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
        keyboardOptions = KeyboardOptions(
            capitalization = KeyboardCapitalization.Sentences,
            imeAction = if (sendOnEnter) ImeAction.Send else ImeAction.Default,
        ),
        keyboardActions = KeyboardActions(
            onSend = {
                if (sendOnEnter && value.isNotBlank()) onSubmit()
            },
        ),
        minLines = 1,
        maxLines = 6,
        decorationBox = { innerTextField ->
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (leadingContent != null) {
                    leadingContent()
                    Spacer(Modifier.width(ChatInputMetrics.ContentGap))
                }
                if (leadingIcon != null) {
                    leadingIcon()
                    Spacer(Modifier.width(ChatInputMetrics.ContentGap))
                }
                Box(modifier = Modifier.weight(1f)) {
                    if (value.isEmpty()) {
                        placeholderContent()
                    }
                    innerTextField()
                }
                if (trailingContent != null) {
                    Spacer(Modifier.width(ChatInputMetrics.ContentGap))
                    trailingContent()
                }
                if (trailingIcon != null) {
                    Spacer(Modifier.width(ChatInputMetrics.ContentGap))
                    trailingIcon()
                }
                if (showFullscreen) {
                    Spacer(Modifier.width(ChatInputMetrics.ContentGap))
                    // 用 32dp 的图标按钮，而不是 Material 的 IconButton：
                    // 后者强制 48dp 触控尺寸，会把整行撑高，胶囊就变不回去了。
                    ActionIconButton(
                        onClick = onRequestFullscreen,
                        modifier = Modifier.testTag(ChatInputTags.FULLSCREEN),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Fullscreen,
                            contentDescription = stringResource(R.string.chat_input_fullscreen),
                        )
                    }
                }
            }
        },
    )
}

@Composable
private fun inputFieldColors() = TextFieldDefaults.colors(
    focusedIndicatorColor = Color.Transparent,
    unfocusedIndicatorColor = Color.Transparent,
    disabledIndicatorColor = Color.Transparent,
    focusedContainerColor = Color.Transparent,
    unfocusedContainerColor = Color.Transparent,
    disabledContainerColor = Color.Transparent,
)

@Composable
internal fun FullScreenEditor(
    value: String,
    onValueChange: (String) -> Unit,
    onDone: () -> Unit,
) {
    Dialog(
        onDismissRequest = onDone,
        properties = DialogProperties(
            usePlatformDefaultWidth = false,
            decorFitsSystemWindows = false,
        ),
    ) {
        Box(
            modifier = Modifier
                .fillMaxSize()
                .safeDrawingPadding()
                .imePadding(),
            contentAlignment = Alignment.BottomCenter,
        ) {
            Surface(
                modifier = Modifier
                    .widthIn(max = 800.dp)
                    .fillMaxWidth()
                    .fillMaxHeight(0.9f),
                shape = RoundedCornerShape(
                    topStart = ChatInputMetrics.CardRadius,
                    topEnd = ChatInputMetrics.CardRadius,
                ),
            ) {
                Column(
                    modifier = Modifier
                        .padding(8.dp)
                        .fillMaxSize(),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.End,
                    ) {
                        TextButton(
                            onClick = onDone,
                            modifier = Modifier.testTag(ChatInputTags.FULLSCREEN_DONE),
                        ) {
                            Text(stringResource(R.string.chat_page_save))
                        }
                    }
                    TextField(
                        value = value,
                        onValueChange = onValueChange,
                        modifier = Modifier
                            .fillMaxSize()
                            .testTag(ChatInputTags.FULLSCREEN_EDITOR),
                        placeholder = {
                            Text(stringResource(R.string.chat_input_placeholder))
                        },
                        keyboardOptions = KeyboardOptions(
                            capitalization = KeyboardCapitalization.Sentences,
                        ),
                        minLines = 1,
                        maxLines = Int.MAX_VALUE,
                        shape = RoundedCornerShape(ChatInputMetrics.CardRadius),
                        colors = inputFieldColors(),
                    )
                }
            }
        }
    }
}
