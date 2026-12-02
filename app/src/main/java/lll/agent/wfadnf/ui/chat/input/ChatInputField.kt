package lll.agent.wfadnf.ui.chat.input

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Fullscreen
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.setValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.lerp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import lll.agent.wfadnf.R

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
    fullscreenWhenFocused: Boolean = false,
    showFullscreenAction: Boolean = true,
) {
    var focused by remember { mutableStateOf(false) }
    var fullScreen by remember { mutableStateOf(false) }
    val showFullscreen = showFullscreenAction &&
        (value.isNotEmpty() || (fullscreenWhenFocused && focused))
    val fieldContentPadding = expansion?.let {
        val progress = it.progress.value
        PaddingValues(
            start = lerp(it.collapsedStart, 4.dp, progress),
            end = lerp(it.collapsedEnd, 4.dp, progress),
            bottom = it.bottom * progress,
        )
    } ?: contentPadding

    TextField(
        value = value,
        onValueChange = onValueChange,
        modifier = modifier
            .fillMaxWidth()
            .padding(fieldContentPadding)
            .heightIn(max = 144.dp)
            .testTag(ChatInputTags.FIELD)
            .onFocusChanged {
                focused = it.isFocused
                onFocusChange(it.isFocused)
            },
        enabled = true,
        textStyle = MaterialTheme.typography.bodyLarge,
        placeholder = placeholder ?: {
            Text(
                text = stringResource(R.string.chat_input_placeholder),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        },
        leadingIcon = leadingIcon,
        trailingIcon = if (showFullscreen) {
            {
                IconButton(
                    onClick = { fullScreen = true },
                    modifier = Modifier.testTag(ChatInputTags.FULLSCREEN),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Fullscreen,
                        contentDescription = stringResource(R.string.chat_input_fullscreen),
                    )
                }
            }
        } else {
            null
        },
        isError = false,
        keyboardOptions = KeyboardOptions(
            capitalization = KeyboardCapitalization.Sentences,
            imeAction = if (sendOnEnter) ImeAction.Send else ImeAction.Default,
        ),
        keyboardActions = KeyboardActions(
            onSend = {
                if (sendOnEnter && value.isNotBlank()) onSubmit()
            },
        ),
        singleLine = false,
        minLines = 1,
        maxLines = 5,
        shape = RoundedCornerShape(16.dp),
        colors = inputFieldColors(),
    )

    if (fullScreen) {
        FullScreenEditor(
            value = value,
            onValueChange = onValueChange,
            onDone = { fullScreen = false },
        )
    }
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
private fun FullScreenEditor(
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
                shape = RoundedCornerShape(topStart = 16.dp, topEnd = 16.dp),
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
                        shape = RoundedCornerShape(24.dp),
                        colors = inputFieldColors(),
                    )
                }
            }
        }
    }
}
