# MDNote Rust + Slint Implementation Plan

> **2026-12-23：执行顺序已由 [2026-12-23-native-rewrite-master.md](2026-12-23-native-rewrite-master.md) 取代。** 本文的功能清单、Ledger 和旧版对照方法仍然有效。

> **For agentic workers:** Use superpowers:executing-plans to implement this plan task-by-task. 用户已要求开始，直接在本会话执行，不再请求计划批准。用户要求不运行测试，以下使用编译、代码审阅和启动核对；不把这些等同于测试通过。

**Goal:** 用纯 Rust + Slint 还原 MDNote 的全部可视化编辑与视觉，兼容原有文件和功能。

**Architecture:** Rust 持有保留原始源片段的文档和编辑历史；Slint 绘制界面及文档。文本绘制与光标命中共享布局结果；输入、格式及块操作统一通过文档操作修改状态。先完成可编辑内核再扩展现有应用功能。

**Tech Stack:** Rust，Slint 1.18.1，pulldown-cmark，保真 HTML 解析，Windows 原生文本排版/输入/文件 API。

**Spec:** ../specs/2026-11-10-rust-slint-rewrite-design.md

## Global Constraints

- 直接在 `main` 工作，不创建分支或 worktree。
- 不运行测试；每个体验构建覆盖同一 EXE 并重启。
- 不嵌入 WebView、JavaScript 或 Go 服务。
- 不写用户原笔记来验证开发行为，样本使用工作区副本。
- 保留未知格式及属性，不以清除格式、源码编辑模式替代可视化编辑。
- “100%”是逐项验收目标，不作为未经验证的完成声明。

## Review Focus

1. 中文组合输入取消/确认和 emoji 删除不能破坏字素或样式。
2. 未编辑的文件及未涉及的原始片段保存后保持原样。
3. 外部更新、保存失败和关闭未保存标签不能丢失内容。
4. 排版与点击命中、选区、光标位置在相同 DPI 下必须一致。
5. 关闭标签、撤销历史和后台任务的生命周期不得无界增长。

## Task 1: 原生可编辑文档内核

Files: `slint-demo/src/document.rs`, `slint-demo/src/text.rs`, `slint-demo/src/storage.rs`, `slint-demo/src/main.rs`, `slint-demo/ui/demo.slint`, `slint-demo/Cargo.toml`。

Interfaces: `Document::parse(source)`, `Document::serialize()`, `Document::replace(selection, text)`, `Document::format(selection, format)`；`TextEngine` 提供统一文字布局、栅格化、命中和选区矩形；保存接受已加载原文作冲突基线。

- [ ] 从 Markdown/HTML 建立可编辑结构及样式，关联原始片段；不通过 DOM 全文往返重写未修改内容。
- [ ] 用 Windows DirectWrite 排版和 Direct2D/WIC 按段落缓存文本位图，命中和绘制使用同一布局。此实现选择满足设计允许的 Rust 文本栅格化方案，复用 Windows 系统能力，避免逐字符测宽近似编辑位置。
- [ ] 用 winit 公开事件接入键盘、中文 IME、鼠标选择和剪贴板；光标及选区原生绘制。
- [ ] 有界、可分组的撤销/重做；段落分合、格式切换和安全保存。
- [ ] Release 编译、查看输出、启动工作副本，记录未核对项。

## Task 2: 全部文档结构及操作

Files: `document.rs`, `text.rs`, `main.rs`, `ui/demo.slint`；按职责需要再抽取表格操作文件。

- [ ] 所有 sample 格式编辑及嵌套，沿用当前颜色、字号、间距与图标。
- [ ] 行列操作、宽度、表头、索引、合并、拆分和表格选择。
- [ ] 折叠、提示、分栏、块转换、斜杠菜单、拖拽和多块选择。
- [ ] 图片资源、链接卡片及稳定 ID；代码高亮、语法拼写标记。
- [ ] 按原版逐项核对可视化操作、静态样式及 DPI；未达到项留在清单。

