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
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.FileDownload
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.Icons
import lll.agent.wfadnf.R
import lll.agent.wfadnf.ui.chat.input.ChatInputBar
import lll.agent.wfadnf.ui.chat.input.InputMenuItem
import lll.agent.wfadnf.ui.chat.input.SheetSection
import lll.agent.wfadnf.ui.chat.input.SheetOption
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
    var editingMode by rememberSaveable { mutableStateOf(false) }
    var lastSent by rememberSaveable { mutableStateOf("") }

    // 演示数据：条数与长文案都要够，才能看到滚动区在标题下方被裁掉的效果
    val quickMessages = listOf(
        QuickMessage("总结", "帮我把上面的内容总结成三点。"),
        QuickMessage("翻译", "把这段翻译成英文。"),
        QuickMessage("润色语气", "把这段话改得更正式一些，同时保留原来的意思。"),
        QuickMessage("列待办", "从这段对话里提炼出可以执行的待办事项。"),
        QuickMessage("找风险", "指出这个方案里可能出问题的地方。"),
        QuickMessage("写测试", "为刚才那段逻辑补充单元测试，覆盖边界情况。"),
        QuickMessage("解释代码", "逐行说明这段代码做了什么，以及为什么这么写。"),
        QuickMessage("起名字", "给这个函数起一个更准确的名字，并说明理由。"),
    )

    // @ / 唤起的候选：文件引用与快捷指令混在一起演示
    val demoTriggerItems = listOf(
        InputMenuItem("src/Main.kt", "入口文件，包含应用启动逻辑"),
        InputMenuItem("ChatInputBar.kt", "输入栏主入口，负责容器变换"),
        InputMenuItem("ChatInputModels.kt", "几何常量与纯逻辑函数"),
        InputMenuItem("build.gradle.kts", "模块构建脚本"),
    )

    // 通用样式 A 演示数据：两组带分组标题的选项
    val demoSheetSections = listOf(
        SheetSection(
            title = "对话",
            options = listOf(
                SheetOption(
                    id = "clear",
                    title = "清空对话",
                    subtitle = "删除当前会话的全部消息",
                    icon = Icons.Rounded.DeleteOutline,
                    iconBackground = MaterialTheme.colorScheme.errorContainer,
                    iconTint = MaterialTheme.colorScheme.onErrorContainer,
                ),
                SheetOption(
                    id = "rename",
                    title = "重命名会话",
                    subtitle = "给这段对话换个标题",
                    icon = Icons.Rounded.Edit,
                    iconBackground = MaterialTheme.colorScheme.primaryContainer,
                    iconTint = MaterialTheme.colorScheme.onPrimaryContainer,
                ),
            ),
        ),
        SheetSection(
            title = "助手",
            options = listOf(
                SheetOption(
                    id = "prompt",
                    title = "系统提示词",
                    subtitle = "调整助手的角色与行为",
                    icon = Icons.Rounded.Tune,
                    iconBackground = MaterialTheme.colorScheme.tertiaryContainer,
                    iconTint = MaterialTheme.colorScheme.onTertiaryContainer,
                ),
                SheetOption(
                    id = "export",
                    title = "导出对话",
                    subtitle = "保存为 Markdown 或 JSON",
                    icon = Icons.Rounded.FileDownload,
                ),
                SheetOption(
                    id = "settings",
                    title = "设置",
                    subtitle = "打开完整设置页面",
                    icon = Icons.Rounded.Settings,
                ),
            ),
        ),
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
                Text(
                    text = "编辑模式",
                    style = MaterialTheme.typography.bodyMedium,
                )
                Switch(
                    checked = editingMode,
                    onCheckedChange = { editingMode = it },
                )
            }

            ChatInputBar(
                value = input,
                onValueChange = { input = it },
                onSend = {
                    lastSent = it
                    input = ""
                },
                running = running,
                editingMode = editingMode,
                onEditingModeChange = { editingMode = it },
                modelName = "Demo Model",
                thinkingLabel = "深度思考",
                quickMessages = quickMessages,
                triggerItems = demoTriggerItems,
                sheetSections = demoSheetSections,
                onSheetSelect = { lastSent = "面板：${it.title}" },
                modifier = Modifier.align(Alignment.BottomCenter),
            )
        }
    }
}
