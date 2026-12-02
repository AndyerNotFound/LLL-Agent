package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import lll.agent.wfadnf.R

/** sheet 里的一个选项。图标可自带底色，用于区分不同类别。 */
@Immutable
data class SheetOption(
    val id: String,
    val title: String,
    val subtitle: String,
    val icon: ImageVector,
    val iconTint: Color = Color.Unspecified,
    val iconBackground: Color = Color.Unspecified,
)

/**
 * 一组选项。
 *
 * [title] 为 null 表示这一组不显示分组标题，
 * 组与组之间仍按 12dp 的间距分开。
 */
@Immutable
data class SheetSection(
    val title: String?,
    val options: List<SheetOption>,
)

/**
 * 通用样式 A：底部弹出面板。
 *
 * 几何约定：
 * - 圆角 32dp，四角一致；
 * - 顶部不能高过「状态栏下 128dp」，所以最大高度 = 屏幕高 - 状态栏 - 128dp；
 * - 内部选项沿用输入栏滑出卡片那套几何：左右 8dp、选项间距 4dp、
 *   外大圆内小圆（外侧 16dp、内侧 4dp），点按形变反馈也和按钮一致。
 *
 * 关闭方式只有两种：点外部遮罩、点右上角关闭按钮。
 * 面板本身不响应纵向拖拽，避免误触。
 */
@Composable
internal fun SheetStyleA(
    visible: Boolean,
    sections: List<SheetSection>,
    onDismiss: () -> Unit,
    onSelect: (SheetOption) -> Unit,
    modifier: Modifier = Modifier,
    maxHeight: Dp = Dp.Unspecified,
    style: SheetSpec = SheetStyleA,
    /** 把实际高度回写出去，输入栏据此让位。 */
    onHeightChange: (Dp) -> Unit = {},
    tag: String = ChatInputTags.SHEET,
) {
    val density = LocalDensity.current
    val progress by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.SheetMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "sheetProgress",
    )

    if (progress <= 0f) return

    Box(
        modifier = modifier
            .fillMaxSize()
            // 点外部关闭。用 pointerInput 而不是 clickable：
            // 遮罩本身不该进无障碍焦点，也不该有点按涟漪。
            .pointerInput(Unit) { detectTapGestures { onDismiss() } }
            .background(
                MaterialTheme.colorScheme.scrim.copy(alpha = 0.32f * progress),
            )
            .testTag(ChatInputTags.SHEET_SCRIM),
    ) {
        Surface(
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .fillMaxWidth()
                .then(
                    if (maxHeight == Dp.Unspecified) Modifier else Modifier.heightIn(max = maxHeight),
                )
                .graphicsLayer {
                    // 只做位移，不做缩放：位移更容易和输入栏的节奏对齐
                    translationY = (1f - progress) * size.height
                }
                .onSizeChanged {
                    onHeightChange(with(density) { it.height.toDp() })
                }
                .testTag(tag),
            shape = RoundedCornerShape(style.radius),
            color = MaterialTheme.colorScheme.surfaceContainer,
            tonalElevation = 0.dp,
        ) {
            Column(modifier = Modifier.fillMaxWidth()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(
                            start = style.padding,
                            end = style.padding / 2,
                            top = style.padding / 2,
                        ),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Spacer(Modifier.weight(1f))
                    IconButton(
                        onClick = onDismiss,
                        modifier = Modifier.testTag(ChatInputTags.SHEET_CLOSE),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = stringResource(R.string.sheet_close),
                            tint = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                LazyColumn(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f, fill = false)
                        .clipToBounds(),
                    contentPadding = PaddingValues(
                        start = style.padding,
                        end = style.padding,
                        bottom = style.padding,
                    ),
                    verticalArrangement = Arrangement.spacedBy(style.itemGap),
                ) {
                    sections.forEach { section ->
                        section.title?.let { title ->
                            item {
                                Text(
                                    text = title,
                                    modifier = Modifier.padding(
                                        start = style.itemPadding,
                                        top = style.sectionGap,
                                        bottom = style.sectionTitleGap,
                                    ),
                                    fontSize = style.sectionTitleSize,
                                    fontWeight = FontWeight.Medium,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                        items(
                            count = section.options.size,
                            key = { index -> section.options[index].id },
                        ) { index ->
                            val option = section.options[index]
                            SheetOptionButton(
                                option = option,
                                slot = slotForIndex(index, section.options.size),
                                style = style,
                                onClick = { onSelect(option) },
                                tagIndex = "${section.title.orEmpty()}_$index",
                            )
                        }
                    }
                }
            }
        }
    }
}

/**
 * sheet 里的选项按钮：图标 + 标题 + 副标题。
 *
 * 圆角与点按反馈沿用输入栏滑出卡片那套：外大圆内小圆，
 * 按下时内圆角插值到外圆角，图标同步轻微缩小。
 */
@Composable
private fun SheetOptionButton(
    option: SheetOption,
    slot: ButtonSlot,
    style: SheetSpec,
    onClick: () -> Unit,
    tagIndex: String,
) {
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val cornerProgress by animateFloatAsState(
        targetValue = if (pressed) 1f else 0f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.PressMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "sheetItemCorners",
    )
    val iconScale by animateFloatAsState(
        targetValue = if (pressed) ChatInputMetrics.PressIconScale else 1f,
        animationSpec = tween(
            durationMillis = ChatInputMetrics.PressMorphMillis,
            easing = ChatInputExpandEasing,
        ),
        label = "sheetItemIcon",
    )

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = style.itemMinHeight)
            .testTag(ChatInputTags.sheetItem(tagIndex))
            .clip(segmentShape(slot, cornerProgress))
            .background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .clickable(interactionSource = interactionSource, indication = null, onClick = onClick)
            .padding(
                horizontal = style.itemPadding,
                vertical = style.itemPadding,
            ),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // 图标底色因选项而异，用来区分类别
        Box(
            modifier = Modifier
                .size(style.iconSize)
                .clip(RoundedCornerShape(style.iconRadius))
                .background(
                    if (option.iconBackground == Color.Unspecified) {
                        MaterialTheme.colorScheme.surfaceContainerHighest
                    } else {
                        option.iconBackground
                    },
                )
                .graphicsLayer {
                    scaleX = iconScale
                    scaleY = iconScale
                },
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = option.icon,
                contentDescription = null,
                tint = if (option.iconTint == Color.Unspecified) {
                    MaterialTheme.colorScheme.onSurfaceVariant
                } else {
                    option.iconTint
                },
                modifier = Modifier.size(style.iconGlyphSize),
            )
        }
        Spacer(Modifier.width(style.iconGap))
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = option.title,
                fontSize = ChatInputMetrics.QuickItemTitleSize,
                lineHeight = ChatInputMetrics.QuickItemTitleSize,
                color = MaterialTheme.colorScheme.onSurface,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Spacer(Modifier.height(ChatInputMetrics.QuickItemSubtitleGap))
            Text(
                text = option.subtitle,
                fontSize = ChatInputMetrics.QuickItemSubtitleSize,
                lineHeight = ChatInputMetrics.QuickItemSubtitleSize,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}
