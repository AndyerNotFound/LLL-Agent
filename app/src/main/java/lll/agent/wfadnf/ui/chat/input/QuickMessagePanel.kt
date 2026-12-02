package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateFloatAsState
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
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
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
    val cardHeightPx = with(LocalDensity.current) { cardHeight.roundToPx() }

    // 宽度与输入框对齐：卡片内边距 + 展开态输入框内边距 + 侧边留白
    val sideInset = ChatInputMetrics.EdgePadding +
        ChatInputMetrics.ExpandedFieldInset +
        ChatInputMetrics.FieldSideInset

    Surface(
        modifier = modifier
            .fillMaxWidth()
            // 先让出左右边距，再限制高度，最后裁剪；顺序错了宽度会被吃掉
            .padding(horizontal = sideInset)
            .height(panelHeight)
            .clipToBounds()
            .testTag(ChatInputTags.QUICK_PANEL)
            // 关键：上报 0 高度，让面板浮在卡片上方而不改变输入栏布局；
            // 底边对齐卡片底边，于是多出来的部分全部长在卡片之上。
            .layout { measurable, constraints ->
                val placeable = measurable.measure(
                    constraints.copy(minHeight = 0, maxHeight = Constraints.Infinity),
                )
                layout(placeable.width, 0) {
                    placeable.place(0, cardHeightPx - placeable.height)
                }
            },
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
