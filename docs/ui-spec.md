# remote-hand UI 规范

以当前应用主流取值为基准，统一同用途的界面，不改变整体紧凑程度。以下 px 数字均为默认字号、根字号 16px 的边框盒尺寸；Tailwind rem 值随 `small/default/large/xlarge` 缩放。视觉语言为「微圆利落」：多层中性表面、半透明细描边、一组很短的小圆角档位（嵌套处严格同心）、只给卡片与浮层的柔和投影，颜色仍只表示状态；字体为 Inter 与 JetBrains Mono，中文回落 IBM Plex Sans SC。第 7 节是可机检的规则。

## 1. 主题与文字

- 颜色源为 `web/src/index.css` 的 light / `.dark` 变量。表面由后往前：`app`（画布背后的外壳：rail 与列表侧栏就画在它上面，和画布之间不画线，靠表面明度分开）、`bg`（各视图所在的画布，`panel` 同值）、`tray`（凹下去的托盘）、`raised`（井：用户消息带、代码/输出块、只读输入）、`card`（浮起的卡片）、`pop`（浮层：菜单、选择框列表、弹窗）；暗色依次为 `#09090b` / `#111114` / `#0b0b0e` / `#1b1c21` / `#1b1c21` / `#1c1d22`，浅色为 `#f1f2f4` / `#fcfcfd` / `#f1f2f5` / `#f3f4f6` / `#ffffff` / `#ffffff`。悬停 `hover` 与选中 `selected` 是半透明叠色，放在哪层表面上都成立。文字四级：`fg`、`muted`、`faint`、`dim`；`dim` 低于 4.5:1，只用于占位与禁用，不单独承载信息；`fg`、`muted`、`faint` 在 `bg`、`raised`、`card`、`pop` 上都至少 4.5:1，状态色的对比度不低于上一版色板。描边半透明，一个值在每层表面上都成立：`border` 是画布上的细线（分隔行与区域），`border-tray` / `border-card` / `border-pop` 逐级略实，分别给托盘、卡片和浮层；`border-field` 是输入框与选择框静止时的边框，空输入框也找得到；`border-strong` 不透明，给需要对比度的控件边界（勾选框、开关、悬停的输入框）。灰阶略偏冷，亮暗一致。
- 没有蓝色强调色：`accent` 的值等于 `fg`（墨色），主操作是实心墨块，焦点是墨色。状态色是唯一的色相：工作中/活着 `ok`，在问你 `warn`（实心底）与 `warn-fg`（作文字），失败/离线/破坏操作 `danger`，未读 `unread`（= 墨色实心方块）。CLI 来源 `claude` / `codex` 用中性文字标签区分，不着色。这些语义不能互换，也不能拿状态色做装饰。
- 字体：sans 为自托管的 Inter（可变字重，400 / 500 / 600 都是真字重），CJK 回落自托管的 IBM Plex Sans SC（400 / 600，500 取 400）；mono 为自托管的 JetBrains Mono（可变字重），其后是系统等宽字体与 Plex Sans SC。都在 `web/src/index.css` 的 `@font-face`、`--font-sans` 与 `--font-mono`，按 `unicode-range` 只下载页面用到的拉丁 / 拉丁扩展文件，不请求第三方字体服务（来源、版本与许可见 `web/src/fonts/README.md`）。mono 关掉连字（`calt` 0）：代码、路径与命令按输入的字符显示。内容与界面标签使用 sans；路径、时间、数字、ID、代码与 §2 写明为 mono 的控件使用 mono。图表（Mermaid）画在 `<img>` 里，用不到网页字体，测量和绘制都用两个字体栈尾部的系统字体。
- 字号默认用 Tailwind 的命名阶梯，不自己造尺寸：`text-xs` 12/16、`text-sm` 14/20、`text-base` 16/24、`text-lg` 18/28、`text-xl` 20/28、`text-2xl` 24/32、`text-3xl` 30/36、`text-4xl` 36/40、`text-5xl` 48/48。公共页面（`features/landing`）只用这套；展示型标题配 `leading-display`（1.15）；既有的大写标签配 `tracking-label`（0.12em）。
- 应用界面是紧凑例外：沿用 `text-2xs` 11/16、`text-xs` 12/16，List 行标题用 `text-ui`（`--text-ui` 13/18、400，使用已加载的 Regular 字重），transcript 正文 13/21 且段落最大宽 48em，表格与代码块不受这个宽度限制（用窗格宽度，超宽时在自身内横向滚动）；10px 只用于表头与消息角色，9px 只用于已有微型 chip。往既有应用界面加内容时匹配该界面的档位，不把默认阶梯带进去。
- 新代码不写 `text-[13px]` 这类固定 px/rem 的一次性字号；缺档时先在 `@theme` 增加命名 token 并更新本节，再使用。不得覆盖 `--text-sm` 等 Tailwind 默认档，因为公共页面与应用共用同一个 `@theme`。应用页现有的 `text-[13px]` / `text-[10px]` / `text-[9px]` 是历史值，不要求本次迁移，但不得再新增。
- 标签（分区标题、表头、消息角色、步骤组）句首大写：sans、500、11–12px、`muted`，不加 uppercase、不加字距（CJK 不受影响），消息角色与表头可用 10px。显示的就是源码里的文字，所以新标签的文案本身写成句首大写。仍用 `label-caps`（mono、uppercase、字距 0.12em）的既有标签是历史值，随所在界面改版迁移，不得新增。面板标题为 sans 12–13px / semibold。计数、时间、额度、diff 统计使用 `tabular-nums`。
- 圆角是一组 px 档位，不随字号偏好缩放：`rounded-xs` 3px（kbd、行内代码）；`rounded-sm` 与 `rounded` 4px（行、按钮、输入框、chip、徽章、菜单项、附件、步骤行）；`rounded-md` 6px（浮层、代码块、步骤卡、消息卡、文件夹列表）；`rounded-lg` 6px（画布面板）；`rounded-xl` 及以上都是 8px（托盘；档位到此为止，不出现更大的「泡」）。同心的内角另有语义档：`rounded-card` 5px（托盘里的输入卡，= 8 − 3）、`rounded-send` 5px（发送键）、`rounded-thumb` 2px（附件缩略图、开关的滑块，= 4 − 2）、`rounded-copy` 2px（代码块的复制键，= 6 − 4）。`rounded-full` 只给状态点与 radio 圆圈（`[data-shape]`），不再有 999px 胶囊形状的按钮、徽章或外框。不写 `rounded-[Npx]` 之类的一次性值，嵌套的内角写成 `calc(外圆角 - 间距)`（规则见 §2）。尚未改版的界面仍是 0（0 在档位内），随界面改版换成对应档位。
- 投影只有两个 token：`shadow-card`（浮起的卡片）与 `shadow-popover`（浮层：菜单、选择框列表、弹窗、底部 sheet），亮暗各一组值；Tailwind 的 `shadow-sm` / `shadow-md` 指向前者，`shadow-lg` 及以上指向后者，不另写投影。画布与面板只靠表面明度和细描边分层。`inset 0 0 0 1px` 内框与 2px 状态边条是描边，不算投影。
- 9–10px 仅用于已有微型状态（chip、未读数）、额度、rail 标签、消息角色头与表头，不扩散到正文或表单。
- 大号字（display，600，字距 −0.045em，CJK −0.03em）只用于空状态和云端页面标题，不进会话主屏。
- 手机（< 768px）transcript 正文 14px / 22px，会话列表标题 14px / 20px；其余字号与桌面相同。
- 手机 input / textarea / select 的 computed font-size 为 16px，以防 iOS 输入自动缩放。不能删除这个覆盖来让尺寸「看起来相同」。选择框是 `components/ui/select.tsx`（Base UI，不用原生 `<select>`），表单款触发器在手机上同样 16px，与旁边的输入框一致。
- 键盘焦点一律是 2px 墨色外框、外扩 1px（`:focus-visible`，光暗主题相同，见 `index.css` 的 base 层）。控件可以另外把边框变 `fg` 作为辅助，但不能用 `focus:outline-none` 只换边框；分段选项的焦点环必须画在墨底之外，不能叠在选中项的墨色填充上。
- 用词（`docs/local-aggregator.md` §3.1、§6）：界面上一律叫「设备」/「裝置」/「デバイス」/ device，可运行 AI 的设备也是；要分开时说「可运行 AI 的设备」或靠「可运行 AI」徽章。不说「机器」/ machine，也不说「电脑」/ computer（ja 不说「マシン」「コンピューター」「端末」）。每台可运行 AI 的设备一把的 `MK` 叫「内容密钥」/ content key（「设备钥」已指每台设备自己的身份钥）。说页面所在的这台设备也是：「这台设备」/「這台裝置」/「このデバイス」/ "this device"，不说「本机」「本機」「このコンピュータ」/ "this computer"（「本地」照用）。落地页的卖点文案是营销文案，另说；下载页是产品界面，照此说（指平台时直接说 Mac、Linux 服务器、Windows）。`web/test/ui-wording.test.ts` 检查四张表、下载页的表和界面源码里上屏的每段文字，没有例外清单。

