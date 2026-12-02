package lll.agent.wfadnf.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.setValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import lll.agent.wfadnf.R
import lll.agent.wfadnf.ui.chat.input.ChatInputBar

/** 暂时的应用壳：只负责保存输入草稿，Agent 引擎下一步接到 onSend。 */
@Composable
fun AgentHomeScreen() {
    var input by rememberSaveable { mutableStateOf("") }

    Surface(
        modifier = Modifier.fillMaxSize(),
        color = MaterialTheme.colorScheme.background,
    ) {
        Box(modifier = Modifier.fillMaxSize()) {
            Text(
                text = stringResource(R.string.app_name),
                style = MaterialTheme.typography.headlineSmall,
                color = MaterialTheme.colorScheme.onBackground,
                modifier = Modifier
                    .align(Alignment.TopStart)
                    .statusBarsPadding()
                    .padding(20.dp),
            )
            ChatInputBar(
                value = input,
                onValueChange = { input = it },
                onSend = { input = "" },
                modelName = stringResource(R.string.app_name),
                modifier = Modifier.align(Alignment.BottomCenter),
            )
        }
    }
}
