package lll.agent.wfadnf.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.FileDownload
import androidx.compose.material.icons.rounded.Memory
import androidx.compose.material.icons.rounded.Psychology
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import lll.agent.wfadnf.R
import lll.agent.wfadnf.ui.chat.input.ChatInputBar
import lll.agent.wfadnf.ui.chat.input.ChatInputCallbacks
import lll.agent.wfadnf.ui.chat.input.ChatInputUiState
import lll.agent.wfadnf.ui.chat.input.ContextWarningSpec
import lll.agent.wfadnf.ui.chat.input.InputAuxEvent
import lll.agent.wfadnf.ui.chat.input.InputAuxState
import lll.agent.wfadnf.ui.chat.input.InputMenuItem
import lll.agent.wfadnf.ui.chat.input.MoreToolsFabSize
import lll.agent.wfadnf.ui.chat.input.MoreToolsFabSpec
import lll.agent.wfadnf.ui.chat.input.QueuedMessage
import lll.agent.wfadnf.ui.chat.input.QuickMessage
import lll.agent.wfadnf.ui.chat.input.SheetOption
import lll.agent.wfadnf.ui.chat.input.SheetSection
import lll.agent.wfadnf.ui.chat.input.editModeBlur

/**
 * 输入栏 Demo。
 *
 * 这个分支只用来调输入栏的布局与动效，不接 Agent Loop。
 * 下面的开关用来模拟运行中、队列、ASR、FAB 尺寸等状态。
 */