## 2. 控件尺寸

| 用途 | 默认尺寸 | 参照/实现 |
| --- | --- | --- |
| 常规单行表单 | 高 32px / `h-8`（手机 40px / `h-10`），`rounded-sm`，1px `border-field`，水平 padding 12px，sans 13px；模型 ID、路径、时间等值可用 mono | `Input`、`Combobox`、`Select` 表单款、设置表单 |
| 分段选项 | 外框高 32px，`rounded-sm`，`border-strong` 1px，无内 padding；项间 1px `border` 分隔，选中项墨底反白，首尾两项的外侧角为外框圆角 − 1px（同心），文字 sans 13px | `TabsList`；手机分类条 36px |
| 选择框触发器 | 高 32px（手机 40px），水平 padding 12px，值 sans 13px，chevron 14px；`rounded-sm`；`border-field` → hover `border-strong` → open `fg`；150ms 旋转 180°；disabled 用固定灰阶（`bg-raised` + `text-faint`），不用整体 opacity | `SelectTrigger` 表单款 |
| 选择框浮层 | 宽 `max(触发器, 10rem)`、上限 20rem；距触发器 4px；`pop` 底、1px `border-pop`、`rounded-md`、`shadow-popover`；四边 padding 1px（行距外缘两轴均 2px）；最大高 `min(20rem, 可用高度)`；行桌面 32px、触屏 44px，`rounded-sm`，左右 11px（文字距外缘 13px，与触发器文字对齐）；hover 与键盘高亮同一 `bg-hover`；选中行 `bg-selected` + 右侧 14px ✓ + 500 字重；分组标题 10–11px mono uppercase muted；分隔线 1px；空列表一句 13px muted；开合 120–150ms ease-out（opacity + 2px 位移，`prefers-reduced-motion` 只留 opacity）；滚动箭头占位、不覆盖行 | `SelectContent`、`DevicePicker` |
| 设置与弹窗操作 | 高 28px / `h-7`，sans 12px / 500 | 保存、取消、测试、设置页的增删改 |
| 录音弹窗操作 | 高 44px / `h-11`（桌面与手机相同），sans 14px / 500 | 语音输入录音弹窗的「取消」「停止并转成文字」「重新录音」「关闭」：录音时要一下按准 |
| 32px 页头内的文字按钮 | 高 24px，sans 11px | 停止 |
| 面板页头图标操作 | 20×20px / `size-5`，图标 14px；共享弹窗关闭键触屏 36px | 折叠、展开、新建、共享弹窗关闭 |
| 文件浏览工具栏 | 32×32px / `size-8`，图标 16px | 前后、刷新、隐藏文件；排序框高 32px |
| rail 导航 | 桌面 32×32px，手机 36×36px，`rounded-sm`；悬停 `hover` 底，当前项 `selected` 底、图标 `fg` | 保留现有 desktop rail / mobile nav 布局 |
| transcript composer 工具 | 嵌套双层：外层托盘 `tray` 底、`border-tray`、`rounded-xl`（8px），顶条 38px 放「在哪跑」（设备、目录、分支）与右侧运行状态（额度、上下文、清单、中继延迟；容器 `<40rem` 时收成一个汇总芯片 + 扁平弹层，不横向滚动、不套娃）；内卡 `card` 底、`border-card`、`rounded-card`（5px = 8 − 3），底栏控件高 30px / `h-7.5`、`rounded-sm`，模型与深度各自为独立原生 Base UI Select 芯片（深度芯片带中性墨色 4 格深度条，窄屏显示短标）；发送键 30×30px `rounded-send`（5px）墨色实心 | `ComposerBox`、`ComposerTrayTop`、`TraySummaryChip`、`ComposerModelChip`、`ComposerEffortChip`、`ComposerPermissionChip`；新建会话共用同一个双层 composer，顶条左侧放设备与目录、右侧放账号 |
| 云端页面 | 主操作与输入 36px，顶栏 56px；「我的设备」的行操作 28px（触屏 36px） | 只用于 cloud 登录 / 「我的设备」 |

选择框的弹出列表与按钮下拉菜单（会话操作、语言、新建…）同一张浮层：`pop` 底 + 1px `border-pop`、`rounded-md`、`shadow-popover`、四边 1px 内边距，所以每一行（含首尾行）离浮层外缘在两轴上都是 2px，行本身 `rounded-sm`，按下面的同心规则：浮层 6 = 行 4 + 内缩 2；高亮行与选中行的底色就是这张 4px 圆角小卡片。行桌面 32px、触屏 44px，行内左右 11px，文字距浮层外缘 13px（1 + 1 + 11，与表单字段的 1 + 12 对齐），字体随触发器（表单字段 sans 13px，composer chip 为 mono 11px，路径建议为 mono 12px）；高亮行（指针与键盘同一种）`hover` 底；选中行 `selected` 底、右侧 14px 墨色 ✓、字重 500，没有蓝色；分组标题 10–11px mono uppercase muted，分隔线 1px；空列表显示一句 13px muted。宽度不小于触发器与 10rem 中的较大者，不超过 20rem 和视口；列表贴着触发器：间隔 4px、与触发器左边对齐（右侧放不下时改为右边对齐），默认在下方，下方放不下时翻到上方，不盖住触发器，以该侧可用高度为限（最高 20rem）在列表内滚动、不出视口；滚动箭头占据列表内的一行，不覆盖首尾行。开合 120–150ms ease-out（opacity + 2px 位移），`prefers-reduced-motion` 下只保留 opacity。composer 里的 ghost chip 也一样：composer 在窗格底部时列表在 chip 正上方打开、盖在输入框上，不跳到整个 composer 卡片之外。