## Task 3: 应用工作区与 Windows 集成

Files: `slint-demo/src/workspace.rs`, `slint-demo/src/settings.rs`, `slint-demo/src/main.rs`, `slint-demo/ui/*.slint`。

- [ ] 原版工具栏、标签、文件树、折叠侧栏、大纲、底部状态栏、设置和全部图标。
- [ ] 多标签、保存/另存/关闭保护、会话恢复、文件树操作及目录迁移。
- [ ] 搜索替换、大纲编号/导航、字数与时间、国际化、词典。
- [ ] 单实例转发、命令行/系统拖入文件、定位/系统打开、前台模式及窗口状态。
- [ ] Release 编译启动；核对当前 API 清单和原版用户操作。

## Task 4: 同步、导出、更新及正式替换

Files: `slint-demo/src/sync.rs`, `slint-demo/src/export.rs`, `slint-demo/src/update.rs`, `slint-demo/build.ps1`, existing build entry and README at final integration。

- [ ] DPAPI 配置兼容、链接/图标/图片元数据兼容。
- [ ] 三方内容指纹 WebDAV 同步、冲突副本、取消和后台任务边界。
- [ ] 静态 HTML 与可搜索文字 PDF，字体嵌入、图片及分页；原生打印。
- [ ] 当前自动更新策略、失败恢复、EXE 资源和便携发布。
- [ ] 全清单对照、视觉对照、用户明确要求后的性能及长期检查；通过后替换构建入口。

## Execution Ledger

