package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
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
import androidx.compose.ui.unit.dp
import lll.agent.wfadnf.R

/**
 * 快捷消息卡片面板。
 *
 * 它不是浮窗，而是贴在输入栏卡片背后的一个图层：
 * - 底边与输入栏卡片底边对齐，因此卡片会盖住最下面那一段；
 * - 宽度与输入框一致，圆角跟随输入栏卡片；
 * - 展开/收起用「高度裁剪 + 向上移动」，效果接近 bottom sheet。
 *
 * [expanded] 为 false 时高度收敛到 0dp，整块内容被裁掉，也不再接收点击。
 */
@Composable
internal fun QuickMessagePanel(
    expanded: Boolean,
    quickMessages: List<QuickMessage>,
    cardHeight: Dp,
    horizontalInset: Dp,
    bottomInset: Dp,
    onSelect: (QuickMessage, Boolean) -> Unit,
    modifier: Modifier = Modifier,
) {
    // 面板完整高度 = 卡片上方 256dp + 被卡片盖住的那一段
    val fullHeight = quickPanelHeight(cardHeight)
    val panelHeight by animateDpAsState(
        targetValue = if (expanded) fullHeight else 0.dp,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.QuickPanelMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "quickPanelHeight",
    )

    // 收起时整块下移自身高度，看起来是缩回卡片背后
    val lift by animateDpAsState(
        targetValue = if (expanded) 0.dp else fullHeight,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.QuickPanelMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "quickPanelLift",
    )

    if (panelHeight <= 0.dp) return

    Surface(
        modifier = modifier
            .padding(horizontal = horizontalInset)
            .padding(bottom = bottomInset)
            .offset(y = lift)
            .fillMaxWidth()
            .height(panelHeight)
            // 裁剪：高度变化时内容不会溢出到卡片外面
            .clipToBounds()
            .testTag(ChatInputTags.QUICK_PANEL),
        shape = RoundedCornerShape(ChatInputMetrics.CardRadius),
        color = MaterialTheme.colorScheme.surfaceContainer,
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            // 标题：左上角落在卡片圆角的圆心上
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
                    style = MaterialTheme.typography.labelMedium,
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
                        quickMessage = quickMessage,
                        onClick = { onSelect(quickMessage, false) },
                        onLongClick = { onSelect(quickMessage, true) },
                    )
                }
            }
        }
    }
}

/**
 * 快捷选项按钮：主标题 + 副标题。
 *
 * 高度固定 24dp，圆角按同心圆推导后再被高度收敛，
 * 避免半径超过一半被裁成半圆。
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun QuickMessageItem(
    index: Int,
    quickMessage: QuickMessage,
    onClick: () -> Unit,
    onLongClick: () -> Unit,
) {
    val shape = RoundedCornerShape(quickItemRadius())
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(ChatInputMetrics.QuickItemHeight)
            .testTag(ChatInputTags.quickItem(index))
            .clip(shape)
            .background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .combinedClickable(onClick = onClick, onLongClick = onLongClick),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 8.dp),
            verticalArrangement = Arrangement.Center,
        ) {
            Text(
                text = quickMessage.title,
                style = MaterialTheme.typography.labelMedium,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = quickMessage.content,
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}