其余浮层与菜单用同一张表面（`overlays` 夹具机检）：
- 表面：右键菜单、行的 ⋯ 菜单、列表弹层、悬停或点按出现的卡片、弹窗、录音弹窗、底部 sheet、下载进度与屏幕同步提示都是 `pop` 底、1px `border-pop`、`rounded-md`、`shadow-popover`；底部 sheet 只圆上两角，并让开底部安全区（`pb-safe`）。首次引导的提示条保持墨底（`bg-fg`、1px `fg` 线）以示区别，同样 `rounded-md` + `shadow-popover`。不再有 `bg` 底、`border-strong` 线、直角、无投影的手写浮层。
- 菜单行：按钮下拉菜单、右键菜单与行的 ⋯ 菜单都是浮层四边 1px 内距、行 `rounded-sm`、桌面 32px（触屏 44px）、行内左右 11px，与选择框列表一致；带说明或禁用原因的行可以更高；破坏性操作 `danger` 字色，带 `data-signal="failed"`。
- 列表弹层（输入列表、会话内搜索结果）：浮层四边 1px 内距，行 `rounded-sm` 圆角填充，行与行之间不画分隔线；读者所在的行或当前匹配用 `selected` 底，悬停 `hover` 底（在 `pop` 上 `raised` 看不出来，不用它标当前行）。行贴着滚动容器的两侧，所以键盘焦点环内收 2px（`-outline-offset-2`），不被滚动容器裁掉。
- 卡片类浮层（跨会话消息的会话卡片、输入轨的输入卡片）内距 12px，内容离外框不小于浮层圆角，不共用一段弧；卡片里的按钮 `rounded-sm`。
- 会话页头的置顶、搜索、输入列表与 ⋯ 四个图标键桌面 24px，触屏 36px（与返回键同大），四个在触屏上紧挨着、不留间隙，好让标题在长状态旁仍留出至少两个字的宽度。

composer 内卡的附加文件/拍照与底栏芯片为 30px（`h-7.5`），主发送按钮为 30×30px `rounded-send`（5px）墨色实心，离内卡边缘 8px（不小于内卡 5px 圆角）；附件卡高 52px、`rounded-sm`（4px），缩略图 48×48px、`rounded-thumb`（2px = 4 − 2）。消息图片查看器使用 28px 工具按钮，区别于共享表单弹窗的 20px 关闭按钮。

同一上下文控件共用高度和对齐方式。文本链接、breadcrumb、checkbox、badge 和清单行属于不同角色，不因与按钮同排就拉成同尺寸。图标为 Phosphor（`@phosphor-icons/react`，按规范的 `*Icon` 命名，如 `CheckIcon`、`CaretDownIcon`），默认 `weight="regular"`，视觉上等同原先 lucide 的 1.5px 描边；Phosphor 不描边，所以**不再有 `strokeWidth`**，粗细只由 `weight` 决定（默认值只在 `lib/icon.ts` 里写一处，调用点不写）。尺寸档位不变：通常 12/14/16px（手机 18px），选择用途已有档位。

圆角按 §1 的档位：按钮、输入框、选择框、chip、徽章与分段外框 `rounded-sm`，勾选框 `rounded-xs`，菜单、选择框列表、弹窗与其他浮层 `rounded-md`；只有状态点和 radio 指示是圆形。嵌套处内外角同心：内元素离外框的两条边都比外圆角近时，外圆角 = 内圆角 + 间距（`outer = inner + padding`），且横竖两个方向的间距相等；离任一条边不小于外圆角时，两者不共用一段弧，各取自己的档位（例如发送键离内卡边 8px，不小于内卡的 5px 圆角）。外框裁切内容（`overflow` 不是 visible）时，紧贴外框内缘（两个方向上离外缘的距离都正好是外框的描边宽度）的直角内元素由外框的弧裁出同心的角，也算同心；离内缘还有间距的直角块会露出直角，不算。按钮四种：primary（`bg-fg text-bg`）、secondary（`border-strong` 描边）、ghost（无框，muted → fg）、danger（`danger` 文字 + 描边）；不再使用 accent 15% / 25% 着色按钮。输入背景 `bg`，边框 `border-field`，悬停 `border-strong`，焦点时边框变 `fg`；键盘焦点另加 2px `fg` 的 `focus-visible` 外框。

开关与勾选框各只有一种实现：`components/ui/switch` 的 `Switch` 与 `components/ui/checkbox` 的 `Checkbox`（Base UI 的 checkbox）配 `components/ui/checkbox-field` 的 `CheckboxField`（标签行），调用点不再手拼 `label + input + 方框`，不允许把原生 checkbox 的默认外观留在页面上。开关是 `rounded-sm` 的轨道（选中墨底、未选 `border-strong`），默认字号下 24×14px，随字号缩放（small 21×12.25px，xlarge 30×17.5px）；滑块是正方形，上、下和所在的一端（开在右、关在左）离轨道外缘都是 2px（1px 描边 + 1px），各档字号都一样，所以是 2px 圆角（`rounded-thumb`，= 4 − 2），默认字号下 10px；整行 28px、触屏 36px。勾选框是 14px、`rounded-xs` 的方框（触屏 16px），选中墨底 + 勾：勾是 14px 的 SVG 盒（Phosphor `CheckIcon`，在方框里居中），实际画出的墨迹约 11×8px；键盘焦点在方框外画 2px 墨环。开关用于立刻生效的 on/off；勾选框用于表单里的选择与多选。radio 仍按各自的组语义使用，形状统一为墨色圆点 + 1px 方框。

## 3. 间距与容器

