package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.asComposeRenderEffect
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.roundToPx
import lll.agent.wfadnf.R

/**
 * 输入栏抽屉卡片。
 *
 * 图层低于输入栏卡片：两者底边对齐，抽屉先画，卡片后画盖住最下面那一段。
 * 宽度与输入栏卡片完全一致，跟随它的展开/收起一起变宽。
 *
 * 展开方式：整张卡片从卡片背后向上滑出，配合底部遮罩。
 * 遮罩的下边与输入栏卡片底边贴合 —— 否则卡片比抽屉窄时，
 * 遮罩会露出两侧更宽的底色，看起来像多了一条边。
 *
 * 内容区底边距卡片顶边 8dp，滚动区在这个范围内裁切。
 */
@Composable
internal fun ChatInputDrawer(
    /** 展开进度 0..1，由调用方给出，与卡片高度共用同一个动画源。 */
    progress: Float,
    /** 抽屉露出高度，由调用方给出，与 drawerReserve 一致。 */
    reveal: Dp,
    items: List<InputMenuItem>,
    cardWidth: Dp,
    cardHeight: Dp,
    editing: Boolean,
    onDismiss: () -> Unit,
    onSelect: (InputMenuItem) -> Unit,
    modifier: Modifier = Modifier,
) {
    if (progress <= 0f) return

    // 抽屉本体固定全展开高度，用 translationY 滑入滑出：
    // 关闭时向下偏移 reveal（reveal 部分滑进卡片、被外层 Box 裁掉），
    // 打开时滑回原位。占用空间由外层 Box 的动画高度（drawerStackHeight）控制。
    // 这是「滑动」而不是「高度变化」——抽屉自身高度不变，只是位置在滑。
    val slideY = reveal * (1f - progress)

    Surface(
        modifier = modifier
            .width(cardWidth)
            .height(cardHeight + reveal)
            .offset { IntOffset(0, slideY.roundToPx()) }
            .clip(RoundedCornerShape(ChatInputGeometry.CardRadius))
            .testTag(ChatInputTags.DRAWER),
        shape = RoundedCornerShape(ChatInputGeometry.CardRadius),
        color = MaterialTheme.colorScheme.surfaceContainer,
        border = androidx.compose.foundation.BorderStroke(
            ChatInputGeometry.CardStrokeWidth,
            MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f),
        ),
    ) {
        Box(Modifier.fillMaxSize()) {
            if (editing) {
                EditHeader(onClose = onDismiss)
            } else {
                DrawerTabList(
                    items = items,
                    cardWidth = cardWidth,
                    cardHeight = cardHeight,
                    onSelect = onSelect,
                )
            }
        }
    }
}

/**
 * 抽屉里的选项卡列表。
 *
 * 内边距 8dp，选项卡间距 8dp，可滚动部分底边距卡片顶边 8dp：
 * 最后一条能滚到卡片上方完整露出，而不是被卡片吃掉一半。
 */
