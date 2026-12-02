package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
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
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import lll.agent.wfadnf.R

/**
 * 输入栏上方菜单的通用卡片面板。
 *
 * 快捷消息、@ 文件引用、/ 快捷指令都用这一套：一张贴在卡片背后的卡片，
 * 宽度与卡片一致、圆角跟随卡片、底边对齐卡片底边，
 * 展开/收起只用高度裁剪，高度增长发生在顶边。
 *
 * 不收标题，内容从顶部 8dp 直接开始。收起时高度不会小于卡片高度：
 * 此时面板与卡片轮廓完全重合、被整块盖住，否则圆角被压扁后边缘会从卡片圆角处露出来。
 */
@Composable
internal fun InputMenuPanel(
    visible: Boolean,
    items: List<InputMenuItem>,
    cardHeight: Dp,
    availableAboveCard: Dp,
    onSelect: (InputMenuItem, Boolean) -> Unit,
    modifier: Modifier = Modifier,
    tag: String = ChatInputTags.QUICK_PANEL,
) {
    val progress by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.QuickPanelMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "inputMenuProgress",
    )

    if (progress <= 0f) return

    val fullHeight = quickPanelHeight(cardHeight, availableAboveCard)
    // 不短于卡片：保证圆角始终是完整半径，轮廓与卡片一致
    val panelHeight = (fullHeight * progress).coerceAtLeast(cardHeight)

    Surface(
        modifier = modifier
            .fillMaxWidth()
            .height(panelHeight)
            .clip(RoundedCornerShape(ChatInputMetrics.CardRadius))
            .testTag(tag),
        shape = RoundedCornerShape(ChatInputMetrics.CardRadius),
        color = MaterialTheme.colorScheme.surfaceContainer,
    ) {
        Column(modifier = Modifier.fillMaxSize()) {
            // 没有标题：列表从顶部直接开始，滚动区吃满整个面板。
            // 底部留出卡片高度，最后一条才能滚到卡片上方看见。
            LazyColumn(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f)
                    .clipToBounds(),
                contentPadding = PaddingValues(
                    start = ChatInputMetrics.QuickPanelListPadding,
                    end = ChatInputMetrics.QuickPanelListPadding,
                    top = ChatInputMetrics.QuickPanelListPadding,
                    bottom = cardHeight + ChatInputMetrics.QuickPanelListPadding,
                ),
                verticalArrangement = Arrangement.spacedBy(ChatInputMetrics.QuickItemGap),
            ) {
                if (items.isEmpty()) {
                    item {
                        Text(
                            text = stringResource(R.string.quick_messages_empty),
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                itemsIndexed(items) { index, item ->
                    InputMenuItemButton(
                        index = index,
                        item = item,
                        onClick = { onSelect(item, false) },
                        onLongClick = { onSelect(item, true) },
                    )
                }
            }
        }
    }
}

/**
 * 菜单选项按钮：主标题 16sp + 副标题 12sp 两行。
 *
 * 几何全部由规格推导：
 * - 主标题左上角对齐圆角圆心（半径 16dp）后再左上各偏移 2dp，即 14dp；
 * - 副标题在主标题下方 2dp，左边缘相对主标题右移 4dp；
 * - 右边距与下边距都等于主标题距边缘的距离，即 14dp；
 * - 高度 = 14 + 16 + 2 + 12 + 14 = 58dp。
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun InputMenuItemButton(
    index: Int,
    item: InputMenuItem,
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
            text = item.title,
            modifier = Modifier.widthIn(max = quickItemTextMaxWidth()),
            fontSize = ChatInputMetrics.QuickItemTitleSize,
            color = MaterialTheme.colorScheme.onSurface,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        Spacer(Modifier.height(ChatInputMetrics.QuickItemSubtitleGap))
        Text(
            text = item.subtitle,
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