- 细小图标/控件 gap 为 4px，常规同行 6–8px，设置标签与控件的宽屏间隔 16px。
- 面板页头高 32px；侧栏页头水平 padding 10px，内容页头 12–16px。shell 中 rail 品牌格、列表页头与内容页头同高 32px，只有内容页头画底线：rail 与侧栏在 `app` 上，页头和过滤区下面都不画线。页头内部动作居中，长标题允许截断，图标动作不能被挤缩。
- 会话列表行：左右各让开侧栏 8px（与过滤框对齐），`rounded-sm`，上下 8px、左 12px 右 10px，两行（标题 13px/18px，meta 11px mono）；行与行之间不画线，只留 1px 空隙；悬停 `hover` 底，当前会话 `selected` 底；状态边条 2px 贴左缘，上下各让开 4px，不侵入行的圆角。目录分组标题与子代理行同样让开 8px、`rounded-sm`，目录名 sans 12px / 500 / `muted`。行内的计数、未读数与状态 chip 都是 `rounded-sm`，离行边不小于行的圆角。
- 按目录分组时，分组标题按组内最新一次「开始会话」的时间倒序排列（按工作在哪儿开始，不按哪里最吵）；组内的消息只移动行，不移动标题。同一时刻按目录名排序，列表不因平局换位。
- transcript：行间不画横跨全栏的 1px 细线，改靠表面层级与圆角卡片区分。普通模式下，用户消息是内缩 16px、满栏宽、四角一致的 `rounded-md`（6px）`raised` 底 + 1px `border` 消息卡（内距 10px 14px）；agent 消息直接铺在画布 `bg` 上（上下 10px、左右 16px）；气泡模式下，用户与 agent / 跨会话消息均为四角一致的 `rounded-md` 卡片（最宽 85%，用户靠右 `raised` 底，其余靠左 `bg` 底）。代码块为 `rounded-md`、`tray` 底、1px `border` 卡片，带页头（语言名或无语言时的本地化默认标签「代码」与复制键；复制键平时透明、悬停 `hover` 底、`rounded-copy` = 2px，距外框上缘与右缘均 4px，满足 `6 = 2 + 4` 同心）与自动折行正文（长 URL、哈希与路径在卡片内折行，不撑破窄屏与气泡，复制原文不混入软换行）；行内代码 `rounded-xs`（3px）、墨色 10% 底，不画每行一个的边框。步骤组折叠时为 `w-fit`、`rounded-sm`（4px）卡片，展开与运行中为满栏宽 `rounded-md`（6px）步骤卡（`raised/40` 底、1px `border`），其内步骤行（工具行与 thinking 行）保持单行不换行、`rounded-sm`（4px）且离步骤卡外缘左、右、底均 2px（`6 = 4 + 2` 同心），从左到右依次为「折叠箭头（可展开时）· 序号（仅折叠组内）· 语义类别图标 · 可见工具名（MCP 按 `server:` 淡色 + `tool` 正常色切分，不翻译）· 摘要（紧跟工具名后，空间不足省略号截断，完整内容放 hover `title` 与展开区）· 右侧固定不换行组（行内 diff 统计 `+N −M` · 耗时 ≥100ms · 状态）」；子行折叠箭头与组头步数文字左对齐（整体缩进约 16–20px，不再叠加行内 `px-4`）；成功显示安静的灰勾（✓），运行中为 `ok` 实心点，被用户/策略拒绝写琥珀色「已拒绝」（`warn-fg` + 禁止图标），失败写红色「失败」或「失败 · exit N」（窄屏压缩为图标 + `exit N`；`danger` + 叉圆图标），后台运行写「后台」；展开卡片为所属工具行下方的 `rounded-md` 1px 细线 `raised` 井，按 Input / Diff / Output / Error / Rejected 分区，每区带 1px 底线页头（标题、元信息、行数与同心 `rounded-copy` 复制按钮），超过 20 行或 1600 字符的输出默认折叠前 14 行并配全宽「展开全部 N 行 / 收起」按钮；折叠组页头显示句首大写的步数、前 3 个工具计数及超出时的 `· +N`、失败/拒绝计数徽章（带上下各让开 4px、不侵入圆角的 2px `danger` / `warn-fg` 左边条且补偿左内边距以保持箭头对齐）与右对齐总耗时；正在进行的回合里折叠组默认折叠为摘要行，仅最新正在执行的步骤留在折叠外实时可见；读者手动展开或收起后均尊重其选择，不因回合状态变化强行改写；thinking 行和折叠组一样有折叠箭头；打开会话时的落点对齐到消息行的行首，不落在句子里；系统行（含 `[Droppen]` 自己写的通知与 Droppen 的状态回执，都不套 USER 头）最多两行，不折成一行截断，没有正文的系统行不画折叠；别的会话发来的消息由发送会话署名，不套 USER 头、不用 `raised` 底带：头部为来源图标 · 发送会话名（优先显示这台设备会话列表里的当前标题，无可用标题或未入列表时退回信封的 `from-name`，是打开该会话的链接；状态回执里被汇报的会话名同此规则）· 来源（`claude` / `codex` / `acp/<agent>`）· 时间，气泡模式下单独成泡、靠左；会话名（含状态回执里被汇报的会话名）hover 或键盘聚焦弹出会话卡片（当前标题、状态、模型 · effort、工作目录、启动者 / 汇报给、更新时间、「打开会话」；只按信封的 `from` / `subject` 从会话列表与 `/peek` 取，不取消息正文，取不到的行不画），触屏上点名称打开卡片，Esc 关闭并把焦点还给名称；没有可打开会话的发送者，名称是打开卡片的按钮；会话列表不是实时的时候卡片写「截至 <时间>」；卡片以标题为可访问名称，样式同 §2 的浮层；标题行允许 `text-pretty`，末行不留一两个字；失败的正文与后台行用完整 `danger`，不降到 90%；用量条只要有剩余就至少 2px 宽；activity 条高 28px；composer 外边距 12px（窗格内 8px）。「跳到最新」与「跳到第一条未读」放在 transcript 与 composer 之间的一条 32px 控制带里，不浮在正文上。
- transcript 只追加：信息流里只有已经写入的条目，agent 工作时已显示的内容不改变高度，实时尾部（`!hasMoreAfter`）的最后一条下方不放临时内容。尚未写入的实时状态只在 composer 上方的 activity 条里说：思考时「N 条消息 · 思考中… ~50 tokens · 7m14s」（替换「最近活动」那一段）；token 计数在 5 个字符宽的槽里右对齐（`tabular-nums`；槽宽由同格里看不见的 `~0.0k` 撑住，`~50` 与 `~1.2k` 同宽，后面的「tokens」与时长不动），条宽不足 26rem 时省掉「tokens」字样，不用 tooltip（触屏点不到）；思考结束后「最近活动」从计数最后一次变化算起（只算本轮）；activity 条始终一行，放不下时截断而不换行。
- transcript 滑动窗口边界导航与提示：长会话在 DOM 中按双向滑动窗口常驻（稳态上限 600 条，滞回 800 条），窗口两端仍有未加载条目时，在对应边界提供一对对称的窗口导航控件与提示条（向上/向下滚动接近边界时自动翻页，按钮作为兜底并提示该侧仍有内容），全部遵守应用紧凑档（`font-mono text-2xs`、1px `border`、中性灰，圆角与投影按 §1）：
  - 顶部（`hasMoreBefore`）：全宽 `h-7`「加载更早的历史记录」按钮（`border-b border-border text-faint`，hover `bg-hover text-muted`），失败时紧接 `data-signal="failed"` 报错行；其下放全宽窗口边界提示条（`[data-window-boundary="top"]`，`border-b border-border bg-bg px-3 py-1 text-center font-mono text-2xs tabular-nums text-faint`），写明当前窗口条目数 / 总条目数，桌面提示按 `⌘F` / `Ctrl+F`、触屏（`pointer: coarse`）提示使用搜索查看完整会话。
  - 底部（`hasMoreAfter`，即窗口未贴着最新消息、脱离实时尾部时）：与顶部对称，在条目列表下方依次放全宽窗口边界提示条（`[data-window-boundary="bottom"]`，`border-t border-border`）与全宽 `h-7`「加载更新的历史记录」按钮（`border-t border-border`），失败时下方附 `data-signal="failed"` 报错行。这两者属于窗口导航控件，而非上一条所禁止的实时尾部临时内容；窗口回到尾部后（`!hasMoreAfter`）自动消失，实时尾部下方保持为空。
