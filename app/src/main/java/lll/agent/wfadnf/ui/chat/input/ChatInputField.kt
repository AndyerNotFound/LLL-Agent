package lll.agent.wfadnf.ui.chat.input

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxWidth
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
            // 高度由内容驱动：内容变多时输入框自然长高、推挤卡片，
            // 夹在 min..maxHeight 之间（maxHeight 就是原全屏高度）。
            .heightIn(min = ChatInputGeometry.FieldMinHeight, max = maxHeight)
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
        // 不限行数：内容一直长到 maxHeight 后才转内部滚动。
        // 之前写死 5 行，内容再多也不会推挤输入栏。
        maxLines = Int.MAX_VALUE,
        decorationBox = { innerTextField ->
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(contentPadding),
                contentAlignment = Alignment.CenterStart,
            ) {
                if (value.isEmpty()) {
                    placeholderContent()
                }
                innerTextField()
            }
        },
    )
}
