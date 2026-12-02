package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import lll.agent.wfadnf.R

/**
 * 快捷消息卡片面板。
 *
 * 它不是浮窗，而是贴在输入栏卡片背后的一个图层：
 * - 底边与输入栏卡片底边对齐，卡片盖住最下面那一段，露出高度正好 256dp；
 * - 宽度与输入框一致，圆角跟随输入栏卡片；
 * - 展开/收起用「高度裁剪 + 位移」，效果接近 bottom sheet。
 *
 * 面板向上延伸，但**不参与输入栏的尺寸测量**：它向父级上报 0 高度，
 * 否则会把输入栏撑高、把卡片挤到屏幕上方。
 */
@Composable
internal fun QuickMessagePanel(
    expanded: Boolean,
    quickMessages: List<QuickMessage>,
    cardHeight: Dp,
    onSelect: (QuickMessage, Boolean) -> Unit,
    modifier: Modifier = Modifier,
) {
    val progress by animateFloatAsState(
        targetValue = if (expanded) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.QuickPanelMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "quickPanelProgress",
    )

    if (progress <= 0f) return

    // 完整高度 = 卡片上方 256dp + 被卡片盖住的那一段
    val fullHeight = quickPanelHeight(cardHeight)
    val panelHeight = fullHeight * progress

    Surface(
        modifier = modifier
            .fillMaxWidth()
            // 与输入栏卡片等宽：不再让出侧边距
            .height(panelHeight)
            .clipToBounds()
            .testTag(ChatInputTags.QUICK_PANEL),
        shape = RoundedCornerShape(ChatInputMetrics.CardRadius),
        color = MaterialTheme.colorScheme.surfaceContainer,
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            // 标题：左上角先对齐卡片圆角圆心，再向左上各偏移 2dp
            Box(
                modifier = Modifier
                    .padding(
                        start = ChatInputMetrics.QuickPanelTitleInset,
                        top = ChatInputMetrics.QuickPanelTitleInset,
                    )
                    .height(ChatInputMetrics.QuickPanelTitleHeight),
                contentAlignment = Alignment.CenterStart,
            ) {
                Text(
                    text = "快捷消息",
                    fontSize = ChatInputMetrics.QuickPanelTitleSize,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }

            // 滚动区从标题下方 8dp 开始，超出部分滚动
            LazyColumn(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(
                        start = ChatInputMetrics.QuickPanelListPadding,
                        end = ChatInputMetrics.QuickPanelListPadding,
                        top = ChatInputMetrics.QuickPanelTitleGap,
                    ),
                verticalArrangement = Arrangement.spacedBy(ChatInputMetrics.QuickItemGap),
            ) {
                if (quickMessages.isEmpty()) {
                    item {
                        Text(
                            text = stringResource(R.string.quick_messages_empty),
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                itemsIndexed(quickMessages) { index, quickMessage ->
                    QuickMessageItem(
                        index = index,
                        title = quickMessage.title,
                        subtitle = quickMessage.content,
                        onClick = { onSelect(quickMessage, false) },
                        onLongClick = { onSelect(quickMessage, true) },
                    )
                }
            }
        }
    }
}

/**
 * 快捷选项按钮：主标题 16sp + 副标题 12sp 两行。
 *
 * 几何全部由规格推导：
 * - 主标题左上角对齐圆角圆心（半径 16dp）后再左上各偏移 2dp，即 14dp；
 * - 副标题在主标题下方 2dp，左边缘相对主标题右移 4dp；
 * - 右边距与下边距都等于主标题距边缘的距离，即 14dp；
 * - 高度 = 14 + 16 + 2 + 12 + 14 = 58dp。
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun QuickMessageItem(
    index: Int,
    title: String,
    subtitle: String,
    onClick: () -> Unit,
    onLongClick: () -> Unit,
) {
    val shape = RoundedCornerShape(quickItemRadius())
    val inset = ChatInputMetrics.QuickItemTitleInset
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .height(ChatInputMetrics.QuickItemHeight)
            .testTag(ChatInputTags.quickItem(index))
            .clip(shape)
            .background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .combinedClickable(onClick = onClick, onLongClick = onLongClick)
            .padding(
                start = inset,
                top = inset,
                end = inset,
                bottom = inset,
            ),
        verticalArrangement = Arrangement.Top,
    ) {
        Text(
            text = title,
            modifier = Modifier.widthIn(max = quickItemTextMaxWidth()),
            fontSize = ChatInputMetrics.QuickItemTitleSize,
            color = MaterialTheme.colorScheme.onSurface,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        Spacer(Modifier.height(ChatInputMetrics.QuickItemSubtitleGap))
        Text(
            text = subtitle,
            modifier = Modifier
                .padding(start = ChatInputMetrics.QuickItemSubtitleIndent)
                .widthIn(max = quickItemSubtitleMaxWidth()),
            fontSize = ChatInputMetrics.QuickItemSubtitleSize,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}
