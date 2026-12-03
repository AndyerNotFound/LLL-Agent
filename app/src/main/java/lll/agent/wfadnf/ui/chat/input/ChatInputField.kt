package lll.agent.wfadnf.ui.chat.input

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import lll.agent.wfadnf.R

/** 输入文字的排版：16sp / 24sp 行高。 */
@Composable
internal fun inputTextStyle(): TextStyle = TextStyle(
    fontSize = ChatInputGeometry.FieldTextSize,
    lineHeight = ChatInputGeometry.FieldLineHeight,
)

/**
 * 输入框本体。
 *
 * 用 [BasicTextField] 而不是 Material 的 TextField：后者自带 56dp 最小高度
 * 和内部装饰留白，会把卡片顶开。
 *
 * 尺寸与位置的变化（收起 → 展开 → 全屏）全部由调用方通过外层修饰符施加，
 * 这里只负责文字与光标。因此它在三种形态之间是**同一个实例**，
 * 焦点不会丢，键盘也不会因为重组而收起。
 *
 * [onHeightChange] 把实测高度回写出去，卡片高度据此推导。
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
    maxHeight: Dp = ChatInputGeometry.FieldMaxHeight,
    /** 全屏时给这个值：输入框高度被撑到它（跟随容器的容器变换），行数也放开。
     *  非全屏为 null，输入框高度由内容决定（min..maxHeight）。 */
    fillHeight: Dp? = null,
    onHeightChange: (Dp) -> Unit = {},
    placeholder: (@Composable () -> Unit)? = null,
) {
    val textStyle = inputTextStyle()
    val placeholderContent: @Composable () -> Unit = placeholder ?: {
        Text(
            text = stringResource(R.string.chat_input_placeholder),
            style = textStyle,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 1,
        )
    }

    val density = LocalDensity.current
    BasicTextField(
        value = value,
        onValueChange = onValueChange,
        modifier = modifier
            .fillMaxWidth()
            // 全屏：高度撑满 fillHeight，内容超出时在内滚动；
            // 非全屏：高度由内容决定，夹在 min..maxHeight 之间。
            .then(
                if (fillHeight != null) {
                    Modifier.height(fillHeight)
                } else {
                    Modifier.heightIn(min = ChatInputGeometry.FieldMinHeight, max = maxHeight)
                },
            )
            // 量到的是自然高度（外层已用 unbounded 放开约束），
            // 它只作为卡片高度的输入，不反过来约束自己
            .onSizeChanged { onHeightChange(with(density) { it.height.toDp() }) }
            .testTag(ChatInputTags.FIELD)
            .onFocusChanged { onFocusChange(it.isFocused) },
        textStyle = textStyle.copy(color = MaterialTheme.colorScheme.onSurface),
        cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
        keyboardOptions = KeyboardOptions(
            capitalization = KeyboardCapitalization.Sentences,
            imeAction = if (sendOnEnter) ImeAction.Send else ImeAction.Default,
        ),
        keyboardActions = KeyboardActions(
            onSend = { if (sendOnEnter && value.isNotBlank()) onSubmit() },
        ),
        minLines = 1,
        maxLines = if (fillHeight != null) Int.MAX_VALUE else 5,
        decorationBox = { innerTextField ->
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(contentPadding),
                // 全屏时内容从顶部开始向下延展（M3 全屏文本框的样子），
                // 不再垂直居中（那样全屏时占位符和光标悬在屏幕中间）。
                contentAlignment = if (fillHeight != null) {
                    Alignment.TopStart
                } else {
                    Alignment.CenterStart
                },
            ) {
                if (value.isEmpty()) {
                    placeholderContent()
                }
                innerTextField()
            }
        },
    )
}
