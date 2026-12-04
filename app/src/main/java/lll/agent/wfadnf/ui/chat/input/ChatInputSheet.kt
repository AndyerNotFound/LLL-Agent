package lll.agent.wfadnf.ui.chat.input

import androidx.compose.animation.core.animateFloatAsState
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
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.material3.ripple
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.launch
import lll.agent.wfadnf.R

/**
 * Sheet 容器形状：上 28dp、下 0dp。
 *
 * 对齐官方 `SheetBottomTokens.DockedContainerShape`（= `ShapeKeyTokens.CornerExtraLargeTop`
 * = `RoundedCornerShape(28.dp, 28.dp, 0.dp, 0.dp)`，见 material3
 * `tokens/SheetBottomTokens.kt:28` 与 `tokens/ShapeTokens.kt:31`）。
 * 之前是四角同半径 32dp，底角圆着贴屏幕边缘，看起来像一张浮起来的卡片，
 * 而不是从底部推上来的面板。
 */
private val SheetShape = RoundedCornerShape(
    topStart = 28.dp,
    topEnd = 28.dp,
    bottomStart = 0.dp,
    bottomEnd = 0.dp,
)

/**
 * 通用样式 A：底部弹出面板。
 *
 * 用官方 [ModalBottomSheet] 承担全部「面板行为」：进退场动画、返回键、scrim、
 * 焦点与无障碍遍历。这里只负责内容排版。
 *
 * 顶部不画官方拖拽把手，下拉关闭的手势也一并关掉（见 [ModalBottomSheet] 调用处的
 * `dragHandle` / `sheetGesturesEnabled`）。
 *
 * 为什么必须换掉手写版：旧实现把「是否显示」交给调用点的一个 `if`，
 * 而 `sheetKind == None` 时选项列表恒为空 → 整个 composable 直接离开组合，
 * 内部那套 `animateFloatAsState` 的滑出永远走不到，选完一项面板硬切消失。
 * [ModalBottomSheet] 的退场由它自己的 `sheetState.hide()` 驱动，动画期间
 * composable 仍在组合里，所以退场是真的会播的。
 *
 * 关闭有三条路，全部收敛到 [onDismiss]：点 scrim、返回键、右上角关闭按钮。
 * 向下拖拽已关掉（`sheetGesturesEnabled = false`），手指下拉不会带走面板。
 * 选中一项时先 `hide()` 再回调 [onSelect]，让面板滑下去的同时把选择交出去。
 *
 * 调用约定（很重要）：**不要再用 `if (sections.isNotEmpty())` 包住本 composable**。
 * 请用 `if (sheetKind != SheetKind.None)` 之类的「打开意图」做条件，
 * 且只在 [onDismiss] / [onSelect] 里把意图置为 None —— 这两个回调都是在退场动画
 * 播完之后才触发的，动画才不会被掐断。
 *
 * 另一个后果：本 composable 的生命周期等于「一次打开」。内部的防重复回调闸
 * 依赖这一点，所以不要把它常驻在组合里、靠 `sheetState.show()` 反复打开
 * （那样闸会一直卡在「已关闭」，第二次之后 onSelect 不再触发）。
 *
 * @param sections 分组选项。空列表只会显示一条空白面板，调用方应先判断再决定是否打开。
 * @param maxHeight 选项区最大高度，必填。旧版默认 [Dp.Unspecified] 等于「不限高」，
 *   KDoc 里那句「屏幕高 − 状态栏 − 128dp」在默认值下静默失效，是个坑；
 *   现在不给默认值，编译器替你把关。它约束的是**内容列**（关闭行 + 列表），
 *   面板顶边就是内容列顶边 —— 官方拖拽把手已移除，不再有额外占高，
 *   调用方不必再为它扣掉任何高度。调用方若确实要「不限高」，请显式传 [Dp.Unspecified]，
 *   让这个决定留在调用点上、看得见。
 * @param style 只影响内容排版（内边距、行距、图标尺寸、分组标题字号）。
 *   圆角已统一走 [SheetShape]，样式之间不再有形状差异。
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SheetStyleA(
    sections: List<SheetSection>,
    maxHeight: Dp,
    onDismiss: () -> Unit,
    onSelect: (SheetOption) -> Unit,
    modifier: Modifier = Modifier,
    style: SheetSpec = SheetStyleA,
) {
    val scope = rememberCoroutineScope()
    // skipPartiallyExpanded：面板内容是「几个选项」，半展（peek）没有意义，
    // 直接两档 Hidden / Expanded。
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    // 退场动画约 300ms，这段时间面板还在屏幕上、选项还能点。
    // 没有这道闸，连点两个选项会各触发一次 hide()，两次都在动画结束后
    // 判定「已不可见」，于是 onSelect 被调用两次 —— 第二次会把第一次的
    // 选择覆盖掉。这里只放行第一次。
    // 用 AtomicBoolean 而不是 MutableState：它只在回调里读写、不参与组合，
    // 状态化会白白给这个 composable 挂一个可观察读。
    // 闸的生命周期就是「这一次打开」：按下面的调用约定，关闭时调用方会把本
    // composable 移出组合，下次打开是全新的 remember，闸自然归零。
    val settled = remember { AtomicBoolean(false) }

    // 官方推荐模式：先播退场，再通知外部「关掉」。
    // 直接回调会把 composable 从组合里摘掉，动画当场断在半路。
    // 注意 onDismissRequest 不要走这里：ModalBottomSheet 调它之前已经播完退场
    // （内部 settleToDismiss 先 hide 再回调），再 hide 一次是多余的。
    val hideThen: (() -> Unit) -> Unit = { after ->
        scope.launch { sheetState.hide() }.invokeOnCompletion {
            // hide 被打断（比如又 show 了）也会走到这里，那时 isVisible 仍为 true，
            // 不该再通知外部关闭。
            if (!sheetState.isVisible && settled.compareAndSet(false, true)) {
                after()
            }
        }
    }

    ModalBottomSheet(
        // 点 scrim / 返回键走这条路：官方已经播完退场才回调，不用再 hide 一次。
        // 但仍然要过 settled 闸：退场动画期间再按返回键会二次回调，
        // 而此刻 onSelect 可能已经交出去了 —— 一次关闭只该通知一次。
        onDismissRequest = { if (settled.compareAndSet(false, true)) onDismiss() },
        modifier = modifier.testTag(ChatInputTags.SHEET),
        sheetState = sheetState,
        // 默认 640dp 上限会让平板上的面板缩成居中的一块；
        // 旧实现是 fillMaxWidth，这里传 Unspecified 保持整宽。
        sheetMaxWidth = Dp.Unspecified,
        // 顶部不画官方拖拽把手：dragHandle 传 null 即不渲染
        //（这个可空签名从 material3 1.3.1 起就是这样，不是新 API）。
        dragHandle = null,
        // 把手去掉后，官方仍会保留整块面板的下拉拖拽：手指按住面板往下拖，
        // 面板照样能被拖走。「去把手」和「禁拖动」必须一起做，只做前者等于没做。
        // sheetGesturesEnabled 是 material3 1.4.0 才引入的参数（1.3.1 没有），
        // 这也是本次把 compose-bom 升到 2025.09.01 的原因。
        // 它只关掉拖拽手势，不影响 scrim / 返回键 / 关闭按钮：
        // 那三条都走 onDismissRequest，与本参数无关。
        sheetGesturesEnabled = false,
        shape = SheetShape,
        // 对齐 SheetBottomTokens.DockedContainerColor = SurfaceContainerLow
        containerColor = MaterialTheme.colorScheme.surfaceContainerLow,
        // scrim 用官方默认值（scrim 色 @ ScrimTokens.ContainerOpacity 0.32f），
        // 与 ChatInputScrim 里手写遮罩的 0.32f 是同一个基准。
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                // 高度上限落在内容列上：Column 会把剩余空间作为约束传给子项，
                // LazyColumn 只摆能放下的行、自身高度取实际内容高，
                // 所以总高 = 关闭行 + min(内容, 剩余)，与旧实现
                // 「Surface.heightIn(max) 包住关闭行 + 列表」等价。
                // 不用 weight(1f, fill = false)：Column 若拿到无界约束（调用方传
                // Dp.Unspecified），weight 的目标空间会退化成 0，列表直接被压成 0 高。
                .heightIn(max = maxHeight),
        ) {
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
                    onClick = { hideThen(onDismiss) },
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
                modifier = Modifier.fillMaxWidth(),
                contentPadding = PaddingValues(
                    start = style.padding,
                    end = style.padding,
                    bottom = style.padding,
                ),
                verticalArrangement = Arrangement.spacedBy(style.itemGap),
            ) {
                sections.forEachIndexed { sectionIndex, section ->
                    section.title?.let { title ->
                        // 标题 key 用 Int 下标，选项 key 用 String id：
                        // 类型不同，天然不可能撞。之前用 "标题_下标" 拼字符串，
                        // 同名分组会撞 key 直接崩，而且每次重组都重新拼一遍。
                        item(key = sectionIndex) {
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
                    // key 用 option.id：选项在组内重排 / 增删时不会错位复用。
                    // 注意 id 必须全局唯一（跨分组也不能重复），否则 LazyColumn 抛
                    // IllegalArgumentException: Key was already used。
                    itemsIndexed(
                        items = section.options,
                        key = { _, option -> option.id },
                    ) { index, option ->
                        SheetOptionButton(
                            option = option,
                            slot = slotForIndex(index, section.options.size),
                            style = style,
                            onClick = { hideThen { onSelect(option) } },
                        )
                    }
                }
            }
        }
    }
}

/**
 * Sheet 里的一行：图标 + 标题 + 副标题。
 *
 * 圆角与点按反馈沿用输入栏那套：外大圆内小圆，按下时内圆角插值到外圆角，
 * 图标同步轻微缩小。state layer 用官方 ripple（`indication = ripple(color = onSurfaceVariant)`），
 * 与抽屉 / 浮窗那两份选项列保持一致 —— 之前这里是 `indication = null`，
 * 按下去只有形变没有水波，比抽屉那份弱一档。
 */
