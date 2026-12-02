package lll.agent.wfadnf.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import lll.agent.wfadnf.R
import lll.agent.wfadnf.ui.chat.input.ChatInputBar
import lll.agent.wfadnf.ui.chat.input.QuickMessage

/**
 * 输入栏 Demo。
 *
 * 这个分支只用来调输入栏的布局与动效，不接 Agent Loop。
 * 开关用来模拟「运行中」，方便检查发送态与停止态。
 */
@Composable
fun AgentHomeScreen() {
    var input by rememberSaveable { mutableStateOf("") }
    var running by rememberSaveable { mutableStateOf(false) }
    var lastSent by rememberSaveable { mutableStateOf("") }

    val quickMessages = listOf(
        QuickMessage("总结", "帮我把上面的内容总结成三点。"),
        QuickMessage("翻译", "把这段翻译成英文。"),
    )

    Surface(
        modifier = Modifier.fillMaxSize(),
        color = MaterialTheme.colorScheme.background,
    ) {
        Box(modifier = Modifier.fillMaxSize()) {
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .statusBarsPadding()
                    .padding(20.dp)
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Text(
                    text = stringResource(R.string.app_name),
                    style = MaterialTheme.typography.headlineSmall,
                    color = MaterialTheme.colorScheme.onBackground,
                )
                Text(
                    text = "输入栏 Demo · 不含 Agent Loop",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Text(
                    text = "多行输入时卡片向上生长；键盘弹起时展开为双行并贴近边缘。",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Text(
                    text = "模拟运行中",
                    style = MaterialTheme.typography.bodyMedium,
                )
                Switch(
                    checked = running,
                    onCheckedChange = { running = it },
                )
                if (lastSent.isNotEmpty()) {
                    Text(
                        text = "上次发送：$lastSent",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }

            ChatInputBar(
                value = input,
                onValueChange = { input = it },
                onSend = {
                    lastSent = it
                    input = ""
                },
                running = running,
                modelName = "Demo Model",
                quickMessages = quickMessages,
                modifier = Modifier.align(Alignment.BottomCenter),
            )
        }
    }
}