- 新建会话是一个空会话视图（`/sessions/new`、分屏的 `new-session` 窗格），页头与 composer 与会话相同，不用弹窗；页头没有路径条，目录只出现在 composer 的目录 chip 和下面的列表里。版式同新对话：一栏居中，最宽 48rem（与 transcript 段落的 48em 同宽），栏内左对齐。桌面与窗格里自上而下是问题标题（h2 20/26、600）、composer、最近目录；标题上方留白为视图高度的 50% − 12rem（至少 16px），只随视图高度变，所以打字、贴图时 composer 顶边不动；目录区在 composer 下方单独滚动，矮窗格里也是。手机（< 768px）composer 钉在底部（上细线 + safe-area），标题和目录在它上方、贴着它，可滚动。目录列表外框为 `rounded-md`、`border` 1px、`tray` 底、`p-px`，行间留 1px 空隙（`gap-px`）；目录行单行，桌面 36px（`h-9`）、手机 44px（`h-11`），`rounded-sm` 同心圆角（6 = 4 + 2）：radio 圆点、目录名 13px（手机 14px）、上级路径 11px mono `faint`（中间截断：上级目录名保留，前面的部分先省略）、最近活动 11px mono 靠右；会话数只放在行的 title 里。选中按 radio 的方式标：墨色圆点 + `selected` 填充（悬停 `hover` 填充），不画状态边条。先列 6 个，下方一行是「显示全部（N）」/「收起」和「选择其他目录…」（路径输入 + 文件夹浏览）；选中的目录不在前 6 个里时补在最后。设备说已不存在的目录（`/api/sessions/gone-cwds`：删掉的 worktree、清理掉的临时仓库）不列，也不作默认目录；设备回答之前、或答不了时，照列。设备系统临时目录（settings 的 `tempDirs`）下的目录也不列，即使还在。↑/↓ 在列表里移动选中（radio group），在 composer 里消息为空时直接 ↑/↓、否则 Alt/⌥+↑/↓；Enter 仍是发送。点目录 chip 跳到列表里选中的那一行。发送后待送达的消息显示在目录的位置，不挤动 composer。
- 页面里的框按 §1 的档位：卡片网格里的卡（「我的设备」的设备卡、ACP 智能体卡与预设卡、语音服务商卡）是浮起的卡片，`card` 底、`border-card`、`rounded-md`、`shadow-card`，悬停只把边框变 `border-strong`；带框的列表、提示框（含 2px 状态边条）、空状态框、表单里的分组框与选项卡 `rounded-md`，不画投影；带框列表里的直角行贴着外框内缘、由外框（`overflow-hidden`）裁出同心的角；并排的选项是各自带框的卡片、间距 8–12px，不再是共用 1px 线的拼格（拼格裁掉焦点框）；输入框、按钮、chip、徽章、只读命令框与报错原文的输出条 `rounded-sm`，更新说明这类文档里的代码块 `rounded-md`，行内代码 `rounded-xs`。整行宽的提示带（页头下的告警条）仍是直角，它们不是框。
- 设置分区和普通共享弹窗 padding 12px；分区标题下间距 8px；设置项之间 12px。面板过滤区 padding 8px。文档型页面（设置内容、云端）使用带左右细线的内容框：设置 48rem（`max-w-3xl`）；云端在 ≥1280px 时内容栏上限约 1200px、两侧留 32px，不再铺满 2400px。
- 设置页的分类列表在侧栏（`app` 上），行同会话列表行：左右让开 8px、`rounded-sm`、行间 1px 空隙而不画线，悬停 `hover` 底，当前分类 `selected` 底、字重 500（不再是反白的墨块）。
- 设置页骨架（`features/settings/layout.tsx`，导出 `SettingsSection` / `SettingRow` / `SettingField` / `SettingsNote` 等组件，不再由各 section 各持一份类名常量）：所有 section 共用一个 48rem / `max-w-3xl` 内容宽，页面标题与分区标题同在 12px 左缘；≥36rem 时设置行是两列栅格（label 16rem / control 14rem / gap 16px），同一分区里所有控件同宽同缘，窄于 36rem 时说明在上、控件在下并占满宽度。行高 44px，带说明 56px；label sans 13/18 / 500，说明 sans 12/18 muted，值 sans 13/18。mono 只用于 ID、路径、时间、模型 ID 等值。控件词汇：≤3 项用分段，≥4 项用选择框，布尔用方形 Switch/Checkbox，多选用 Checkbox。设置页操作按钮 28px、sans 12/500，不再手写 mono 11。
- 「智能体与账号」（设置里的 `accounts`）在一张单页里组织全部账号与智能体：顶部全宽页头放标题（sans 14px/20 semibold `h2`）、总账号数、汇总红/琥珀状态信号与页面唯一主操作「+ 新增」（两步弹窗：第一步选 Claude Code · OAuth、Claude Code · env、Codex · env 或 ACP 智能体，第二步进入对应向导/表单或 ACP 添加流程）；其下是 2 行紧凑「新会话默认」栏（Claude Code、Codex 各一行选择框，承接自动/本地登录/指定账号与本地登录失效告警），紧接单一可排序托管账号列表（桌面 ≥44rem 用 5 列固定栅格：抓手、类型列 `[图标] Provider / OAuth|env`、主信息与自动压缩/额度条、自动轮换列、操作列含「重授/编辑」与「⋯」；顺序按 machine key 存于本浏览器 `localStorage`，与 `AccountPicker` 共享，支持指针拖拽、键盘方向键与「⋯」上下移，不改后端与轮换规则）；列表下是带范围标题的共享限额记录折叠条，随后依次是 ACP 智能体区块（卡片网格用整张 sheet 宽度 `auto-fill minmax(17.5rem, 1fr)`，桌面三列、手机一列）与即时聊天（API 服务商）区块。
- 「我的设备」（`/devices`）是一页、没有筛选：账户层面的提示（`AccountNotices`）在最上；页头是 28–32px（手机 28px）标题、一句摘要「N 台 · N 台离线 · N 件需要你」与「添加设备」（手机上占满一行），点开先是两格选择（浏览器或手机 · 可运行 AI 的设备），再进各自的流程。一页只有一个主操作：添加流程、到期的密钥轮换、首次引导卡、新设备刚加入的提示在时是它们的；否则有可运行 AI 的设备时，是主设备那一行（卡）的「打开」（主设备不在列表里时取第一台可运行 AI 的设备），「添加设备」是次要按钮；还没有时是「添加设备」。区块之间用 24–32px 留白；分区标题是 sans 16px/24、600，可配 10px mono 编号，标题下只画一条 1px 线，其余分组不再画框。用量（`UsageSummary`）：先一句套餐与离线副本保留期（「套餐 · 离线副本保留 N 天」），再 5 个数字——可用宽度 ≥1120px 五格一行、≥576px 三格 + 两格、更窄两格 + 两格 + 占满一行，格间只有 1px、没有外框也没有空格；数字 sans 20px/600，上限与说明 mono 12px，4px 用量条（墨色，≥90% 琥珀，满了红）。再下是设备列表：容器 <44rem 时是行式，每行固定 56px、单行，为「图标 1rem · 名称（最多 2 个 badge）· 状态点 + 文字 · 28px 主操作 · 28×28px（触屏 36px）的 `⋯`」，更窄时 badge 收起、状态移到名称下、主操作缩到图标，行高不变；容器 ≥44rem 时是卡片网格（`auto-fill minmax(20rem, 1fr)`，间距 12px），每张卡是 `card` 底、1px `border-card`、`rounded-md`、`shadow-card`，16px 内距、最小高 88px，卡内两行：名称与状态在左，主操作与 `⋯` 在右；只有一两台时卡片按 20rem 轨道左对齐，不拉伸成整行；每张卡按自身内容高度顶部对齐，一张卡展开详情或带有面板时不拉伸同排的其它卡。离线、待批准、已移除都不改变卡/行高度。hover 只在卡片上把边框变 `border-strong`，并给名称加下划线、主操作描边加重（已是实心主操作的「打开」不变）——不再铺整行 `hover` 底色；键盘焦点仍是 2px 墨色框，当前设备仍是 1px 墨色左边线（卡片上画在投影之内）+ `aria-current`。详情（设备 ID、指纹、路径、最近在线、离线副本、续期、会话计数与告警）收进行内 `<details>` 展开区，危险与次要操作在 `⋯`，菜单与会话操作同一张浮层，暂时不能按的项置灰并在下面一行写原因。待批准与已移除用独立的紧凑行（无 badge、无展开区），不套正常行加 badge；已移除折叠标题是 13px muted、带数量，与分区标题区分。列表之后是有内容时的「需要你」台账，再是「这台设备」：16px 标题行（标题 + 本设备名 mono 12px）、设置行（左文字 ≤48rem，右 `SquareSwitch`）、折叠的「中继」行（≥40px）。再下是两样：仅在完整设备上显示的「账户没有恢复词」提示，和折叠的「安全与密钥」（同样是 13px muted 的折叠标题，旁边 12px 的「密钥状态、设备链与轮换」；只要设备链已验签，对受限设备与待轮换态也只读可见，内部自上而下是 4 格密钥状态摘要、倒序设备链时间线，以及仅限完整设备的身份密钥更换方式与密钥轮换；尚无运行 AI 设备时，只读密钥状态与时间线随本设备设置折入「更多设置」）；最后是折叠的「已移除的设备（n）」。空列表一句话加一个动作。
- 「我的账户」（`/account`，顶栏「我的账户」、「我的设备」页头都能到）与「我的设备」同一种页、同一个页框：页头是 32px（手机 26px）标题、邮箱（mono）与唯一的主操作「添加通行密钥」（手机上占满一行；有表单开着时不显示，一页只有一个主操作）；下面是 40px 区域标题行（label）分开的「登录方式」「恢复词」「这台设备」。设置行同「这台设备」：左文字 ≤48rem，右 28px 操作（触屏 36px），放不下时操作换到文字下面。通行密钥每把一行：14px 钥匙图标、名称 sans 13px/500、其下 mono 11px 的「提供方 · 是否同步 · 添加时间 · 上次使用」（名称就是提供方时不再重复提供方），右侧是带文字的 `SquareSwitch`「新设备可用它加入」（手机上文字也显示）与 28px 的「重命名」「移除」；改名、改密码、移除的确认在行内展开（确认用 `Note`），不开弹窗。新设备申请加入时，每台完整设备的顶栏下与「我的设备」「我的账户」页框里都有一条告警（同恢复的告警条；文字用 `role="status"`，不用 `alert` 包住按钮；设备 id 用 mono、不断行）：「批准」在条内展开普通的配对（同「添加浏览器或手机」，默认「输入数字码」一格），「不是我：移除」先展开 `Note` 警告（这把通行密钥还能登录，先保护它同步所在的账户），移除后留一行「删除那个通行密钥」，直达「我的账户」里那把的移除确认。等待批准的新设备显示普通的配对页（标题「等待批准」，打开时就在「改用数字码」一格）。登录方式有增减改时，其它完整设备在同一位置有一条 warn 告警（同「新设备用密码登录」那条）：哪种变化、哪台设备、何时，「登录方式」「是我操作的」。
- 共享弹窗宽 `min(26rem, 100vw - 2rem)`；可为确实需要更多空间的内容覆写宽度。最大高 `100dvh - 2rem`，内容超出时在弹窗内滚动；标题与关闭按钮至少间隔 8px。弹窗页头 36px。
- 语音输入的录音弹窗（`features/voice-input/voice-modal.tsx`）：点 composer 的麦克风打开并开始录音。桌面用共享弹窗的位置与宽度，手机（< 768px）用底部 sheet（同 `BottomSheet`：整宽、贴底、`pb-safe px-safe`、页头 44px、关闭 36px）。内容自上而下：状态行（录音中是 `ok` 状态点 + 文字，右侧 mono 14px 计时「0:12 / 2:00」）、64px 高的波形、一行 12px 说明（最后 15 秒改为 `warn-fg` 的剩余时间）、一行 44px 按钮：左「取消」（secondary），右「停止并转成文字」（primary，占满余下的宽度；转写中显示转圈、不可按）。波形画在 canvas 上、每个动画帧重画，只读电平数字，不碰音频：每 50ms 一根 3px 宽、两端圆头的细柱，间隔 3px，以中线上下对称，从右往左平滑滚动，最左 56px 渐隐；电平按 −60…−12 dBFS 映射并弯曲（平方），轻声与重音高度明显不同，并做表头式平滑（起得快、落得慢）；没声音画成圆点，不画虚线或空缺；录音中墨色 `fg`，转写中变 `faint` 并停住。`prefers-reduced-motion` 下不画滚动波形，改为一条 8px 高、`border-strong` 描边的电平条（墨色填充，无过渡）。点遮罩不关闭（录音不能误触丢失），「取消」、Esc 与 × 都是取消（放开麦克风、不上传、转写中的结果作废）；焦点初始在主操作上、困在弹窗内，出错和重新录音后回到主操作（读者自己移到的其他控件保留焦点），关闭后回到原输入框（手机也一样，光标在插入的文字之后）。弹窗开着时，会改变其背后视图的快捷键（分屏、新会话、会话内搜索）不生效。录音中或转写中窗口宽度跨过 768px（布局随之重建）就取消语音输入：放开麦克风、不上传，转写中的请求中止、结果作废，输入框不写入任何文字；屏上的一个输入框（读者所在窗格的那个，那里没有输入框就取屏上第一个）在框内顶部多一行 `text-2xs` 11/16 `muted` 提示「窗口大小变了，语音输入已取消」，右侧 16px 的 ×：这一行只负责显示和关闭，本身不是 live region，占自己的位置，不盖住草稿与工具栏，输入框贴底时文字位置不动；8 秒后、点 × 或开始新录音时消失，输入框随布局重建也照样显示。读屏只靠页面上一个常驻的 polite `role="status"` 区域（`sr-only`）：它在布局切换范围之外（`document.body`），第一个输入框出现时就空着放进页面并一直保留，取消时只更新它的文字、提示消失时清空，所以布局重建后也照样念、只念一次。从没获得过焦点的输入框，转写追加到末尾。出错与麦克风被拒也在弹窗里：`danger` 文字 + 图标，下方「关闭」（secondary）与「重新录音」（primary）。
- 先测量完整容器再量内部元素：输入框处于带边框的搜索 label 中时，整个 label 才是对齐参照。

