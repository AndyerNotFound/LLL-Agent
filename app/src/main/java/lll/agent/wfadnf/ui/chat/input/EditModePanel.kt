package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.Dp
import lll.agent.wfadnf.R

/**
 * 编辑模式面板。
 *
 * 与快捷消息面板同款样式：宽度与卡片一致、圆角跟随卡片、
 * 底边对齐卡片底边，因此卡片会盖住最下面那一段。
 *
 * 左侧标题「编辑中」，右侧与标题左右对称的位置放一枚无背景图标按钮，
 * 点它结束编辑并清空输入框。
 */
@Composable
internal fun EditModePanel(
    visible: Boolean,
    cardHeight: Dp,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val progress by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.QuickPanelMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "editPanelProgress",
    )

    if (progress <= 0f) return

    // 露在卡片上方的高度 + 被卡片盖住的那一段。
    // 收起时不短于卡片高度，圆角保持完整半径，轮廓与卡片重合，不会露出边角。
    val fullHeight = ChatInputMetrics.EditPanelVisibleHeight + cardHeight
    val panelHeight = (fullHeight * progress).coerceAtLeast(cardHeight)

    // 标题只有 16dp 高，按钮 32dp，两者垂直居中后需要向上探出 8dp
    val closeTopInset = ChatInputMetrics.QuickPanelTitleInset -
        (ChatInputMetrics.EditPanelCloseSize - ChatInputMetrics.QuickPanelTitleHeight) / 2

    Surface(
        modifier = modifier
            .fillMaxWidth()
            .height(panelHeight)
            // 圆角裁剪而不是矩形硬裁：收起时轮廓始终与卡片一致，不会露出直角边
            .clip(RoundedCornerShape(ChatInputMetrics.CardRadius))
            .testTag(ChatInputTags.EDIT_PANEL),
        shape = RoundedCornerShape(ChatInputMetrics.CardRadius),
        color = MaterialTheme.colorScheme.surfaceContainer,
    ) {
        Box(modifier = Modifier.fillMaxWidth()) {
            // 标题：与快捷消息面板同一定位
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
                    text = stringResource(R.string.editing_title),
                    fontSize = ChatInputMetrics.QuickPanelTitleSize,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }

            // 右侧按钮：与标题左右对称，无背景，只保留点击区
            Box(
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .padding(
                        end = ChatInputMetrics.QuickPanelTitleInset,
                        top = closeTopInset,
                    )
                    .size(ChatInputMetrics.EditPanelCloseSize)
                    .clip(RoundedCornerShape(ChatInputMetrics.ButtonRadius))
                    .testTag(ChatInputTags.EDIT_CLOSE)
                    .clickable(onClick = onClose),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = Icons.Rounded.Close,
                    contentDescription = stringResource(R.string.editing_close),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.size(ChatInputMetrics.IconSize),
                )
            }
        }
    }
}
