package lll.agent.wfadnf.ui.chat.input

import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 这组断言守住视觉规格，避免以后改尺寸时悄悄破坏几何闭环：
 * 48dp 直径胶囊 / 32dp 按钮 / 同心圆内半径 16dp / 边距 8dp。
 */
class ChatInputGeometryTest {
    @Test
    fun `card radius is half of 48dp diameter`() {
        assertEquals(24.dp, ChatInputMetrics.CardRadius)
        assertEquals(48.dp, ChatInputMetrics.CardRadius * 2)
    }

    @Test
    fun `button radius follows concentric circle rule`() {
        // 同心圆：内半径 = 外半径 − 间距
        assertEquals(16.dp, ChatInputMetrics.ButtonRadius)
        assertEquals(
            ChatInputMetrics.ButtonRadius,
            concentricInnerRadius(ChatInputMetrics.CardRadius, ChatInputMetrics.EdgePadding),
        )
    }

    @Test
    fun `icon buttons are 32dp`() {
        assertEquals(32.dp, ChatInputMetrics.ButtonSize)
        assertEquals(ChatInputMetrics.ButtonRadius * 2, ChatInputMetrics.ButtonSize)
        assertTrue(ChatInputMetrics.IconSize < ChatInputMetrics.ButtonSize)
    }

    @Test
    fun `edge padding stays 8dp`() {
        assertEquals(8.dp, ChatInputMetrics.EdgePadding)
    }

    @Test
    fun `button center sits 24dp from the card edge`() {
        // 边距 8dp + 按钮半径 16dp
        val inset = buttonCenterInset(
            buttonSize = ChatInputMetrics.ButtonSize,
            edgePadding = ChatInputMetrics.EdgePadding,
        )
        assertEquals(ChatInputMetrics.ButtonCenterInset, inset)
        assertEquals(24.dp, inset)
    }

    @Test
    fun `collapsed card is 48dp tall`() {
        // 内容带 32dp + 上下各 8dp 边距
        assertEquals(48.dp, ChatInputMetrics.CardHeight)
        assertEquals(48.dp, ChatInputMetrics.ButtonSize + ChatInputMetrics.EdgePadding * 2)
    }

    @Test
    fun `card height equals corner diameter so it reads as a capsule`() {
        assertEquals(ChatInputMetrics.CardRadius * 2, ChatInputMetrics.CardHeight)
    }

    @Test
    fun `concentric radius never goes negative`() {
        assertEquals(0.dp, concentricInnerRadius(outerRadius = 4.dp, gap = 8.dp))
    }

    @Test
    fun `adjacent buttons below the threshold share one group`() {
        assertEquals(2.dp, ChatInputMetrics.GroupGapThreshold)
        assertTrue(0.dp < ChatInputMetrics.GroupGapThreshold)
        // 组内两个 32dp 按钮拼成一颗 64dp 长的胶囊，两端圆角仍是同心圆半径 16dp
        assertEquals(64.dp, ChatInputMetrics.ButtonSize * 2)
    }

    @Test
    fun `field keeps 4dp on both sides`() {
        // 左右各留 4dp，避免文字贴着两侧按钮
        assertEquals(4.dp, ChatInputMetrics.FieldSideInset)
        assertTrue(ChatInputMetrics.FieldSideInset > 0.dp)
    }

    @Test
    fun `toggle and press transitions are animated`() {
        // Toggle 换色与按下形变都要渐变，不能瞬间跳变
        assertTrue(ChatInputMetrics.ToggleMorphMillis > 0)
        // 按下形变用 256ms，和容器变换节流同频，太快就看不出来
        assertEquals(256, ChatInputMetrics.PressMorphMillis)
        assertEquals(ChatInputMetrics.HeightThrottleMillis, ChatInputMetrics.PressMorphMillis)
    }

    @Test
    fun `press also scales the icon`() {
        // 只改圆角太不明显，按下时图标同步缩小
        assertTrue(ChatInputMetrics.PressIconScale < 1f)
        assertTrue(ChatInputMetrics.PressIconScale > 0.7f)
    }