### List

`components/ui/list.tsx` 的 `List` 用有可访问名的 `ul`，每个 `ListRow` 是一个 `li`。行只要求标题。调用方持有数据、请求、权限、翻译和菜单内容，用稳定的行 key 保持各行独立的展开状态。可在独立预览的 `list-showcase` 试用。

- 摘要依次为展开箭头、前导类型（图标或中性描边 Badge）、标题和徽标、状态与检查时间、Switch、常用操作和 ⋯ 菜单。标题下可放一行目标。标题用 `text-ui`（13/18、400），目标和时间用 mono `text-2xs`，数字用 `tabular-nums`。标题和目标各限一行，截断的信息和被收起的徽标在详情里给全。详情文字能选中复制，长串用 `overflow-wrap:anywhere`，长键名撤掉 Badge 的 `nowrap`。
- 密度按组选择。普通摘要至少 56px，上下各 8px。紧凑单行至少 44px，上下各 6px。左右各 12px，只计一次，槽间距 6–8px。相邻行之间和展开详情上方各一条 1px `border`。两种主题都沿用纸面和墨色，只有摘要悬停用 `hover`，动作始终可见。无新增投影或背景色。
- 以列表自身为容器。≥44rem 时同组共享前导、主信息、状态、开关和操作列，主列 `minmax(0,1fr)`，整组缺席的槽不留列宽或列间距。<44rem（含 390px 手机）时首层保留箭头、类型、标题、目标和开关，下一层左侧放状态和时间，操作靠右，放不下则另起一行。窄于 21rem 时下层用满行宽。触屏操作行至少 44px，设置操作高 28px，Switch 高 28px（触屏 36px），菜单项至少 32px（触屏 44px）。
- 行不接收焦点。仅有详情时显示独立的原生按钮，`aria-expanded` 反映状态，`aria-controls` 指向唯一 ID，折叠时用 `hidden`。展开时箭头转向，不依赖动画。Tab 依次访问展开、开关、操作、菜单和可见详情中的控件，Enter 或空格激活。开关、操作和菜单都不触发展开。方向键选择菜单项，Esc 关闭并还焦。焦点用 2px `fg` 外框、外扩 1px，行不裁切。禁用只作用于相应控件，保留可读文字和可用详情。
- 行内已有的失败结果用带 `data-signal` 的 `danger` 静态文字表示，折叠时仍可见，列表载入时不逐条播报。重试放在操作列。调用方在操作结果变化时用局部 `role=status` 播报一次。将 `ListState` 传给 `List.state` 可在原列表位置显示一句空提示、带 Spinner 和 `aria-busy` 的加载提示或带重试的失败提示。三者互斥，提示不作为列表项。