@Composable
private fun SheetOptionButton(
    option: SheetOption,
    slot: ButtonSlot,
    style: SheetSpec,
    onClick: () -> Unit,
) {
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val cornerProgress by animateFloatAsState(
        targetValue = if (pressed) 1f else 0f,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "sheetItemCorners",
    )
    val iconScale by animateFloatAsState(
        targetValue = if (pressed) ChatInputGeometry.PressIconScale else 1f,
        animationSpec = chatInputTween(ChatInputTime.MORPH),
        label = "sheetItemIcon",
    )

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = style.itemMinHeight)
            // tag 用 option.id：旧版是 "标题_下标"，每次重组都拼一遍字符串，
            // 两个同名分组还会撞 tag。
            .testTag(ChatInputTags.sheetItem(option.id))
            .clip(segmentShape(slot.outerStart(), slot.outerEnd(), cornerProgress))
            .background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .clickable(
                interactionSource = interactionSource,
                indication = ripple(color = MaterialTheme.colorScheme.onSurfaceVariant),
                onClick = onClick,
            )
            .padding(horizontal = style.itemPadding, vertical = style.itemPadding),
        verticalAlignment = Alignment.CenterVertically,
    ) {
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
            // heightIn(min = …) 而不是 height(…)：后者把 sp 文字框死在 fontScale = 1 的行高，
            // 系统字号放大后文字会被裁掉。行高走 M3 字阶对应的 *LineHeight。
            Text(
                text = option.title,
                modifier = Modifier.heightIn(min = ChatInputGeometry.DrawerTabTitleHeight),
                fontSize = ChatInputGeometry.DrawerTabTitleSize,
                lineHeight = ChatInputGeometry.DrawerTabTitleLineHeight,
                color = MaterialTheme.colorScheme.onSurface,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Spacer(Modifier.height(ChatInputGeometry.DrawerTabSubtitleGap))
            Text(
                text = option.subtitle,
                modifier = Modifier.heightIn(min = ChatInputGeometry.DrawerTabSubtitleHeight),
                fontSize = ChatInputGeometry.DrawerTabSubtitleSize,
                lineHeight = ChatInputGeometry.DrawerTabSubtitleLineHeight,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}