@Composable
fun AgentHomeScreen() {
    var input by rememberSaveable { mutableStateOf("") }
    var running by rememberSaveable { mutableStateOf(false) }
    var editing by rememberSaveable { mutableStateOf(false) }
    var lastAction by rememberSaveable { mutableStateOf("") }
    var asrConfigured by rememberSaveable { mutableStateOf(false) }
    var recording by rememberSaveable { mutableStateOf(false) }
    val thinkingLevel = "深度思考"
    var contextUse by rememberSaveable { mutableFloatStateOf(0.82f) }
    var showFab by rememberSaveable { mutableStateOf(true) }
    var fabPreset by rememberSaveable { mutableIntStateOf(0) }
    var queue by remember {
        mutableStateOf(
            listOf(
                QueuedMessage("q1", "下一条：把这段改得更短"),
                QueuedMessage("q2", "再补一个边界情况的测试"),
            ),
        )
    }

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

    val triggerItems = listOf(
        InputMenuItem("src/Main.kt", "入口文件，包含应用启动逻辑"),
        InputMenuItem("ChatInputBar.kt", "输入栏主入口，负责容器变换"),
        InputMenuItem("ChatInputGeometry.kt", "几何常量与推导"),
        InputMenuItem("build.gradle.kts", "模块构建脚本"),
    )

    val modelSheetSections = listOf(
        SheetSection(
            title = "思考强度",
            options = listOf("快速", "标准", "深度思考").mapIndexed { index, name ->
                SheetOption(
                    id = "thinking_$index",
                    title = name,
                    subtitle = when (name) {
                        "快速" -> "不做额外推理，直接回答"
                        "标准" -> "适度推理，平衡速度与质量"
                        else -> "先展开推理过程再给出结论"
                    },
                    icon = Icons.Rounded.Psychology,
                )
            },
        ),
        SheetSection(
            title = "模型",
            options = listOf(
                SheetOption(
                    id = "model_demo",
                    title = "Demo Model",
                    subtitle = "当前选中的模型",
                    icon = Icons.Rounded.Memory,
                ),
            ),
        ),
    )

    val moreSheetSections = listOf(
        SheetSection(
            title = "对话",
            options = listOf(
                SheetOption("clear", "清空对话", "删除当前会话的全部消息", Icons.Rounded.DeleteOutline),
                SheetOption("rename", "重命名会话", "给这段对话换个标题", Icons.Rounded.Edit),
            ),
        ),
        SheetSection(
            title = "助手",
            options = listOf(
                SheetOption("prompt", "系统提示词", "调整助手的角色与行为", Icons.Rounded.Tune),
                SheetOption("export", "导出对话", "保存为 Markdown 或 JSON", Icons.Rounded.FileDownload),
                SheetOption("settings", "设置", "打开完整设置页面", Icons.Rounded.Settings),
            ),
        ),
    )

    val moreToolsItems = listOf(
        InputMenuItem("读取文件", "把当前仓库里的文件加进上下文"),
        InputMenuItem("联网搜索", "让助手先查一下最新的资料"),
        InputMenuItem("执行命令", "在沙箱里跑一条 shell 命令"),
        InputMenuItem("清空上下文", "从头开始这一段对话"),
    )

    Surface(modifier = Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
        Box(modifier = Modifier.fillMaxSize()) {
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .statusBarsPadding()
                    .padding(20.dp)
                    .verticalScroll(rememberScrollState())
                    // 编辑中：聊天区插值变暗并模糊，输入栏本身不受影响
                    .editModeBlur(editing),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Text(
                    text = stringResource(R.string.app_name),
                    style = MaterialTheme.typography.headlineSmall,
                )
                Text(
                    text = "输入栏 Demo · 不含 Agent Loop",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                if (lastAction.isNotEmpty()) {
                    Text(
                        text = lastAction,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Text("模拟运行中", style = MaterialTheme.typography.bodyMedium)
                Switch(checked = running, onCheckedChange = { running = it })
                Text("编辑模式", style = MaterialTheme.typography.bodyMedium)
                Switch(checked = editing, onCheckedChange = { editing = it })
                Text("已配置 ASR（录音按钮可见）", style = MaterialTheme.typography.bodyMedium)
                Switch(
                    checked = asrConfigured,
                    onCheckedChange = {
                        asrConfigured = it
                        if (!it) recording = false
                    },
                )
                Text("录音中：$recording", style = MaterialTheme.typography.bodySmall)
                Text("显示更多工具 FAB", style = MaterialTheme.typography.bodyMedium)
                Switch(checked = showFab, onCheckedChange = { showFab = it })
                Text(
                    text = "FAB 尺寸：${MoreToolsFabSize.entries[fabPreset].name}",
                    style = MaterialTheme.typography.bodyMedium,
                )
                Slider(
                    value = fabPreset.toFloat(),
                    onValueChange = { fabPreset = it.toInt().coerceIn(0, 2) },
                    valueRange = 0f..2f,
                    steps = 1,
                )
                Text(
                    text = "上下文占用：${(contextUse * 100).toInt()}%",
                    style = MaterialTheme.typography.bodyMedium,
                )
                Slider(value = contextUse, onValueChange = { contextUse = it }, valueRange = 0f..1f)
                Text("队列：${queue.size} 条", style = MaterialTheme.typography.bodySmall)
                // 一键回到初始演示状态，方便反复调试同一套动画
                Button(
                    onClick = {
                        input = ""
                        running = false
                        editing = false
                        lastAction = ""
                        asrConfigured = false
                        recording = false
                        contextUse = 0.82f
                        showFab = true
                        fabPreset = 0
                        queue = listOf(
                            QueuedMessage("q1", "下一条：把这段改得更短"),
                            QueuedMessage("q2", "再补一个边界情况的测试"),
                        )
                    },
                ) {
                    Text("重置状态")
                }
            }

            ChatInputBar(
                state = ChatInputUiState(
                    value = input,
                    running = running,
                    recording = recording,
                    asrConfigured = asrConfigured,
                    editing = editing,
                    modelName = "Demo Model",
                    thinkingLabel = thinkingLevel,
                    quickMessages = quickMessages,
                    triggerItems = triggerItems,
                    moreSheetSections = moreSheetSections,
                    modelSheetSections = modelSheetSections,
                    moreToolsItems = moreToolsItems,
                    aux = InputAuxState(
                        warning = ContextWarningSpec(
                            visible = true,
                            progress = contextUse,
                        ),
                        queued = queue,
                        moreTools = MoreToolsFabSpec(
                            visible = showFab,
                            size = MoreToolsFabSize.entries[fabPreset],
                        ),
                    ),
                ),
                callbacks = ChatInputCallbacks(
                    onValueChange = { input = it },
                    onSend = {
                        lastAction = "发送：$it"
                        input = ""
                    },
                    onStop = { lastAction = "中止" },
                    onInterject = {
                        lastAction = "插话：$input"
                        input = ""
                    },
                    onStartRecording = { recording = true },
                    onStopRecording = { recording = false },
                    onEditingChange = { editing = it },
                    onModelClick = { lastAction = "点开模型选择" },
                    onSheetSelect = { lastAction = "面板：${it.title}" },
                    onAuxEvent = { event ->
                        when (event) {
                            is InputAuxEvent.WarningClick -> lastAction = "看上下文占用"
                            is InputAuxEvent.MoreToolsClick -> lastAction = "打开更多工具"
                            is InputAuxEvent.QueueClick -> lastAction = "展开队列"
                            is InputAuxEvent.Dismiss -> lastAction = "点外部关闭"
                            is InputAuxEvent.ToolSelected -> lastAction = "工具：${event.item.title}"
                            is InputAuxEvent.EditQueued -> {
                                input = event.message.content
                                editing = true
                                lastAction = "回填队列消息"
                            }

                            is InputAuxEvent.CancelQueued -> {
                                queue = queue.filterNot { it.id == event.message.id }
                                lastAction = "取消队列消息"
                            }
                        }
                    },
                ),
                modifier = Modifier.align(Alignment.BottomCenter),
            )
        }
    }
}