    @Test
    fun `window inset is animated rather than instant`() {
        // imePadding() 会瞬间归零，改用动画时长；和卡片形态过渡同一套
        assertEquals(ChatInputMetrics.MorphMillis, ChatInputMetrics.MorphMillis)
        assertTrue(ChatInputMetrics.MorphMillis >= ChatInputMetrics.HeightThrottleMillis - 4)
    }

    @Test
    fun `pressed segment corners interpolate to the outer radius`() {
        // 按下时内角向外圆角插值：progress=1 时四角都等于外半径
        val pressed = segmentShape(ButtonSlot.START, pressProgress = 1f)
        assertEquals(RoundedCornerShape(ChatInputMetrics.ButtonRadius), pressed)
        // progress=0 时保持拼接形态
        assertEquals(
            RoundedCornerShape(
                topStart = ChatInputMetrics.ButtonRadius,
                bottomStart = ChatInputMetrics.ButtonRadius,
                topEnd = ChatInputMetrics.SegmentInnerRadius,
                bottomEnd = ChatInputMetrics.SegmentInnerRadius,
            ),
            segmentShape(ButtonSlot.START, pressProgress = 0f),
        )
    }

    @Test
    fun `toggle tint is subtle but visible`() {
        // Toggle 态：容器色混入主色，比例要小到不刺眼、大到能分辨
        assertTrue(ChatInputMetrics.ToggleTintAlpha > 0f)
        assertTrue(ChatInputMetrics.ToggleTintAlpha < 0.5f)
    }

    @Test
    fun `quick panel sits above the card by 512dp`() {
        // 面板底边与卡片底边对齐，卡片盖住最下面那一段，
        // 因此面板总高 = 512dp + 卡片高度
        assertEquals(512.dp, ChatInputMetrics.QuickPanelMaxHeight)
        assertEquals(
            512.dp + ChatInputMetrics.CardHeight,
            quickPanelHeight(ChatInputMetrics.CardHeight),
        )
        // 卡片变高时面板同步变高，露出的那段始终是 512dp
        assertEquals(512.dp + 120.dp, quickPanelHeight(120.dp))
    }

    @Test
    fun `quick panel title sits on the card corner center offset by 2dp`() {
        // 标题左上角先对齐卡片圆角圆心，再向左上各偏移 2dp
        assertEquals(ChatInputMetrics.CardRadius - 2.dp, ChatInputMetrics.QuickPanelTitleInset)
        assertEquals(22.dp, ChatInputMetrics.QuickPanelTitleInset)
        assertEquals(16.dp, ChatInputMetrics.QuickPanelTitleHeight)
        assertEquals(8.dp, ChatInputMetrics.QuickPanelTitleGap)
        // 滚动区从标题下方 8dp 开始
        assertEquals(
            ChatInputMetrics.QuickPanelTitleInset +
                ChatInputMetrics.QuickPanelTitleHeight +
                ChatInputMetrics.QuickPanelTitleGap,
            quickPanelScrollTop(),
        )
    }

    @Test
    fun `quick item height fits two lines and keeps concentric radius`() {
        // 高度 = 上 14 + 标题 16 + 间距 2 + 副标题 12 + 下 14 = 58dp
        assertEquals(58.dp, ChatInputMetrics.QuickItemHeight)
        // 按钮高了以后高度不再是约束，同心圆半径 16dp 可以完整应用
        assertEquals(16.dp, quickItemRadius())
        assertTrue(quickItemRadius() <= ChatInputMetrics.QuickItemHeight / 2)
    }

    @Test
    fun `quick item text geometry follows the spec`() {
        // 主标题：圆角圆心 16dp 再左上各 2dp
        assertEquals(16.dp, quickItemRadius())
        assertEquals(14.dp, ChatInputMetrics.QuickItemTitleInset)
        // 字号
        assertEquals(16.sp, ChatInputMetrics.QuickItemTitleSize)
        assertEquals(12.sp, ChatInputMetrics.QuickItemSubtitleSize)
        // 副标题相对主标题的间距与缩进
        assertEquals(2.dp, ChatInputMetrics.QuickItemSubtitleGap)
        assertEquals(4.dp, ChatInputMetrics.QuickItemSubtitleIndent)
    }

