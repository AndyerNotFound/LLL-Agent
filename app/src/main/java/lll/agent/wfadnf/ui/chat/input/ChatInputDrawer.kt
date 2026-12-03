package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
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
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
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
    visible: Boolean,
    items: List<InputMenuItem>,
    cardWidth: Dp,
    cardHeight: Dp,
    availableAboveCard: Dp,
    editing: Boolean,
    onDismiss: () -> Unit,
    onSelect: (InputMenuItem) -> Unit,
    modifier: Modifier = Modifier,
) {
    val progress by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "drawerProgress",
    )

    if (progress <= 0f) return

    // 编辑中只露一条标题：16 + 16 + 16 = 48dp
    val reveal = if (editing) {
        ChatInputGeometry.EditDrawerReveal
    } else {
        minOf(availableAboveCard, ChatInputGeometry.DrawerMaxReveal)
    }
    val fullHeight = reveal + cardHeight
    // 不短于卡片：保证圆角始终是完整半径，轮廓与卡片重合，不会露出直角
    val drawerHeight = (fullHeight * progress).coerceAtLeast(cardHeight)

    Surface(
        modifier = modifier
            .width(cardWidth)
            .height(drawerHeight)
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
            DrawerTab(
                item = item,
                cardWidth = cardWidth,
                onClick = { onSelect(item) },
                tag = ChatInputTags.drawerTab(index),
            )
        }
    }
}

/**
 * 一枚选项卡。
 *
 * 几何全部由抽屉推导：
 * - 高度 16 + 16 + 4 + 12 + 16 = 64dp；
 * - 圆角与抽屉同心：32 − 8 = 24dp；
 * - 有图标时图标 24dp 无背景，左边距与上边距各 16dp，主标题距图标右边 8dp；
 * - 无图标时主标题直接落在 16dp 内边距上；
 * - 主副标题共用一条右边界（按钮右边缘再左移 16dp），超出省略；
 * - 副标题左边缘与主标题左边铅垂线对齐。
 */
@Composable
private fun DrawerTab(
    item: InputMenuItem,
    cardWidth: Dp,
    onClick: () -> Unit,
    tag: String,
) {
    val hasIcon = item.icon != null
    val textMaxWidth = drawerTabTextMaxWidth(cardWidth, hasIcon)

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(ChatInputGeometry.DrawerTabHeight)
            .testTag(tag)
            .clip(RoundedCornerShape(ChatInputGeometry.DrawerTabRadius))
            .background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .clickable(onClick = onClick)
            .padding(
                start = ChatInputGeometry.DrawerTabTitleTop,
                top = ChatInputGeometry.DrawerTabTitleTop,
                end = ChatInputGeometry.DrawerTabTextEndInset,
                bottom = ChatInputGeometry.DrawerTabTitleTop,
            ),
        verticalAlignment = Alignment.Top,
    ) {
        if (hasIcon) {
            Box(
                modifier = Modifier
                    .size(ChatInputGeometry.DrawerTabIconSize),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = item.icon!!,
                    contentDescription = null,
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.size(ChatInputGeometry.DrawerTabIconSize),
                )
            }
            Spacer(Modifier.width(ChatInputGeometry.DrawerTabIconGap))
        }
        Column(modifier = Modifier.widthIn(max = textMaxWidth)) {
            Text(
                text = item.title,
                modifier = Modifier.height(ChatInputGeometry.DrawerTabTitleHeight),
                fontSize = ChatInputGeometry.DrawerTabTitleSize,
                lineHeight = ChatInputGeometry.DrawerTabTitleSize,
                fontWeight = FontWeight.Bold,
                color = MaterialTheme.colorScheme.onSurface,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Spacer(Modifier.height(ChatInputGeometry.DrawerTabSubtitleGap))
            Text(
                text = item.subtitle,
                modifier = Modifier.height(ChatInputGeometry.DrawerTabSubtitleHeight),
                fontSize = ChatInputGeometry.DrawerTabSubtitleSize,
                lineHeight = ChatInputGeometry.DrawerTabSubtitleSize,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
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
    bottomInset: Dp,
    onDismiss: () -> Unit,
) {
    val alpha by animateFloatAsState(
        targetValue = if (visible) 0.32f else 0f,
        animationSpec = chatInputTween(ChatInputTime.CONTAINER),
        label = "drawerScrimAlpha",
    )
    if (alpha <= 0f) return
    Box(
        modifier = Modifier
            .fillMaxSize()
            .padding(bottom = bottomInset)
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