- 2026-11-10：方案已获批准；增加 100% 可视化/视觉还原要求。用户要求开始优先于技能的二次计划确认。主分支执行；不运行测试。
- 决定：使用 DirectWrite/Direct2D/WIC 作为 Windows 文本布局与缓存栅格化后端，Slint 原生显示；编辑命中和选区复用排版，避免原 demo 按字符宽度估算。成本：需要核对 Windows 文本抗锯齿与原版的差异。
- 当前阶段：Task 1 开始。后续任务尚未实现，不以首个可编辑版本表示全量重写完成。
- 2026-11-10 首轮实现：新增 document.rs（源片段映射、行内样式、跨段操作及有界历史）、text.rs（DirectWrite 命中/排版与 Direct2D/WIC 可见区域位图）、storage.rs（写入锁、原子备份替换及冲突恢复）、app.rs（输入法、键盘、选择、剪贴板、保存与关闭确认），并接入原有 demo 的容器展示。
- 已接入段内和跨段选择/替换、段落分隔与软换行、删除/合并、批量格式及撤销；中文预编辑与提交路径分开。以上是代码实现记录，不代表已通过输入法或编辑交互测试。
- 只读审阅发现并修正：IME 预览选区偏移越界、紧凑嵌套列表被父文本编辑覆盖、未知行内属性丢失、保存比较与替换之间的竞态。保存现在保留原子替换时的实际旧版本，异常时保留可恢复文件。
- 行内粗体/删除线与标题/已完成待办的固有展示样式分离，避免编辑后把节点展示效果永久写成用户格式；代码块布局随编辑内容变化。
- 文本位图按可见区加预取范围生成，离屏释放像素，失效块移出缓存；历史上限为 256 组或约 8 MiB（包含文字与样式估算）。尚未进行内存/CPU 长时间验证，不宣称性能目标已达成。
- 目前构建：Release 编译成功，无编译警告；同一 EXE 已启动并直接查看了首屏及滚动后的格式。运行默认使用 `build/slint-workspace/format.md` 副本，没有改写 `D:\MDNote\format.md`。未运行任何测试。
- **仍在 Task 1 / Task 2 交界，不能标记全量完成**：需要继续核对真实中文 IME、所有跨结构编辑语义（标题结束换段、列表/表格边界等）及源格式往返；补齐表格合并/行列操作、图片、交互菜单、块拖拽、富文本/图片剪贴板、待办交互、折叠状态持久化。现有原版应用外壳、设置、文件树/多标签、搜索/拼写、Windows 前台模式、同步、导出和更新均尚未正式迁移。
- 2026-11-23：用户要求极简内存/CPU + 功能体验 100% 还原，确认改为 **Blitz + Slint**。新增 `blitz_view.rs`（Blitz 文档、CPU 栅格化、命中、选区、Parley 光标几何）、`blitz_app.rs`（`--blitz` 只读验证入口）、`ui/blitz.slint`；`build.rs` 从旧前端提取 CSS。Slint 改用 software 渲染器（`MDNOTE_RENDERER` 可切换对比）。依赖固定 blitz-* 0.3.0-beta.4、anyrender 0.14、anyrender_vello_cpu 0.18、parley 0.12。启动核对数据见 spec。下一步：生成与 Tiptap 相同的 DOM（任务列表、表格、图片、折叠等）；把文档模型改为驱动 Blitz DOM 并做增量更新；接入 IME/键盘编辑；移除旧 DirectWrite 绘制路径和 scraper/html5gum 重复依赖。
- 2026-11-23 第 1 步（DOM 对齐 Tiptap）：新增 `tiptap_dom.rs`，依据 frontend 节点定义与旧版导出 HTML 生成相同结构：空段落 trailingBreak、紧凑列表 tight、taskList/taskItem、toggle-list、code-block-shell（语言选择框改为同 class 的 span + SVG 箭头，Blitz 不绘制 select）、tableWrapper + colgroup、mdnote-image figure；行内空白按 ProseMirror 规则合并。Blitz 的 border-collapse 把边框排成列间隙（Chrome 计入列宽），生成时每列减 1px 抵消，单元格内容宽度与旧版一致。新增 `image_net.rs`：单后台线程读取本地图片和 data: 图片，路径规则照搬 `resolveImageSource`（Images/Pic 映射到工作区 Images）；读取或解码失败标记 `data-invalid` 显示“图片已失效”。用 format.md 副本与 `build/slint-workspace/images.md` 核对截图与布局数据；未运行测试。
- 第 1 步仍未完成：代码高亮（旧版 lowlight 的 sql/java，需产出相同 hljs class）；网络图片（随 WebDAV 的 HTTP 客户端一起加）；avif 解码；块菜单/拖拽手柄等交互装饰；与运行中的旧版逐屏对照（目前依据样式与 DOM，尚无旧版同文档截图）。
- 2026-11-24：vendor 补丁（`slint-demo/vendor/`，见其 README）：blitz-paint 按行盒片段绘制内联元素背景/边框（嵌套 mark、渐变点状下划线），fontique 在 Windows 按 DirectWrite 规则匹配字重；任务复选框改为同 class 的 span（Stylo 未实现 `appearance`）。
- 2026-11-24 代码高亮：新增 `highlight.rs`，逐步移植 highlight.js 11.11.1 核心（模式编译、可恢复多正则、关键字/relevance、零宽保护）及 sql/java/plaintext 语法；未注册语言按 lowlight.highlightAuto 规则自动识别。JS 正则的 ASCII `\w`/`\d`/`\b` 改写为显式类与前后瞻（fancy-regex）。`--hl-dump <lang> <in> <out>` 输出 token，与 frontend 中原版 lowlight 对照：10 组固定样例（含别名、自动识别、非法字符、未闭合字符串、中文标识符）及 40 组随机行组合全部逐字节一致。待旧版对照：Cascadia Code 连字跨 span 时（如 `*)`）的着色。
- 2026-11-24 旧版逐屏对照（方法）：复制 `build\bin\MDNote.exe` 为 `MDNoteRef.exe` 放到临时目录（WebView2 数据目录随 exe 名隔离），字节替换单实例端口 57391→57392，config.ini 指向副本工作区、关闭同步、`LastUpdateCheckDate` 设为当天（不联网检查更新）；设 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--disable-features=CalculateNativeWinOcclusion --disable-backgrounding-occluded-windows` 避免被遮挡时停止重绘；PrintWindow 截图、PostMessage 滚轮滚动，不抢焦点。Blitz 侧用 `MDNOTE_BLITZ_FULL` 导出整页，自动对齐后出差异图。
- 对照后已修：行内元素左右 padding/边框/外边距占位（vendor blitz-dom）；代码块关闭 Cascadia 连字；语言选择框按 Chromium menulist 定宽（最宽选项 + 内部留白、未知语言显示空白、箭头位置）；波浪线改为 Blink 式三次曲线（周期、振幅、线宽按像素拟合，从起点开始、下移“线宽+1px”、裁剪到装饰范围）；实线/双线/虚线/波浪线从取整后的基线按整像素偏移；auto 下划线位置按 Blink 截断为整数；DPI 变化时重新排版；调试导出不再死循环。format.md 全文、code.md、lig.md 除下列项外对齐到 1px 以内。
- 对照发现、尚未处理：
  1. 文字抗锯齿：旧版 WebView2 为 ClearType 子像素（彩色边缘），Vello CPU 为灰度。用户 2026-11-24 决定：保持灰度，作为已知差异记录，以后需要时再做。
  2. ~~滚动条~~ 2026-11-24 已做（绘制与占位）：溢出的 `overflow: auto` 容器在布局里预留 `round(15×dpr)` 物理像素的滚动条空间（多轮布局直至稳定），按 Chromium Fluent 绘制（轨道 #FCFCFC、滑块/箭头 #8B8B8B 或 `scrollbar-color`，箭头用 Segoe Fluent Icons U+EDD9–EDDC，几何按 WebView2 像素测得）。编辑区竖向滚动条由 BlitzView 画在同一帧，内容溢出时正文宽度扣掉 23 物理像素（150%）。表格、代码块文档、format.md 各屏的滑块、箭头、轨道与旧版逐行一致。
  - 2026-11-24 编辑区滚动条交互：在旧版副本里用 PostMessage 点击/拖动测得：悬停的单个部件（某个箭头或滑块）变 #636363，按下/拖动时保持 #8B8B8B，形状不变；箭头单击 = 40 CSS px（Chromium 行步长），轨道单击 = 87.5% 视口；按住先等 250 ms 再每 50 ms 重复（Chromium 常量，未能精确测，模拟消息的按住时长不可控）。新版已实现并用同样方法验证（滑块位移与计算一致）。WebView2 的 CDP 调试端口需写 HKCU 策略键才能开启，已被权限拦截，未做。
  - 2026-11-24 更正与补全：上条"按下保持原色"是测量假象（模拟按下前部件尚未进入悬停态）。先单击一次使其悬停再按下，测得：按下/拖动的部件显示 #636363，且按下的箭头缩小为字号 `round(粗细×8/15)`（150% 下 12，中心不变）；轨道按下无变化。`scrollbar-color` 自定义色（表格 rgba(55,53,47,.28)/transparent）：滑块悬停/按下都不变色；箭头悬停/按下变 #5D5B56（滑块色去透明后向白混 48/255），按下同样缩小。文档内滚动条（表格）已支持悬停、按下、箭头/轨道步进与连按、拖动滑块；横向滚轮与 Shift+滚轮滚动指针下最内层可横向滚动的容器。新版验证：表格箭头按下/悬停的形状与颜色和旧版逐像素一致（#5D5B56）；拖动 40 逻辑 px 滑块移 60 物理 px。
  - 新增调试开关 `MDNOTE_BLITZ_POS`（窗口位置，可放屏幕外）与 `MDNOTE_BLITZ_SCRIPT`（脚本化指针/滚轮输入 + 导出帧），验证不依赖也不打扰真实鼠标。
  - 尚缺：滚动平滑动画（旧版滚轮/箭头/轨道均有动画，新版目前瞬移）；文档内竖向滚动容器的滚轮链（目前文档内无此类容器）。
  - 同轮修正：合并边框表格的单元格边框被重复计算（行高多约 2px）；布局取整从整 CSS 像素改为物理像素（按 LayoutUnit 1/64 截断后四舍五入），1px 细线不再跨两行发虚，文字仍按亚像素位置绘制；缩放比变化时重新层叠（边框宽度按物理像素取整）；合并边框线按表格未取整位置逐条取整；旧版 `30vh` 底部留白按整个 WebView 高度（标题栏以下）计算，新增 `set_css_viewport_height`（正式外壳需传入窗口标题栏以下的高度，验证入口用 `MDNOTE_BLITZ_VH`）；补上 Tiptap 3 TrailingNode（末块不是段落时补空段落）。
  3. 行基线小数位：Blink 在 Windows 上取整 ascent/descent 计算行盒，Parley 用浮点；字形取整后一致，但波浪线在个别行差 1px。
  4. 行内占位盒是断行机会（Chromium 的 padding 不是）。
  5. 链接卡片尺寸差约 1px。
  6. 个别分栏边线/文字在 .5 像素边界处与旧版差 1px（Chromium 全程用 LayoutUnit 定点运算，Taffy 为 f32）。
- 第 1 步剩余：网络图片、avif、块菜单/拖拽手柄等交互装饰、滚动条交互、上述对照问题。
- **100% 视觉和行为验收尚未完成**：目前仍为原生编辑内核开发界面，不能称为原版 UI 的完整还原，也不能以已接受的只读 demo 代替正式验收。下一阶段继续这些既有授权事项，无需重新批准重写。

### 2026-12-23 主方案阶段 1（任务 1–6）

代码已完成；真机输入法检查和多显示器缩放检查**未验证**，阶段 1 待用户确认。

- 任务 1：`html_parser_provider` 已设置；命中按文档坐标计算；缩放改由 `ScaleFactorChanged` 触发，周期定时器已删除。
- 任务 2/3：`blocks.rs`（块模型、Splice、撤销）、`markdown_out.rs`（写回）。未改的块逐字节保留；改过的块依次尝试 Markdown、内嵌标签、HTML 块，读回一致才采用，整篇写盘前再校验一次。带未知属性、空链接等模型装不下的内容整块只读。新入口只允许写 `build/slint-workspace` 和临时目录。
- 任务 4：`BlitzView::apply` 只更新受影响的节点。`MDNOTE_VERIFY_LAYOUT=1` 时每次编辑后与重新构建的页面比较。
- 任务 5：键盘、鼠标选区、输入法组合、剪贴板、关闭确认。
- 任务 6：重绘合并到 `RedrawRequested`，直接画进 Slint 的缓冲。
- 修掉的旧问题：① 每帧没有 `reset()`，历史各帧一直在重画，越用越慢、内存一直涨；② Blitz 上游剔除算错位置，视口上方的元素从不剔除（vendor 补丁）；③ 段首全角空格被吃掉；④ 硬换行后多一个空格；⑤ 单个 `~` 被当成删除线。
- 照旧版保留的行为：元素后紧跟的软换行被直接删除（`**a**` 换行 `b` 显示为 ab）。

验证（`slint-demo/test.ps1`，19 项通过，随机测试另以 8 倍轮数跑过）：逐字节往返（含 CRLF/BOM/空文件）、随机编辑全撤销/全重做、随机 3.2 万段写回、随机 4000 次编辑的增量排版（误差 ≤0.01 px）、滚动绘制与整页绘制一致（抗锯齿差 ≤2/255）。`tools/check-markdown-it.cjs` 用旧版的 markdown-it 重读这 3.2 万段：最初 147 段读法不同（`~~`/`**` 紧邻标点或空格），改为严格按 CommonMark 判定后为 0。2.5 隔离副本打开新程序保存的文件，显示一致。真实窗口消息（投递到测试窗口）下点击、输入、回车、退格、保存、未保存关闭拦截有效。Codex 只读审查提出 10 项，已全部处理。

实测（900×700 逻辑像素，150% 缩放）：

| 项目 | 目标 | 结果 |
| --- | --- | --- |
| 1000 块，按键到画面 95% | ≤16 ms | 6.6 ms（文末 5.6 ms） |
| 1000 块，回车拆段 95% | ≤25 ms | 11.9 ms |
| 失焦空闲 CPU | ≈0 | 45 秒 0 ms（同一计数器的输入对照：10 秒 344 ms） |
| 连续输入内存 | 平稳 | 6000 次按键（10 分钟的量，压缩到约 45 秒）18–25 MB，无增长；未实际跑满 10 分钟 |
| format.md 私有内存 | 实测 | 35 MB、1 个进程；2.5 为 351 MB、7 个进程 |

"按键到画面"从处理按键算起，到新画面交给 Slint 为止，不含 Slint 贴图和系统合成。2.5 的内存含完整界面（目录树、工具栏、大纲），新程序目前只有编辑区，后续会增加。

未解决/未验证：

- 微软拼音等真实输入法、候选框位置：未验证（只有脚本模拟）。
- 不同缩放比显示器之间拖动窗口：未验证。
- 列表、表格、代码块、折叠块、图片仍只读（阶段 2）；波浪线、重点下划线、颜色没有入口（阶段 2 工具栏）。
- 粘贴外来内容按纯文本处理，不解析 Markdown（旧版会解析），留到阶段 2。

输入法检查表（用 `build/slint-workspace` 里的副本）：

- [ ] 微软拼音输入，组合文字有下划线，候选框紧跟光标
- [ ] 长句逐词选字；组合中左右移动、退格
- [ ] Esc 取消组合，原文不变；组合中点击别处或切换窗口，不残留、不重复
- [ ] 选中一段文字后直接输入中文，正确替换；Ctrl+Z 一步还原
- [ ] 在段首、段中、段尾、加粗文字内、标题内输入
- [ ] 滚动后、窗口移动后、换到另一缩放比的显示器后，候选框位置正确
- [ ] 中英文切换、全角标点、Win+. 表情

### 2026-12-23 主方案阶段 2 起（连续开发）

用户指示：阶段之间不再停下等确认，全部实现并自查通过后一次性验收；验收前不推送。部分独立模块由 Codex 和 agy 编写，合并前逐个审查并由主线重跑测试。

已合并到 `slint-demo/core`（25 项测试通过）：界面文案、拼写检查、自动更新、Windows 集成、配置、文件树操作、文件图标、链接 ID、图片保存与清理。未验证：两个真实磁盘之间的目录迁移、系统对话框、打开默认程序、可见窗口的前台模式。

与 2.5 有意不同（防止丢数据）：配置原子写入并保留未知键；链接/图标登记文件损坏时报错，不再当作空表覆盖；图片清理忽略大小写并识别编码后的引用；外部文档连同所在文件夹都不存在时中止清理（可能是磁盘未连接）；跨盘移动在删除源文件前再比较一次内容。

阶段 2 任务：

- [ ] 2.1 块模型改为树（子树共享、顶层 Splice），视图按树增量更新
- [ ] 2.2 列表、待办：回车、Tab/Shift+Tab、退格、删除、相邻列表合并
- [ ] 2.3 引用、分隔线、代码块（语言选择、高亮、缩进）
- [ ] 2.4 折叠、提示块、分栏
- [ ] 2.5 图片（选中、宽度、居中、右键菜单、粘贴保存）
- [ ] 2.6 链接、页面/文件卡片、@ 提及
- [ ] 2.7 斜杠菜单、手柄、拖拽、块转换、多选、选区工具栏、颜色
- [ ] 2.8 标点配对与全角快捷输入；剪贴板（富文本、Markdown、图片、表格）
- [ ] 每支持一种就移出只读名单，并把往返、随机编辑、增量排版测试扩展到该种块及三层以上嵌套