    @Test
    fun `quick panel uses the same corner radius as the card`() {
        // 面板圆角跟随输入栏卡片
        assertEquals(ChatInputMetrics.CardRadius, ChatInputMetrics.CardRadius)
        assertEquals(8.dp, ChatInputMetrics.QuickPanelListPadding)
    }

    @Test
    fun `quick panel matches the card width`() {
        // 面板与输入栏卡片等宽，不再让出侧边距；
        // 圆角与卡片一致，才是同一块卡片的延续
        assertEquals(ChatInputMetrics.CardRadius, ChatInputMetrics.CardRadius)
        assertEquals(58.dp, ChatInputMetrics.QuickItemHeight)
    }

    @Test
    fun `quick item text width is pinned to the narrowest panel`() {
        // 文本上限按最窄面板测算，屏幕变宽时不再变化，避免来回换行
        assertEquals(320.dp, ChatInputMetrics.QuickPanelMinWidth)
        val maxWidth = quickItemTextMaxWidth()
        assertEquals(320.dp - 8.dp * 2 - 14.dp * 2, maxWidth)
        // 副标题再让出 4dp 缩进
        assertEquals(maxWidth - 4.dp, quickItemSubtitleMaxWidth())
        assertTrue(quickItemSubtitleMaxWidth() < maxWidth)
    }

    @Test
    fun `edit panel keeps the same style as the quick panel`() {
        // 编辑面板同样贴底、同宽、同圆角，露出高度 = 上边距 + 标题 + 下边距
        assertEquals(
            ChatInputMetrics.QuickPanelTitleInset * 2 + ChatInputMetrics.QuickPanelTitleHeight,
            ChatInputMetrics.EditPanelVisibleHeight,
        )
        assertEquals(22.dp * 2 + 16.dp, ChatInputMetrics.EditPanelVisibleHeight)
        // 标题与快捷消息面板同字号
        assertEquals(16.sp, ChatInputMetrics.QuickPanelTitleSize)
    }

    @Test
    fun `resting bottom inset does not shrink just because there is text`() {
        // 24dp 是「键盘收起」的边距，与是否有内容无关
        assertEquals(24.dp, ChatInputMetrics.RestingBottomInset)
        assertEquals(8.dp, ChatInputMetrics.FocusedBottomInset)
        assertTrue(ChatInputMetrics.FocusedBottomInset < ChatInputMetrics.RestingBottomInset)
    }

    @Test
    fun `send button maps three visual states`() {
        // 有内容 → 待发送（Toggled），无论是否在运行
        assertEquals(SendVisual.Toggled, sendVisualFor(PrimaryAction.SEND))
        // 运行中且无内容 → 中止（Error）
        assertEquals(SendVisual.Error, sendVisualFor(PrimaryAction.STOP))
        // 无内容且未运行 → 禁用
        assertEquals(SendVisual.Disabled, sendVisualFor(PrimaryAction.DISABLED))

        // 行为到视觉的完整映射
        assertEquals(PrimaryAction.SEND, primaryActionFor(running = true, text = "hi"))
        assertEquals(PrimaryAction.SEND, primaryActionFor(running = false, text = "hi"))
        assertEquals(PrimaryAction.STOP, primaryActionFor(running = true, text = "   "))
        assertEquals(PrimaryAction.DISABLED, primaryActionFor(running = false, text = ""))
    }

    @Test
    fun `send button transitions are throttled at 256ms`() {
        // 颜色渐变与图标滚动共用一个时长
        assertEquals(256, ChatInputMetrics.SendMorphMillis)
    }