## 4. 响应式与窗格

- 768px 是 shell 桌面/手机断点；业务内容的适配按可用窗格宽度，不能只看整个浏览器宽度。
- 手机导航按钮组保留 `min-w-0`。宽度不足 480px 时六个入口固定为 36px、不能收缩，缩小 logo/外侧间距，在线状态和主题使用图标并保留屏幕阅读器文字；不依赖把按钮挤成图标大小来避免溢出。
- 设置内容使用 `@container/settings`。可用宽度不足 36rem 时偏好说明在上、选项在下；达到 36rem 后左右排列。控件限于容器宽度，保持文字可读。
- 手机设置页头只显示分类选项，分类条高 36px，长标签不换行/不挤缩，超出时仅分类条水平滚动。Tab 聚焦到屏外分类时应自动进入可视范围。手机上的设置字段 40px、控件行 44px；安全区规则不变。
- 安全页的设备列表按所在 section 的宽度适配：不足 36rem 时设备名、时间上下排列，右侧退出按钮留在视口内；宽窗格保留表格。
- 账号行的操作和删除确认限于所在内容区宽度，放不下时换行，确认与取消按钮必须可见。
- 分屏窗格之间是 1px 细线。窗格状态框为 2px 内框（工作中 `ok`、在问你 `warn`、未读 `unread`），静止不呼吸；聚焦窗格画四个 18×4px 的墨色角标，与状态框各占各的像素。
- 分屏内容选择器在空间充足时居中；高度不足时从顶部开始并在窗格内滚动，所有选项必须可达。会话、聊天和终端的选择列表限于窗格宽高，列表内容独立滚动。
- 套准标记（9×9px 的「+」，`mark` 色）只画在大面积接缝：分屏缝的 T 形交点、文档型内容框与分区线的交点。宽度 < 768px 或窗格 < 480px 时不画；列表、行、卡片、弹窗、菜单内从不画。
- dialog / form 中的模型与 effort 可换行，长模型名不能推宽弹窗；多行输入保留原有 rows 和 resize。
- 文档本身不滚动，各视图/窗格持有自己的滚动容器。保留 `min-w-0`、`min-h-0`、safe-area、`.pb-safe`、键盘 inset 和 transcript 的滚动锚点规则。
- 页面按 `viewport-fit=cover` 铺满屏幕，四边的 safe-area 都由页面自己让开：body 让开上、左、右（较新的 iOS 会把主屏幕 web app 画到状态栏下面，即使 status bar style 是 `default`），最底部的 chrome 用 `.pb-safe` 让开下边；铺满整个窗口的 `fixed inset-0` 层不在 body 的内边距里，自己加 `pt-safe px-safe`（遮罩层除外），dialog 居中在顶部 inset 以下。

## 5. 功能特有的合理例外

- Files 的 breadcrumb 是文字链接，搜索框内部 input 是无边框内容；外框与排序和工具按钮同为 32px。
- 终端（xterm）在两种主题下都是深色，底色 `#0f1115`（与暗色主题的墨面同值），ANSI 色沿用信号色相。
- 账户额度微型图表、状态 chip、未读数量、session receipt、消息气泡和终端字体各有语义，不强行统一成输入框或操作按钮。
- 用户上传的图片和屏幕 emoji 是用户内容，不去色。应用图标、favicon 与启动图由 `web/scripts/gen-pwa-assets.mjs` 从套准标记矢量生成，不手工改 PNG。
- 公共页面（`features/landing`）的截图轮播（`ProductTour`）指示条是三段的紧凑横条，居中放在图片下方，不铺满图片宽度（`w-fit`，三段共 132px）：每屏一段，点击区 44×44px（`h-11 w-11`），段内居中画一条 24px 宽、4px 高的轨道（`h-1 w-6 bg-border`；指针悬停在段上时 `border-strong`），当前段的轨道里是一条实心墨线（`bg-fg`），兼作轮播的进度：宽度从 0 走到满宽，时长等于轮播间隔（`ROTATE_MS` 由常量传入 CSS 变量），指针指在横条上时暂停（触屏不算）；`prefers-reduced-motion` 下不播放动画、静止显示满格。轨道与墨线是 `rounded-full` 胶囊，按 `[data-shape]` 标记，是状态点、radio 之后为 4px 线端不粗糙而设的同一种圆形例外；它是翻页指示，不是控件形状，不推广到按钮或外框。墨线是有/未选的区别，不是状态色，不用 `data-signal`。键盘焦点仍是 2px 墨色外框，画在 44px 段框之内的边缘（`outline-offset-0`），不压到中间的墨线。横条从不是唯一的位置提示：`aria-selected`、标签上的「第 N 个界面，共 N 个：标题」和上方的说明文字都在。段内没有文字（§1 字号规则照旧）。没有箭头按钮、没有位置计数器、没有暂停开关。

## 6. 验证原则

测量默认字号和 xlarge、明暗主题、1920 / 2560（云端宽屏页面）、1440 / 700 / 390 / 320px 宽度；短视口与长内容检查弹窗可达性。同一前后对比使用相同 fixture 和滚动位置，截图需实际查看，并与对应的设计稿对照（设计稿不在本仓库）。fixture 必须覆盖第 7 节状态矩阵中的每个状态（工作中、排队、在问你、未读、后台、空闲、失败、离线）和三窗格分屏。尺寸扫描只发现候选偏差，规范和用途决定是否修改。隔离 mock 只能证明前端渲染，不能证明真实后台业务行为。公共页面（`features/landing`）的结构由 `web/test/landing.test.tsx` 守住：截图轮播每屏一个 `role="tab"`、恰好一个 `aria-selected="true"`、标签带「第 N 个界面，共 N 个：标题」、每段 44×44px 点击区（`h-11 w-11`）、轨道与当前段实心 `bg-fg` 墨线（`[data-shape]`）、没有箭头/计数器/暂停开关，另有第 1 节的字号规则。`scripts/ui-audit` 不渲染公共页面，所以第 7 节不为它新增规则。