@Composable
private fun DrawerTabList(
    items: List<InputMenuItem>,
    cardWidth: Dp,
    cardHeight: Dp,
    onSelect: (InputMenuItem) -> Unit,
) {
    LazyColumn(
        modifier = Modifier
            .fillMaxWidth()
            .fillMaxSize()
            .clipToBounds(),
        contentPadding = PaddingValues(
            start = ChatInputGeometry.DrawerPadding,
            end = ChatInputGeometry.DrawerPadding,
            top = ChatInputGeometry.DrawerPadding,
            bottom = cardHeight + ChatInputGeometry.DrawerContentGapToCard,
        ),
        verticalArrangement = Arrangement.spacedBy(ChatInputGeometry.DrawerTabGap),
    ) {
        if (items.isEmpty()) {
            item {
                Text(
                    text = stringResource(R.string.quick_messages_empty),
                    modifier = Modifier.padding(ChatInputGeometry.DrawerPadding),
                    fontSize = ChatInputGeometry.DrawerTabSubtitleSize,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
        itemsIndexed(items) { index, item ->
            // 与浮窗共用同一个选项卡组件，样式不可能漂移
            InputMenuTab(
                item = item,
                cardWidth = cardWidth,
                onClick = { onSelect(item) },
                tag = ChatInputTags.drawerTab(index),
                // 移除渐隐退场+下方补位，进场渐显+腾位
                modifier = Modifier.animateItem(),
            )
        }
    }
}

/**
 * 「编辑中」标题条。
 *
 * 标题左上距 16dp，高 16dp；关闭按钮与标题左右对称（右边 16dp），
 * 点它结束编辑并清空输入框。整条只占 48dp 高。
 */
@Composable
private fun EditHeader(onClose: () -> Unit) {
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .height(ChatInputGeometry.EditDrawerReveal),
    ) {
        Text(
            text = stringResource(R.string.editing_title),
            modifier = Modifier
                .padding(
                    start = ChatInputGeometry.EditHeaderInset,
                    top = ChatInputGeometry.EditHeaderInset,
                )
                .height(ChatInputGeometry.EditHeaderHeight)
                .testTag(ChatInputTags.EDIT_HEADER),
            fontSize = ChatInputGeometry.EditHeaderTitleSize,
            lineHeight = ChatInputGeometry.EditHeaderTitleSize,
            fontWeight = FontWeight.Bold,
            color = MaterialTheme.colorScheme.onSurface,
            maxLines = 1,
        )
        Box(
            modifier = Modifier
                .align(Alignment.TopEnd)
                .padding(
                    end = ChatInputGeometry.EditHeaderInset,
                    top = ChatInputGeometry.EditHeaderInset,
                )
                .size(ChatInputGeometry.EditHeaderHeight)
                .clip(RoundedCornerShape(ChatInputGeometry.ButtonInnerRadius))
                .testTag(ChatInputTags.EDIT_CLOSE)
                .clickable(
                    interactionSource = remember { MutableInteractionSource() },
                    indication = null,
                    onClick = onClose,
                ),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = Icons.Rounded.Close,
                contentDescription = stringResource(R.string.editing_close),
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.size(ChatInputGeometry.EditHeaderHeight),
            )
        }
    }
}

/**
 * 抽屉的底部遮罩。
 *
 * 只在抽屉展开时铺一层：范围从屏幕顶到输入栏卡片底边，
 * 因此遮罩下边与卡片底边严格贴合，卡片两侧更宽的部分不会被遮罩漏出来。
 *
 * 点击遮罩收起抽屉。
 */
@Composable
internal fun DrawerScrim(
    visible: Boolean,
    onDismiss: () -> Unit,
) {
    val alpha by animateFloatAsState(
        targetValue = if (visible) 0.32f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "drawerScrimAlpha",
    )
    if (alpha <= 0f) return
    // 盖满全屏：之前 padding(bottom) 留出了卡片区域，导致抽屉打开时
    // 输入栏卡片底部到屏幕底那一段没变暗，和编辑中遮罩（fillMaxSize）不一致。
    // 卡片在 scrim 上层，即使 scrim 盖满，卡片依然亮。
    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(MaterialTheme.colorScheme.scrim.copy(alpha = alpha))
            .testTag(ChatInputTags.DRAWER_SCRIM)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = onDismiss,
            ),
    )
}

/**
 * 「编辑中」时压在其他区域上的遮罩。
 *
 * 只负责变暗与拦截事件。**模糊不在这里**：给遮罩自身加 renderEffect
 * 只会模糊遮罩自己的绘制内容（一层纯色），看不到底下的聊天区。
 * 真正的模糊由 [editModeBlur] 施加在聊天区上。
 *
 * 低版本（API < 31）没有 RenderEffect，[editModeBlur] 会退化成纯变暗，
 * 这里相应把变暗比例提到 48%，补偿没有模糊损失的层次。
 */
@Composable
internal fun EditModeShield(
    visible: Boolean,
    modifier: Modifier = Modifier,
) {
    val progress by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "editShield",
    )
    if (progress <= 0f) return
    val supportsBlur = android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.S
    val scrimAlpha = (if (supportsBlur) 0.32f else 0.48f) * progress
    Box(
        modifier = modifier
            .fillMaxSize()
            .background(MaterialTheme.colorScheme.scrim.copy(alpha = scrimAlpha))
            .testTag(ChatInputTags.EDIT_SHIELD)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = {},
            ),
    )
}

/**
 * 把聊天区按「编辑中」状态模糊。
 *
 * 用法：聊天内容自己的根节点加上这个修饰符，传入输入栏的 editing 状态。
 *
 * ```
 * Column(Modifier.editModeBlur(editing)) { ...消息列表... }
 * ```
 *
 * 模糊必须落在**被模糊的那块内容**上，不能落在盖住它的遮罩上：
 * 给遮罩自身加 renderEffect 只会模糊遮罩自己那层纯色，看不到底下。
 *
 * API < 31 没有 RenderEffect，退化为不处理（遮罩会多压暗一档补偿）。
 */
@Composable
fun Modifier.editModeBlur(active: Boolean): Modifier {
    if (android.os.Build.VERSION.SDK_INT < android.os.Build.VERSION_CODES.S) return this
    val progress by animateFloatAsState(
        targetValue = if (active) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "editModeBlur",
    )
    return this.blurChat(progress)
}

/**
 * 真正施加模糊的那一段。
 *
 * 单独抽出来并标上 [androidx.annotation.RequiresApi]，是为了让 lint 的
 * NewApi 检查能落到具体调用点上；调用方 [editModeBlur] 已经在 API < 31 提前返回。
 */
@androidx.annotation.RequiresApi(android.os.Build.VERSION_CODES.S)
private fun Modifier.blurChat(progress: Float): Modifier = this.graphicsLayer {
    renderEffect = if (progress > 0.01f) {
        android.graphics.RenderEffect.createBlurEffect(
            12f * progress,
            12f * progress,
            android.graphics.Shader.TileMode.CLAMP,
        ).asComposeRenderEffect()
    } else {
        null
    }
}