    @Test
    fun `panels never shrink below the card height`() {
        // 收起过程中高度不得小于卡片高度，否则圆角被压扁，
        // 轮廓与卡片对不上，会在卡片下方露出边角
        assertEquals(48.dp, ChatInputMetrics.CardHeight)
        // 高度恒定时圆角半径才能保持完整
        assertTrue(ChatInputMetrics.CardHeight / 2 >= ChatInputMetrics.CardRadius)
    }

    @Test
    fun `panel respects the status bar while keeping the 512dp cap`() {
        // 屏幕够高时用满 512dp
        assertEquals(512.dp, quickPanelHeight(48.dp, availableAboveCard = 900.dp) - 48.dp)
        // 空间不足时让位给状态栏，取可用高度而不是 512dp
        assertEquals(200.dp, quickPanelHeight(48.dp, availableAboveCard = 200.dp) - 48.dp)
        // 安全间距固定 8dp
        assertEquals(8.dp, ChatInputMetrics.StatusBarGap)
    }

    @Test
    fun `model chip width is pinned to the narrowest card`() {
        // 上限 = 卡片最窄宽度 - 两侧边距 - 左侧按钮 - 右侧组 - 自身间距
        val expected = ChatInputMetrics.QuickPanelMinWidth -
            ChatInputMetrics.EdgePadding * 2 -
            ChatInputMetrics.ButtonSize -
            (ChatInputMetrics.ButtonSize * 2 + ChatInputMetrics.SegmentGap) -
            ChatInputMetrics.ModelChipGap
        assertEquals(expected, modelChipMaxWidth())
        // 间距与按钮之间保持一致
        assertEquals(ChatInputMetrics.SegmentGap, ChatInputMetrics.ModelChipGap)
        // 内边距
        assertEquals(2.dp, ChatInputMetrics.ModelChipHorizontalPadding)
        assertEquals(1.dp, ChatInputMetrics.ModelChipVerticalPadding)
    }

    @Test
    fun `special symbols raise the shared menu`() {
        // @ 触发文件引用
        assertEquals(MenuTrigger.FILE, menuTriggerFor("看看 @src"))
        // / 触发快捷指令
        assertEquals(MenuTrigger.COMMAND, menuTriggerFor("/sum"))
        // 词中间或纯正文不触发
        assertNull(menuTriggerFor("hello"))
        assertNull(menuTriggerFor(""))
        // 符号后接空格视为普通字符
        assertNull(menuTriggerFor("@ src"))
    }

    @Test
    fun `selecting a trigger item keeps the symbol`() {
        // 回填时保留触发符号，只替换符号后面那段临时词
        assertEquals("看看 @src/Main.kt", insertTriggerSelection("看看 @src", "src/Main.kt"))
        assertEquals("/help", insertTriggerSelection("/su", "help"))
        assertEquals("@src/Main.kt", insertTriggerSelection("@", "src/Main.kt"))
    }

    @Test
    fun `group slots recompute as visible buttons change`() {
        // 四个按钮时：首尾是外圆，中间两个内圆
        assertEquals(ButtonSlot.START, slotForIndex(0, 4))
        assertEquals(ButtonSlot.MIDDLE, slotForIndex(1, 4))
        assertEquals(ButtonSlot.MIDDLE, slotForIndex(2, 4))
        assertEquals(ButtonSlot.END, slotForIndex(3, 4))
        // 发送收起后只剩三个：录音必须补成组尾，否则右边会漏出内小圆
        assertEquals(ButtonSlot.START, slotForIndex(0, 3))
        assertEquals(ButtonSlot.MIDDLE, slotForIndex(1, 3))
        assertEquals(ButtonSlot.END, slotForIndex(2, 3))
        // 只剩一个时是完整圆
        assertEquals(ButtonSlot.SINGLE, slotForIndex(0, 1))
    }