## 7. 视觉语言（可机检）

以下规则以 computed style 为准，由仓库内的 `scripts/ui-audit`（`pnpm ui-audit --check`，配合 `.claude/skills/ui-consistency`）逐项检查（标明「人工检查」的条目除外）；`[data-signal]`、`[data-edge]`、`[data-activity]`、`[data-unread]`、`[data-pane-state]` 标出合法使用状态色的元素。每次修改 `web/src` 里的 UI，合并前都要跑一次 before/after。需要交互调试或整页多状态对比截图时，也可使用独立纯前端预览环境（`pnpm dev:preview` + `?chrome=0`，详见 [`web/preview/README.md`](../web/preview/README.md)）。

| # | 规则 | 检查方法 | 允许的例外 |
| --- | --- | --- | --- |
| V1 | 圆角只取 §1 的档位（0 / 2 / 3 / 4 / 5 / 6 / 8px），没有 8px 以上的圆角与胶囊；嵌套处同心 | 所有可见元素的四个角；一个元素画在离它最近、自己也有画面（底色、描边或投影）的祖先的角里，且离两条边都比外圆角近时，外圆角 = 内圆角 + 间距、横竖间距相等（误差 ≤0.6px）；两个方向分别计算（百分比圆角横向按宽、纵向按高，椭圆角两个半径都要在档位上并分别同心），按浏览器的重叠缩放取实际画出的半径；computed 值不是 px 或百分比（例如保留下来的 `calc()`）时直接报出，不当作 0；外框裁切时，紧贴外框内缘的直角元素不算；单独检查某个控件的圆角时，同样读四个角各自的 longhand 并按元素实际尺寸计算，不解析 `border-radius` 简写 | 标了 `[data-shape]` 的元素本身，且它确实是圆或两端半圆（四个角在两个方向上都是短边的一半）、短边不超过 16px：状态点、radio 圆点与外圈、轮播指示条的 4px 高轨道与填充（见 §5）——只免档位检查，嵌套与 V2 照常；它的子孙不在此列。原生 radio / checkbox。xterm 内部只免 V1（第三方渲染），V2 照常 |
| V2 | 投影只用 `shadow-card` 与 `shadow-popover` 两个 token（卡片与浮层） | 解析 computed `box-shadow`，去掉透明层与描边层（inset、只有 spread 的环）后，剩下的层必须与某个 token 的层完全相同 | 内框 `inset 0 0 0 Npx` 与 2px 状态边条是描边 |
| V3 | 线宽：边框 1px；2px 只用于状态边条、窗格状态框、tab/锚点下划线、键盘焦点；4px 只用于聚焦角标 | `border-*-width`、inset 宽度 | — |
| V4 | 非灰色（RGB 极差 ≥ 3）的 `color` / `background-color` / `border-color` / `box-shadow` 颜色必须位于带信号标记的元素内 | 祖先或自身含 `data-signal`、`data-edge`、`data-activity`、`data-unread`、`data-pane-state`、`data-diff` 或 `data-allow-color` | diff 行、插件里有业务含义的颜色（`data-allow-color`）、终端、用户图片 |
| V5 | 中性色来自 token：表面、描边与文字的灰略偏冷，只认与 token 值相同的颜色；旧的灰蓝色板或手写的偏色会被 V4 当作非灰色报出 | 同 V4，并核对 alpha：与半透明 token（`hover`、`selected`、各层细线）同 RGB 的颜色，alpha 也必须相同，不透明色或换了透明度的不能冒充；即使这个 RGB 是灰色（深色主题的这几个 token 都是白色）也不例外；不透明 token 可带透明度使用（如墨色 10% 底） | 同 V4 |
| V6 | 标签句首大写：sans、500、字号 10–12px、颜色 `muted`/`fg`，不 uppercase、不加字距；`label-caps` 只留在既有标签上，不新增 | 人工检查（`ui-audit` 不机检这一条）：审查时看带 `data-label` 或 `.label` 的元素，新标签按句首大写，不新增 `label-caps` | CJK 文本没有大小写；既有的 `label-caps` 标签（mono、uppercase、字距 0.12em ±0.01、10 或 11px） |
| V7 | 尺寸表（§2）中的控件高度；设置行 44px（带说明 56px），≥36rem 时控件列 14rem、同分区左缘一致 | 现有 rows / kinds 分析 | 窄于 36rem 的单列布局、§5 例外 |
| V8 | 套准标记 `[data-regmark]` 为 9×9px，只出现在分屏缝与文档内容框容器内（shell 的接缝不画）；视口 < 768px 时数量为 0 | DOM 计数与位置 | — |
| V9 | 状态矩阵：工作中行有 `data-edge=working` 与 `LiveDot`；在问你 chip 为 `bg-warn` + 墨字；未读数为 `bg-unread`（= fg）方块；后台无边条；空闲什么都不画 | fixture 中每种状态各一行 | — |
| V10 | 主操作按钮为 `bg-fg text-bg`；页面内同时可见的 primary 不超过 1 个（弹窗内 1 个） | 扫描 `[data-variant=primary]` | 分屏的每个窗格各算一页 |
| V11 | 分区标题为 sans 16px/24、600（可配 10px mono 编号），不与 badge / meta 同字号；标题下只有一条 1px 线，分组之间用留白 | `[data-section-head] h2` 的 computed 字号 / 行高 / 字重；页内 `border-b` 计线 | 折叠的「更多设置」「安全与密钥」「已移除的设备」是 13px muted 的补充标题，不算分区标题 |
| V12 | 「我的设备」每行首行固定 56px（`h-14`），状态最多一行、详情在 `<details>`；离线 / 待批准 / 已移除不改变行高，待批准与已移除用独立紧凑行 | `[data-testid^=device-]` 首行高度与 `[data-status]` 结构 | — |
| V13 | 「我的设备」卡片头部：名称不被截断，徽章完整可见；名称与徽章放不下时，徽章换到名称下一行，名称和徽章都不裁切 | 卡片名称的 `scrollWidth` ≤ `clientWidth`；`[data-testid=row-badges]` 内每个可见徽章位于该行框内 | 容器 < 44rem 的行式布局不显示徽章 |
| V14 | List 普通/紧凑摘要 ≥56/44px，行间与详情上沿单条 1px 线，同组各列对齐，键盘焦点可见，无横向溢出 | `--fixture list` 量边框盒、分隔线和同列边缘（误差 ≤1px），无前导时标题距左 12px。Tab 和 Esc 后量 2px 实线墨色轮廓、offset 1px。展开长串并打开菜单，检查容器 `scrollWidth ≤ clientWidth + 1` 及视口边界 | <44rem 状态移到下层，操作组比较右缘。允许标题、目标自身省略 |

字号阶梯另由 `web/test/ui-type-scale.test.ts` 守住：`features/landing` 源码里不得出现固定的 `text-[Npx]` 或应用的 `text-2xs`；应用页现有的 13/10/9px 是历史值，不在此检查内。