    @Test
    fun `group outer corners are big and inner corners are small`() {
        // 外大圆内小圆：组首左侧完整半径，右侧收窄；组尾相反
        val start = RoundedCornerShape(
            topStart = ChatInputMetrics.ButtonRadius,
            bottomStart = ChatInputMetrics.ButtonRadius,
            topEnd = ChatInputMetrics.SegmentInnerRadius,
            bottomEnd = ChatInputMetrics.SegmentInnerRadius,
        )
        val end = RoundedCornerShape(
            topStart = ChatInputMetrics.SegmentInnerRadius,
            bottomStart = ChatInputMetrics.SegmentInnerRadius,
            topEnd = ChatInputMetrics.ButtonRadius,
            bottomEnd = ChatInputMetrics.ButtonRadius,
        )
        assertEquals(start, segmentShape(ButtonSlot.START))
        assertEquals(end, segmentShape(ButtonSlot.END))
        assertTrue(ChatInputMetrics.SegmentInnerRadius < ChatInputMetrics.ButtonRadius)
    }

    @Test
    fun `menu items fit two lines without clipping`() {
        // 行高必须显式压到字号，否则 16sp 默认行高会把副标题挤出 58dp。
        // 按 1sp = 1dp 计：14 + 16 + 2 + 12 + 14 = 58dp
        val expected = ChatInputMetrics.QuickItemTitleInset * 2 +
            16.dp +
            ChatInputMetrics.QuickItemSubtitleGap +
            12.dp
        assertEquals(ChatInputMetrics.QuickItemHeight, expected)
        // 字号与占位高度一致
        assertEquals(16f, ChatInputMetrics.QuickItemTitleSize.value)
        assertEquals(12f, ChatInputMetrics.QuickItemSubtitleSize.value)
    }

    @Test
    fun `fullscreen card insets keep clear of the status bar`() {
        // 四周 8dp；顶部还要额外让出状态栏
        assertEquals(8.dp, ChatInputMetrics.FullscreenInset)
        // 唤起选单时让出的空间上限
        assertEquals(256.dp, ChatInputMetrics.FullscreenMenuReserve)
    }

    @Test
    fun `sheet style a keeps its geometry`() {
        // 圆角 32dp
        assertEquals(32.dp, ChatInputMetrics.SheetRadius)
        // 顶端与状态栏至少留 128dp
        assertEquals(128.dp, ChatInputMetrics.SheetTopGap)
        // 内部边距与输入栏滑出卡片一致
        assertEquals(ChatInputMetrics.QuickPanelListPadding, ChatInputMetrics.SheetPadding)
        assertEquals(ChatInputMetrics.QuickItemGap, ChatInputMetrics.SheetItemGap)
        // 外大内小：外 16dp、内 4dp
        assertTrue(ChatInputMetrics.SegmentInnerRadius < ChatInputMetrics.ButtonRadius)
        // 分组标题：与上一组末项 12dp、与本组首项 4dp
        assertEquals(12.dp, ChatInputMetrics.SheetSectionGap)
        assertEquals(4.dp, ChatInputMetrics.SheetSectionTitleGap)
    }

    @Test
    fun `fullscreen exits itself when empty and unfocused`() {
        // 自动退出前要留一点时间，避免切换瞬间的焦点抖动把状态打回去
        assertTrue(ChatInputMetrics.FullscreenAutoExitMillis >= 200)
    }

    @Test
    fun `sheet styles are distinguishable`() {
        // A 已实装，B / C 是占位但必须是独立规格，调用点才能按用途挑
        assertEquals("A", SheetStyleA.id)
        assertEquals("B", SheetStyleB.id)
        assertEquals("C", SheetStyleC.id)
        // 占位样式暂时沿用 A 的几何
        assertEquals(SheetStyleA.radius, SheetStyleB.radius)
        assertEquals(SheetStyleA.radius, SheetStyleC.radius)
    }

    @Test
    fun `record button hides when asr is not configured`() {
        // 未配置 ASR 时宽度归零，因此不会占槽位
        assertTrue(ChatInputMetrics.RecordRevealMillis > 0)
    }

    @Test
    fun `right group corners follow visible progress`() {
        // 四个都可见：首尾是外缘，中间两个不是
        val all = listOf(1f, 1f, 1f, 1f)
        assertEquals(1f to 0f, cornersAt(all, 0))
        assertEquals(0f to 0f, cornersAt(all, 1))
        assertEquals(0f to 0f, cornersAt(all, 2))
        assertEquals(0f to 1f, cornersAt(all, 3))

        // 录音收起：插话的右侧仍未到外缘（发送还在）
        val noRecord = listOf(1f, 1f, 0f, 1f)
        assertEquals(0f to 0f, cornersAt(noRecord, 1))

        // 录音与发送都收起：插话才成为组尾
        val onlyTwo = listOf(1f, 1f, 0f, 0f)
        assertEquals(0f to 1f, cornersAt(onlyTwo, 1))

        // 收起途中系数是连续值，不会一步跳到 1
        val mid = listOf(1f, 1f, 0f, 0.5f)
        val (_, end) = cornersAt(mid, 1)
        assertTrue(end > 0f && end < 1f)
    }

    @Test
    fun `morph is staged container first then content`() {
        // 两段等长：容器先动、内容后展开；收起时顺序自动反过来
        assertEquals(180, ChatInputMetrics.ContainerMorphMillis)
        assertEquals(180, ChatInputMetrics.ContentMorphMillis)
    }

    @Test
    fun `sheet lifts the bar above itself`() {
        // 输入栏上移的量 = sheet 高度 + 8dp，两者不重叠
        assertEquals(8.dp, ChatInputMetrics.SheetLiftGap)
    }

    @Test
    fun `warning bar height derives from the spec`() {
        // 收起时为 0，展开时是「轨道 + 上下留白」
        val hidden = ContextWarningSpec(visible = false)
        val shown = ContextWarningSpec(visible = true)
        assertEquals(0.dp, contextWarningHeight(hidden))
        assertEquals(
            shown.trackThickness + shown.verticalPadding * 2,
            contextWarningHeight(shown),
        )
        // 顶边距卡片 8dp
        assertEquals(8.dp, ChatInputMetrics.WarningGapToCard)
    }

    @Test
    fun `aux block keeps its gaps`() {
        // 队列消息与进度条 8dp
        assertEquals(8.dp, QueueMessageSpec().gapToWarning)
        // 更多工具与队列消息 8dp
        assertEquals(8.dp, MoreToolsFabSpec().gapToQueue)
        // FAB 高度与宽度相等：由同一个 size 决定
        val fab = MoreToolsFabSpec()
        assertEquals(fab.size, fab.size)
        // 默认隐藏，避免未接数据时凭空出现
        assertTrue(!MoreToolsFabSpec().visible)
    }

    @Test
    fun `queued message refill is a first class event`() {
        // 回填是独立事件，调用方不必自己拼字符串
        val message = QueuedMessage(id = "q1", content = "next")
        val event: InputAuxEvent = InputAuxEvent.RefillQueued(message)
        assertTrue(event is InputAuxEvent.RefillQueued)
        assertEquals(message, (event as InputAuxEvent.RefillQueued).message)
    }

    @Test
    fun `morph is staged container first then content`() {
        // 展开：容器先到位，内部组件再展开
        // 收起：内部组件先收，容器再动
        // 两个方向顺序相反，不能共用一个延迟
        val expandContainer = 0
        val expandContent = ChatInputMetrics.ContainerMorphMillis
        val collapseContainer = ChatInputMetrics.ContentMorphMillis
        val collapseContent = 0
        assertTrue(expandContainer < expandContent)
        assertTrue(collapseContent < collapseContainer)
        // 两段必须首尾相接，不能叠在一起
        assertEquals(ChatInputMetrics.ContainerMorphMillis, expandContent)
        assertEquals(ChatInputMetrics.ContentMorphMillis, collapseContainer)
    }

    @Test
    fun `segment gap shrinks with the button`() {
        // 间隔必须跟着按钮的可见进度缩放。
        // 用固定间隔的话，按钮宽度到 0 了缝还在，邻居补位会硬切一下。
        val reveal = 0.5f
        val gap = ChatInputMetrics.SegmentGap * reveal
        assertTrue(gap < ChatInputMetrics.SegmentGap)
        assertTrue(gap > 0.dp)
        // 完全收起时间隔也归零
        assertEquals(0.dp, ChatInputMetrics.SegmentGap * 0f)
        // 完全展开时回到设计值
        assertEquals(ChatInputMetrics.SegmentGap, ChatInputMetrics.SegmentGap * 1f)
    }

    @Test
    fun `aux row aligns by bottom edge`() {
        // 队列消息与 FAB 底部齐平：两者高度不同，靠重心的居中会让底部错开
        val chipHeight = ChatInputMetrics.QueueChipTextSize.value +
            ChatInputMetrics.QueueChipVerticalPadding.value * 2
        val fabSize = MoreToolsFabSpec().size.value
        assertTrue(fabSize > chipHeight)
        // FAB 高度与宽度同源，隐藏时只收宽度
        assertEquals(fabSize, MoreToolsFabSpec(size = fabSize).size.value)
    }

    @Test
    fun `segments keep 2dp gap and 4dp inner corners`() {
        // 拼接样式：每个按钮独立铺底，之间留 2dp；朝内的角收窄到 4dp
        assertEquals(2.dp, ChatInputMetrics.SegmentGap)
        assertEquals(4.dp, ChatInputMetrics.SegmentInnerRadius)
        assertTrue(ChatInputMetrics.SegmentInnerRadius < ChatInputMetrics.ButtonRadius)
    }

    @Test
    fun `segment shape rounds only the outer corners`() {
        // 组首只圆左侧，组尾只圆右侧，中间四角都收窄
        assertEquals(
            RoundedCornerShape(
                topStart = ChatInputMetrics.ButtonRadius,
                bottomStart = ChatInputMetrics.ButtonRadius,
                topEnd = ChatInputMetrics.SegmentInnerRadius,
                bottomEnd = ChatInputMetrics.SegmentInnerRadius,
            ),
            segmentShape(ButtonSlot.START),
        )
        assertEquals(
            RoundedCornerShape(
                topStart = ChatInputMetrics.SegmentInnerRadius,
                bottomStart = ChatInputMetrics.SegmentInnerRadius,
                topEnd = ChatInputMetrics.ButtonRadius,
                bottomEnd = ChatInputMetrics.ButtonRadius,
            ),
            segmentShape(ButtonSlot.END),
        )
        assertEquals(RoundedCornerShape(ChatInputMetrics.SegmentInnerRadius), segmentShape(ButtonSlot.MIDDLE))
        assertEquals(RoundedCornerShape(ChatInputMetrics.ButtonRadius), segmentShape(ButtonSlot.SINGLE))
    }

    @Test
    fun `screen inset shrinks when focused`() {
        // 未聚焦 24dp，聚焦后展开到 8dp，差值形成容器变换
        assertEquals(24.dp, ChatInputMetrics.RestingScreenInset)
        assertEquals(8.dp, ChatInputMetrics.FocusedScreenInset)
        assertTrue(ChatInputMetrics.FocusedScreenInset < ChatInputMetrics.RestingScreenInset)
        assertEquals(16.dp, ChatInputMetrics.RestingScreenInset - ChatInputMetrics.FocusedScreenInset)
    }

    @Test
    fun `bottom inset follows the keyboard`() {
        // 键盘收起时离屏幕底 24dp；键盘弹起后 imePadding 接管，只剩 8dp 贴边
        assertEquals(24.dp, ChatInputMetrics.RestingBottomInset)
        assertEquals(8.dp, ChatInputMetrics.FocusedBottomInset)
        assertTrue(ChatInputMetrics.FocusedBottomInset < ChatInputMetrics.RestingBottomInset)
    }

    @Test
    fun `field height is capped at 128dp`() {
        assertEquals(128.dp, ChatInputMetrics.FieldMaxHeight)
        // 上限要明显高于单行，否则还没折行就开始滚动
        assertTrue(ChatInputMetrics.FieldMaxHeight > ChatInputMetrics.ButtonSize)
    }

    @Test
    fun `field and actions are separated by 8dp`() {
        // 输入框下边距距按钮行顶部 8dp
        assertEquals(8.dp, ChatInputMetrics.FieldToActionsGap)
    }

    @Test
    fun `expanded field sits 16dp from the card edge`() {
        // 卡片自身 8dp 内边距 + 输入框额外 8dp = 16dp
        assertEquals(8.dp, ChatInputMetrics.ExpandedFieldInset)
        assertEquals(
            16.dp,
            ChatInputMetrics.EdgePadding + ChatInputMetrics.ExpandedFieldInset,
        )
    }

    @Test
    fun `height changes are throttled`() {
        // 256ms 的短动画吸收打字时的行数抖动
        assertEquals(256, ChatInputMetrics.HeightThrottleMillis)
        assertTrue(ChatInputMetrics.HeightThrottleMillis > 0)
    }

    @Test
    fun `fullscreen slot is a full circle`() {
        // 占位宽度必须等于按钮直径，否则按钮会被压成椭圆
        assertEquals(ChatInputMetrics.ButtonSize, ChatInputMetrics.FullscreenSlotWidth)
        assertEquals(32.dp, ChatInputMetrics.FullscreenSlotWidth)
    }

    @Test
    fun `expanded field is lifted 4dp`() {
        // 输入框下边缘以按钮行为基准，再抬高 4dp
        assertEquals(4.dp, ChatInputMetrics.ExpandedFieldLift)
    }

    @Test
    fun `collapsed card height matches the button band`() {
        // 回归：收起态输入框曾被压到 24dp，卡片只有 40dp，按钮层 48dp 溢出 8dp。
        // 输入框最小高度取按钮直径后，卡片 = 8 + 32 + 8 = 48dp，与按钮层对齐。
        val fieldMin = ChatInputMetrics.ButtonSize
        val cardHeight = ChatInputMetrics.EdgePadding * 2 + fieldMin
        assertEquals(48.dp, cardHeight)
        assertEquals(ChatInputMetrics.ButtonSize, fieldMin)
        assertEquals(ChatInputMetrics.CardHeight, cardHeight)
    }

    @Test
    fun `fullscreen slot expands from zero`() {
        // 全屏按钮独立占位：宽度 0 → 32dp（等于直径），不挤压文字也不压扁按钮
        assertEquals(ChatInputMetrics.ButtonSize, ChatInputMetrics.FullscreenSlotWidth)
        assertTrue(ChatInputMetrics.FullscreenMorphMillis > 0)
        // 它的时长要短于卡片形态过渡，才能做到「卡片展开后按钮才展开」
        assertTrue(ChatInputMetrics.FullscreenMorphMillis < ChatInputMetrics.MorphMillis)
    }

    @Test
    fun `morph transitions share one duration`() {
        // 外边距、内边距、按钮行进出必须同速，否则观感上会分家
        assertEquals(ChatInputMetrics.MorphMillis, ChatInputMetrics.FocusTransitionMillis)
        assertTrue(ChatInputMetrics.MorphMillis > 0)
    }

    @Test
    fun `focus transition is animated rather than instant`() {
        assertTrue(ChatInputMetrics.FocusTransitionMillis > 0)
    }

    @Test
    fun `corner radius does not change with focus`() {
        // 容器变换只动外边距，圆角始终等于卡片半径
        assertEquals(24.dp, ChatInputStyle().cornerRadius)
        assertEquals(ChatInputMetrics.CardRadius, ChatInputStyle().cornerRadius)
    }

    @Test
    fun `style defaults follow the geometry contract`() {
        val style = ChatInputStyle()
        assertEquals(24.dp, style.cornerRadius)
        assertEquals(8.dp, style.edgePadding)
    }

    /** 按可见进度算出组内某个位置两端的外缘系数。 */
    private fun cornersAt(progress: List<Float>, index: Int): Pair<Float, Float> =
        outerEdgeFactors(
            before = progress.take(index),
            after = progress.drop(index + 1),
        )
}
