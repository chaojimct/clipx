# clipx 技术架构

> 状态：v2.4 · 2026-12-21 · 对应版本 **v0.10.47**，数据库 schema **v13**。配套：[PRD.md](PRD.md)、[INTERACTIONS.md](INTERACTIONS.md)、[ROADMAP.md](ROADMAP.md)。

## 1. 总体结构

单进程、单仓库、Cargo workspace（**15 crate**）。核心技术栈：**Rust 2021 + GPUI（gpui-kit 0.9.1）+ SQLite（rusqlite bundled，WAL + FTS5）**。Windows 通过 Win32 / UIA / TSF 完成全局输入、光标定位与粘贴合成；macOS 通过 AppKit / CGEventTap / AX / Vision / Spotlight / Touch ID 做同语义对位；Linux 目前为构建骨架。

```
clipx/
├── crates/
│   ├── clipx-core/       纯库：条目模型、去重、搜索语义、拼音、容量与配置
│   ├── clipx-store/      SQLite（WAL + FTS5）、keyset 分页、迁移、WPF 历史导入
│   ├── clipx-monitor/    剪贴板监听（Windows 事件驱动 / macOS changeCount 轮询）
│   ├── clipx-ocr/        OCR trait、引擎选择、有界队列（Windows Media/RapidOCR；macOS Vision）
│   ├── clipx-doc/        共享单文件预览加载（load_file_preview：图片 WIC/`image` 解码 + 富文档/文本/元数据卡 + 格式矩阵），纯库无 UI
│   ├── xdoc-model/       文档解析/版式模型 + PDF 跨平台页面光栅（docx/xlsx/pptx/markdown/odf/msg/csv/pdf；无 UI 依赖）
│   ├── xdoc-gpui/        GPUI 文档渲染组件（docx/markdown/pptx/xlsx/pdf + 可选中文字；主题与图片解码由宿主注入）
│   ├── findx2-pinyin/    xdoc-model 依赖的拼音检索库
│   ├── clipx-everything/ 全盘检索：Windows Everything WM_COPYDATA / macOS Spotlight `mdfind`
│   ├── clipx-filejump/   文件对话框跳转采集/注入调度（Windows / macOS 后端）
│   ├── clipx-jump/       跨平台 reveal / open_path
│   ├── clipx-tsf/        x64/x86 TSF 光标信标 DLL（clipx_caret_beacon*.dll，仅 Windows）
│   ├── clipx-host/       输入增强 runtime 底座：quirks 表、窄腰模型、平台 trait 骨架
│   ├── clipx-vault/      Bitwarden/Vaultwarden 只读填充（bw CLI 封装）
│   └── clipx-app/        GPUI UI、托盘/菜单栏、热键、逻辑状态机与平台装配
├── native/ShellNavigate/  Windows 文件对话框路径注入原生 DLL（x64 / x86）
├── scripts/              clipx.iss（Windows 安装包）、build_macos.sh（macOS bundle+dmg）
├── docs/                 文档集
└── .github/workflows/    ci.yml（三平台测试 + 交叉检查） / release.yml（tag 发版）
```

### 依赖分层与纪律

| Crate | 依赖边界 | 职责 |
|---|---|---|
| clipx-core | 不依赖平台 crate、UI、store | 纯逻辑与模型，可三平台单测 |
| clipx-host | 仅依赖 core；零新增常驻依赖 | 按应用 quirks 数据化、`KeySource`/`Paste`/`Popup`/`Dialog` trait 骨架、内部窄腰模型 |
| clipx-store | core + rusqlite | 单写线程、表结构/迁移、分页与搜索 SQL、WPF 历史读取 |
| clipx-monitor | core；平台 crate 隔离 | 剪贴板采集事件流 |
| clipx-ocr | core；平台引擎在 cfg/feature 后 | 引擎抽象、队列线程、模型/引擎降级 |
| clipx-doc | core + xdoc-model；纯 Rust 解析依赖 + Windows 下 WIC（cfg(windows)） | 三端唯一预览加载层：`load_file_preview(path, max_image_width)` 统一做图片（WIC 边解边缩 / `image` 回退）与富文档/文本/目录/元数据卡分派；`SUPPORTED_EXTS` 完整预览格式矩阵、`FALLBACK_EXTS` 仅在无既有预览器时接入的文件信息卡兜底扩展名；富预览调度（模型或文本/元数据卡）、类型嗅探，不进 FTS |
| xdoc-model | 纯解析/光栅库；无 UI 依赖（feature `docx/xlsx/pptx/markdown/csv/odf/msg/text/pdf/pinyin` 均启用；`pdf` 为纯 Rust `hayro`，MSRV 1.92） | 结构化模型：`DocxDoc` / `Workbook` / `Deck` / `MdDoc`（PPT 备注过滤日期/页码/页眉/页脚占位符）；`pdf::PdfDocument` 页面光栅（RGBA/PNG，Send+Sync，CJK 系统字体回退）；流式文件解析，可跨线程 |
| xdoc-gpui | `gpui-kit =0.9.1` + xdoc-model；默认 feature `pdf` | 文档渲染：docx/md 单块渲染、pptx 绝对坐标版式（`render_pptx_deck` / 单页 `render_pptx_slide`：背景/母版装饰/形状/图片裁切旋转翻转/表格/组合/文本，备注独立块在下，旧 `.ppt` 回退文字流）、xlsx 虚拟表格（列宽估算预截断 + 格浮层 occlude，浮层正文可拖选）、PDF 单页纸张样式；`SelectableStyledText`（`selectable.rs`）把正文接入 `gpui_kit::base::TextSelection` 窗口选区；`DocTheme` / `ImageProvider`（含 `image_box` 裁切/旋转/翻转钩子）宿主注入 |
| findx2-pinyin | 无 UI 依赖 | xdoc-model 的拼音匹配依赖 |
| clipx-vault | core；serde_json + zeroize；外部 `bw` | 只读会话与搜索/get，缺失即降级 |
| clipx-tsf | windows（仅 Windows 编译为 DLL） | 宿主进程内 TSF 观察者，写共享内存光标矩形 |
| clipx-everything / clipx-filejump / clipx-jump | 平台/无 UI 依赖 | 全盘检索、文件对话框跳转、open/reveal |
| clipx-app | 以上全部 + gpui-kit + windows 0.59 / objc2 等 | 薄壳装配、平台 UI 后端与全部交互逻辑 |

设计原则：**core 与 UI 分离**；**平台差异收在 crate / cfg 后**；**按应用特判必须进 quirks 表**；**常驻零增长**。

## 2. 关键技术决策（现行）

| 主题 | 决策 | 说明 |
|---|---|---|
| GUI | **GPUI（gpui-kit 0.9.1）** | 原生 GPU 渲染；主弹窗、设置、行内补全卡片、队列 HUD、文件跳转、快速查找、密码库弹层均为独立无焦点/浮层窗口。 |
| 无焦点交互 | 主面板不抢焦点 | Windows：`WS_EX_NOACTIVATE \| WS_EX_TOOLWINDOW` + `WH_KEYBOARD_LL`；macOS：AppKit NSWindow `orderFrontRegardless` + 浮动层级 + `CGEventTap` 主动 tap；输入由统一 `keymap.rs` 路由，不依赖窗口焦点。 |
| 剪贴板监听 | `clipboard-rs 0.3.5` + 自建平台抽象 | Windows `WM_CLIPBOARDUPDATE` 事件驱动；macOS changeCount 轮询；采集使用一次 `OpenClipboard` 原子快照。 |
| 存储 | SQLite（bundled）+ WAL + FTS5 | 本地单文件，免系统依赖；列表查询永不触碰图片大字段。 |
| 搜索与排序 | LIKE 子串 + FTS5 前缀 + 融合排序位域 | 拼音 blob v2（全拼/首字母/次读音，音节级模糊归一）存 `payload_search` 窄表，触发器同步；排序维度 pinned / match / affinity / freq / recency 打包 `u64` 位域。 |
| 分页 | 时间序 keyset（游标 `(pinned, created_ms, id)`） | 索引 `idx_entries_time_id` 支撑深页；搜索/排序/分页下推 store（schema v12 完成；v13 增加文件图片 OCR 表）。 |
| OCR | Windows：Media OCR + RapidOCR ONNX（`ocr-rapid` 默认开）；macOS：Vision | 精度引擎优先，失败/缺模型回退 Media OCR；模型下载到 `Data/ocr-models/`（约 32MB，SHA256 校验）。macOS 用 `VNRecognizeTextRequest`（accurate，zh-Hans/zh-Hant/en-US）+ `boundingBoxForRange:` 词框。`OcrJob::Entry` 处理剪贴板图片条目；`OcrJob::FileImage` 处理 Files 条目内图片文件（磁盘读取、≤96 MB、逐文件 `file_ocr` 行，空结果存 `[]`），结果按 `file_paths_json` 顺序聚合回 `payloads.ocr_text`/`pinyin_blob` 供搜索。 |
| 文档预览 | `clipx-doc` + `xdoc-model` / `xdoc-gpui`（自 FindX 抽库迁入） | **worker 线程解析**，不进 FTS、不缓存文档模型。富模型：docx/doc/odt/ott/msg → `DocxDoc`；xlsx/xlsm（`parse_fast` 首屏秒开，随后后台线程 `parse_full` 整表补全并推送同 gen `PreviewReady`）/xls/ods/ots/csv/tsv → `Workbook`；pptx/ppt/odp/otp → `Deck`（pptx 首屏 `parse_deck_any_fast` 只解析前 3 页并标记 `Deck::truncated` / `total_slides`，随后后台线程 `pptx_full_preview` 完整 `parse_deck_any` 并推送同 gen `PreviewReady`）；md/markdown/mdown → `MdDoc`；RTF 走 xdoc-model 文本摘录；PDF 走 `xdoc-model::pdf`（纯 Rust `hayro` 跨平台页面光栅，不打包 pdfium），并保留 `pdf-extract` 文本摘录/信息栏；超过 64 MB 的 PDF 仍降级元数据卡。上限 64 MB（Markdown 16 MB），失败/超限降级元数据卡。`xdoc_model::pdf::PdfDocument::extract_text_lines(page)` 用 hayro 文本绘制回调生成归一化 `PdfTextLine`/`PdfTextWord`，供 PDF 预览选词/框选与「复制选区」。UI 在 `PreviewFloat` 原生渲染：docx/markdown 按块虚拟滚动 + 细滚动条，xlsx 虚拟网格 + 多表标签/选中格 + 横向滚动（`render_sheet_progressive` 按 `total_rows` 展开滚动条，未加载行先显示占位，后台整表就绪后原位替换），pptx 用 `gpui_kit::list` 按页虚拟滚动（`render_pptx_slide` 单页按 `width_pt`/`height_pt` 缩放：背景、layout/master 装饰对象、形状、图片裁切/90°旋转/翻转、表格、组合、文本占位符与文本；备注过滤日期/页码/页眉页脚占位符后显示在卡片下方独立块，旧 `.ppt` 无 layout 时回退文字流），首屏未解析页显示等宽高比占位卡片「第 N 页 / 正在后台加载…」，完整 Deck 到达后原位替换并保持当前滚动页；右侧 10px 细滚动条；PDF 白底纸张单页 + 顶栏 `‹ 上一页 / 第 N / M 页 / 下一页 ›` + 长页纵向滚动；PDF 首页在解析 worker 预热进 `PdfPreview`，翻页在 UI 线程同步调用 `render_page` 并缓存单页 `RenderImage`；docx 内嵌图片按 key 解码缓存、最大边 1600px；富文档默认宽 520。多文件切换条文件名单行省略、页码独立行，可见 chip 按剩余宽度动态加宽（上限 168px）。正文文字经 `SelectableStyledText` 接入窗口选区（拖选高亮/双击选词），xlsx 用 `fit_sheet_cell_text` 按估算宽度预截断使选区索引与可见文本一致，格浮层 `.occlude()` 防止事件穿透且浮层正文使用 `SelectableStyledText` 独立文档序可拖选；顶栏在有选区时显示「复制选区」，`PreviewFloat` 每帧缓存窗口选区文本并同步 `keyboard_hook` 选区缓存供 `copy_doc_text` 鼠标按下清空选区后回退及 `Ctrl+C` 钩子接管，`PreviewDocCopied` / `Ctrl+C` 钩子统一写剪贴板并入库。 |
| 文档预览数据流 | `load_files_preview_at` / `load_space_file_preview` → `clipx_doc::load_file_preview` → `PreviewReady { doc, doc_path, file_paths, file_idx, gallery }` | 主面板剪贴板预览、资源管理器空格预览、预览窗格三端共用 `clipx_doc::load_file_preview`：图片统一走 WIC（失败回退 `image` crate）边解边缩，其余走 `clipx_doc::preview_rich` 得到 `RichDoc`（`Arc` 包裹、跨线程 Send+Sync）；`PreviewReady` 入 `PreviewData`，随 `PopupFrame`/`UiBundle` 送到 `gpui_popup::PreviewFloat`；Files 条目多文件时 `preview_file_paths` / `preview_gallery` / `preview_file_idx` 驱动缩略图条与逐文件切换（`dispatch_preview_load_at` / `preview_show_file_index`），`doc_path` 变化时重置滚动/工作表选中/PDF 页码/选区/图片缓存。资源管理器预览窗格经 `explorer_pane` 桥接进入 `space_preview` 加载通道（`open_pane`，与空格预览分开的 `PANE_TX`/`PANE_GEN`），发送带 `PaneDock` 的 `SpaceFrame` 到独立的窗格 `PreviewFloat` 窗口渲染；大 xlsx/pptx 首屏后由独立线程补全并同 gen 原位替换。空格预览使用自己的 `PreviewFloat` 窗口、通道（`GPUI_TX`/`SPACE_GEN`）与 watcher，打开/关闭不会清空窗格状态，两者可同时显示；窗格更新置顶时会自动把可见的空格浮窗抬回最上层。 |
| 浮窗定位（Win） | TSF 信标 + 通用回退链 | x64/x86 两个 `clipx_caret_beacon` DLL 注入宿主读取 `ITfContextView::GetTextExt`；共享内存协议 `Local\clipx-tsf-caret`（64 槽环 + 控制块）；通用 UIA/光标/几何回退。 |
| 浮窗定位（mac） | AX 辅助功能 | `mac_ax.rs` 以 `AXUIElement` 直调承担 UIA 角色：行内补全用 `AXBoundsForRange`，密码框 `AXSecureTextField`，坐标统一 CG 全局坐标（左上原点），落窗前换 AppKit。 |
| 粘贴 | 写剪贴板 + 模拟粘贴 | Windows：`SendInput` Ctrl+V（可配 Shift+Insert 等）、高 IL 降级提示、Explorer/桌面落文件；macOS：`CGEvent` Cmd+V/粘贴键，AXValue 直填密码框。`ClipboardGate` 防自环。 |
| 热键/状态栏 | Windows 托盘 + global-hotkey；macOS 菜单栏状态项 + CGEventTap | Windows 自启走计划任务 XML；macOS 自启登录项（plist/LaunchAgents）。 |
| 全盘检索 | Windows Everything WM_COPYDATA / FindX；macOS Spotlight | mac 侧 `mdfind` + `kMDItemFSName` 通配，`parent:` 用 `read_dir`，单次 200–400ms，预算下限 1.5s。 |
| 密码库 | `clipx-vault` + `bw` CLI | 只读集成不建库；会话 key `Zeroizing`、输出上限/超时 kill；Windows Hello（DPAPI 保护会话）与 macOS Touch ID（`LAContext` + 钥匙串存会话）提供快速解锁。 |
| 版本发布 | tag `v*` 触发 CI | Windows 安装包 + 便携 zip（含 DLL/TSF/DirectML）、macOS ad-hoc 签名 dmg（`scripts/build_macos.sh`）、Linux deb/tar；单测三平台矩阵 + 交叉检查。 |

## 3. `clipx-app` 模块地图

| 层 | 模块 | 职责 |
|---|---|---|
| 入口与装配 | `main.rs` | 单实例、数据目录、热键注册/事件循环、CLI（`--import-wpf`/`--anchor-probe` 等）、模块组装与平台分支 |
| 核心逻辑 | `logic.rs` | 应用状态机（最大模块）：采集入库、搜索/选中、队列、粘贴推进、行内/HUD 同步、锚点选择、密码库流程、事件分发 |
| UI（GPUI） | `gpui_popup.rs` | 主面板：列表/平铺、预览（文本/图片/OCR/文件图片 OCR/多文件缩略条切换/富文档 `render_rich_body`/文本选区与 PDF 文本层选区）、搜索框、分段控件、外观 token（`Pal`） |
| | `gpui_settings.rs` / `section.rs` | 设置窗与分组定义（`clipboard` / `search` / `regular` / `filejump` / `qf` / `inline` / `ocr` / `vault` / `shellpreview` / `spacepreview` / `advanced` / `about`） |
| 系统预览插件 | `preview_plugins.rs` / `space_preview.rs` / `explorer_pane.rs` / `explorer_shell.rs` | 两个设置插件的启停与状态：`IPreviewHandler` 注册/反注册（HKCU 扩展名 + ProgID 映射备份恢复）、占用检测（含默认 ProgID / UserChoice 预览器）；空格预览的通道/后台加载/90ms 前台 watcher/自动收起/按内容自适应的浮窗尺寸；`explorer_pane.rs` 隐藏桥窗口（`ClipxExplorerPaneBridge`，放行 `WM_COPYDATA`）接收 `prevhost` 中处理器的 `SHOW/HIDE`，转给 `space_preview::open_pane`，由独立的窗格 `PreviewFloat` 窗口复用同一 `xdoc-gpui` 渲染引擎与全局 Acrylic/Glass 窗格材质，以 25ms watcher 跟踪子窗口矩形、DPI、所属 Explorer 是否最小化及回到前台（隐藏式预览宿主不要求子窗 `IsWindowVisible`；窗格非置顶并插在所属 Explorer 正上方，不随前台切换隐藏）；读取资源管理器当前选中文件（`selected_files_for_frame`） |
| | `crates/clipx-preview-handler` | 资源管理器预览窗格 COM DLL（`clipx_preview_handler.dll`）：首选通过 `pane_bridge` 把（窗格子窗口句柄、顶层 owner 窗口、文件路径）经 `WM_COPYDATA` 发给主进程隐藏桥，由主进程独立的窗格 `PreviewFloat` 窗口（`xdoc-gpui`）在同一位置渲染，与空格/剪贴板预览同一引擎同一画面且可与空格预览同时显示；主进程未运行或桥不可用时回退内置 GDI 渲染（单文件加载复用共享 `clipx_doc::load_file_preview`，把 `RichDoc` 映射成 GDI 流式块、双缓冲绘制、按最小可读列宽分配表格列宽）；仅 `IInitializeWithFile` 按路径初始化与导出注册函数（不实现 `IInitializeWithStream`：prevhost 低完整性写临时目录失败会导致 Office Zip 预览报错）；CLSID 注册 `AppID={6d2b5079-2f0b-48dd-ab7f-97cec514d30b}` 由 `prevhost.exe` 加载，不进入 `explorer.exe` 进程；CLSID 同步写 `DisableLowILProcessIsolation=1`（HKCU + 尝试 HKLM，Explorer 只采纳 HKLM）退出低完整性隔离，使 `prevhost` 可访问 Explorer 父窗口句柄；兼容 Shell 先给零矩形 `SetWindow` 后立刻 `DoPreview` 的调用顺序（父窗口有效即先建 1×1 子窗口，真实矩形到达后再 `set_rect`，父窗口暂无效则记 pending 延迟创建） |
| | `gpui_inline.rs` / `inline.rs` | 行内补全卡片渲染与帧模型（`InlineFrame`、`beside_hud`、`follow_anim`） |
| | `gpui_queue_hud.rs` / `queue_hud.rs` | 队列 HUD 胶囊渲染/点击与显示条件、落位模型（`QueueHudFrame`） |
| | `gpui_float.rs` / `follow_anim.rs` | 浮窗窗口管理（show/hide/prepare/set_pos）与平滑跟随插值动画（150ms 三次缓出、代际取消）；`gpui_float` 内含 mac 窗口适配 |
| | `gpui_filejump.rs` / `gpui_quickfind.rs` | 文件对话框跳转列表、快速查找浮层 |
| | `gpui_vault_dialog.rs` / `gpui_vaultfill.rs` / `gpui_vaultkey.rs` | 密码库登录/解锁弹窗、`bw ` 搜索列表与快捷选择 |
| 输入（Win） | `keyboard_hook.rs` / `keymap.rs` / `gesture.rs` / `modifier.rs` | 低级键盘钩子与事件流；统一键映射/可见按键级别/手势仲裁；Win+V 接管期间非 V 组合由串行注入线程合成完整有序 Win 组合（不放行物理键与补发 Win↓ 竞速），Alt/Win 呼出修饰键断链不依赖 RegisterHotKey 注册状态并在钩子匹配呼出键时当场武装 |
| | `mouse_hook.rs` | 全局鼠标钩子：点击落点、拖选（≥4px）/双击选词手势戳、最近点击时间戳 |
| 输入/窗口（mac） | `keyboard_hook_mac.rs` / `mouse_hook_mac.rs` | 会话级主动 `CGEventTap`（普通键吞 down 必吞 up、修饰键放行只记账、Cmd 映射 Ctrl 重路由）；listen-only 鼠标 tap 判断外部点击关闭（按在屏窗口矩形） |
| | `mac_win.rs` / `mac_ax.rs` / `mac_filejump.rs` | AppKit NSWindow 显隐/层级/落位、菜单栏状态项；AX 公共层（面板识别、Finder 目录、光标框、密码框）；文件对话框 `Cmd+Shift+G` 跳转后端 |
| 定位与窗口（Win） | `win_popup.rs` | 工作区/DPI 查询、光标/UIA/TSF 锚点解析、`inline_rect_beside_hud`、`queue_hud_rect`、输入法候选窗避让、选区手势前台判断、TSF 坐标归一化、窗口查找与消息 |
| | `tsf_caret.rs` / `tsf_inject.rs` / `tsf_activate.rs` | 读取共享内存 TSF 结果、x64/x86 信标注入与预热、激活控制；`cancel_seq` 结束组字请求 |
| 粘贴 | `paste.rs` | 写剪贴板（文本/HTML/图片/文件）、粘贴模式与按键模拟、ClipboardGate、UIPI 高完整性检测、Explorer/桌面落文件、macOS Cmd+V / AX 直填 |
| 采集与历史 | `main.rs`/`logic.rs` + `clipx-monitor` | 监听线程 → 入库 → UI 事件；OCR 工作线程回填；`system_history.rs` 系统历史切换修复；`wpf_import.rs`/`legacy_wpf.rs` 老库导入与遗留状态检测（Windows） |
| 搜索/扩展 | `clipx-everything`（含 `spotlight.rs`） / `filejump.rs` / `explorer_quickfind.rs` / `explorer_shell.rs` / `plugin.rs` | Everything/Spotlight/FindX 查询、对话框候选采集、资源管理器快速查找钩子与内部插件事件收口 |
| 密码库 | `vault_*.rs` / `hello.rs` / `bw_pack.rs` | 通过 `clipx-vault` 登录/解锁/同步/搜索/填充；Windows Hello（DPAPI）与 macOS Touch ID（钥匙串）快速解锁；内建 `bw` 下载 |
| 设置/系统 | `settings.rs` / `settings_win.rs` | `Settings` JSON 模型、默认值、持久化和平台关联（热键、自启等） |
| 其他 | `tray.rs` / `autostart.rs` / `update.rs` / `link_meta.rs` / `edit.rs` / `policy.rs` / `ux_status.rs` / `sys_notify.rs` / `ocr_pack.rs` / `wic.rs` | 托盘/菜单栏、自启、更新检查/自动更新、链接标题抓取、文本编辑、策略/敏感门控、状态提示、通知、OCR 模型包、图像编解码 |

## 4. 数据流与线程模型

```
剪贴板 OS 事件
   │  clipx-monitor（Windows 事件 / macOS changeCount 轮询）
   ▼  mpsc channel
clipx-core（去重 blake3 / 格式判定 / 容量策略）
   │  单写者写入
   ▼
clipx-store（entries 元数据 + payloads 载荷 + entries_fts + payload_search）
   │  broadcast/mpsc 事件
   ▼
clipx-app（GPUI 逻辑/UI 线程增量刷新，分页只取当前页 preview + 缩略图）

图片条目 ──► clipx-ocr 有界队列 ──► ocr_text/ocr_boxes 回填 store ──► UI 刷新
Files 条目内图片 ──► OcrJob::FileImage ──► file_ocr 行（逐文件）──► 聚合 payloads.ocr_text / pinyin_blob ──► UI/搜索刷新

Enter/队列粘贴 ──► ClipboardGate 置位 ──► 写剪贴板 ──► 模拟 Ctrl+V/Cmd+V ──► Gate 复位
```

- **monitor 线程**：平台监听，只发事件。
- **store 单写者线程**：mpsc 串行化写入/查询，避免跨线程共享连接与锁竞争。
- **OCR 工作线程**：有界队列、即用即释；大图先等比缩到引擎上限。
- **UI/逻辑线程**：GPUI 事件循环；异步采集/探测结果以事件回投。
- **探测与慢操作**：UIA/TSF/AX/Everything/Spotlight/密码库 CLI 均有超时、TTL 缓存或后台线程，不阻塞按键路径；Windows 端 UIA 锚点探测成功后有 250ms 复用窗口；mac 端键盘 tap 回调里禁止 AX 调用（前台态由 120ms 观察线程写原子量）。

channel 约定：worker 持 Sender，消费侧持 Receiver；状态机集中在逻辑层，不用共享 Mutex 跨线程改 UI 状态。

## 5. 数据库设计（schema v13）

```sql
PRAGMA user_version = 13;

-- 元数据表：列表页只查这张
CREATE TABLE entries (
  id           INTEGER PRIMARY KEY,
  kind         INTEGER NOT NULL,          -- 0=text 1=image 2=files 3=richtext
  preview      TEXT NOT NULL,
  content_hash TEXT NOT NULL,             -- blake3 去重
  pinned       INTEGER NOT NULL DEFAULT 0,
  ocr_state    INTEGER NOT NULL DEFAULT 0,-- 0=未做 1=进行中 2=完成
  created_ms   INTEGER NOT NULL,
  source_app   TEXT NOT NULL DEFAULT '',
  use_count    INTEGER NOT NULL DEFAULT 0,
  last_used_ms INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX idx_entries_hash ON entries(content_hash);
CREATE INDEX idx_entries_order ON entries(pinned DESC, created_ms DESC);
CREATE INDEX idx_entries_fusion ON entries(pinned DESC, use_count DESC, created_ms DESC);
-- v12：时间序 keyset 翻页
CREATE INDEX idx_entries_time_id ON entries(pinned DESC, created_ms DESC, id DESC);

-- 载荷表：按需加载，用后释放
CREATE TABLE payloads (
  entry_id        INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
  full_text       TEXT,
  html            TEXT,
  image_blob      BLOB,
  image_w         INTEGER,
  image_h         INTEGER,
  image_mime      TEXT,
  thumb_blob      BLOB,
  thumb_w         INTEGER,
  thumb_h         INTEGER,
  file_paths_json TEXT,
  pinyin_blob     TEXT,                   -- v11：主次读音全拼/首字母 + 模糊归一
  ocr_text        TEXT,
  ocr_boxes       TEXT                    -- OCR 行/词框 JSON（归一化坐标）
);

CREATE VIRTUAL TABLE entries_fts USING fts5(entry_id UNINDEXED, text, ocr);

-- v13：文件条目内图片逐文件 OCR（一个 Files 条目可含多张图，各自独立状态/文本/行框）
CREATE TABLE file_ocr (
  entry_id   INTEGER NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
  path       TEXT NOT NULL,
  state      INTEGER NOT NULL DEFAULT 0,   -- 0=未做 1=进行中 2=完成 3=失败
  text       TEXT,
  boxes      TEXT,                         -- OCR 行/词框 JSON（归一化坐标）
  updated_ms INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (entry_id, path)
);
CREATE INDEX idx_file_ocr_state ON file_ocr(state, entry_id);

-- 检索窄表（v8）：拼音 LIKE 子串不扫含图片的 payloads 溢出页
CREATE TABLE payload_search (entry_id INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE, pinyin_blob TEXT);
-- payloads 上 INSERT/UPDATE(pinyin_blob)/DELETE 三个触发器自动同步 payload_search
```

### 迁移

- `migrate()` 自动按 `PRAGMA user_version` 升级，拒绝打开高于当前支持版本的库。
- schema v1→v13：v4 OCR 文本、v5 HTML、v6 来源应用、v7 OCR 框、v8 `payload_search` 窄表、v9 `use_count`、v10 `last_used_ms` + 融合索引、v11 拼音 blob v2 回填、v12 keyset 翻页索引、v13 `file_ocr` 逐文件 OCR 表并回填历史 Files 条目中的图片为待处理。
- 能用 `ALTER TABLE + 回填` 就不重建 FTS；每步有迁移单测覆盖。
- 设置存 `Data/settings.json`，不入库；兼容读取老版 JSON 字段别名。
- Windows 老版 WPF `clipboard_history.db` 首次启动后台分批导入（`BatchReader` 每批 ≤200 行/≤24MB、批间让位），写 `.wpf-import.json` 后不再自动触发；macOS 无此路径。

### 搜索与排序摘要

- 非空查询：`full_text` / `ocr_text` / `pinyin_blob` 子串匹配 ∪ FTS5 词前缀匹配（深搜可覆盖全文/OCR）。
- 拼音 blob v2：`[主全拼][主首字母][次读音全拼][次读音首字母]`，音节级归一（`zh/ch/sh→z/c/s`、`ang/eng/ing→an/en/in`、`ü→v`）；查询侧按分歧点展开最多 4 个变体。
- 排序：`ext[63] | pinned[62] | match[59:61] | affinity[58] | freq[39:58] | recency[0:38]` 的 `u64` 融合分，详见 [search-scoring.md](search-scoring.md)。

## 6. 浮窗定位与几何栈

### 6.1 Windows 锚点优先级

1. **TSF 信标（精确）**：`clipx_caret_beacon.dll`（x64）/`clipx_caret_beacon32.dll`（x86，供 32 位宿主如企业微信、WPS、腾讯会议）。后台异步预热前台 x86 信标；信标在宿主内是键盘类 TIP 纯观察者：
   - 绝不吞键（`ITfKeyEventSink` 恒返 FALSE）；
   - 绝不写 keyboard openclose compartment（避免宿主输入法被永久关掉）；
   - Deactivate 保留 sink，持续应答测量；通过共享内存控制块 `request_seq/ack_seq/cancel_seq` 通信。
2. **通用链**：UIA TextPattern 光标/选区 → 传统 `GetCaretPos`/GUI 线程 caret → 控件几何/焦点窗口回退；对 UIA 慢宿主做结果缓存与 TTL 节流。
3. **只读选区锚点**：无输入光标但用户拖选/双击选词并复制文本时，以 `mouse_hook` 记录的手势戳 + 前台窗口 + 最新文本条目共同建立 `SelectionHudSession`；`current_hud_anchor` 优先使用选区收笔点。点击他处、切换前台窗口、开始打字、主弹窗打开、点外 Hide 或超时（复制新鲜 30s / 闲置 120s）即清除。
4. **失效处理**：输入框失焦/拿不到真光标时隐藏行内卡片与队列 HUD，不显示幽灵浮窗；企业微信等只认真实光标的应用不做几何估算兜底。

### 6.2 多屏与 DPI 归一化（Windows）

- clipx 为 PerMonitorV2；TSF `GetTextExt` 坐标按宿主窗口 DPI 与所在屏 DPI 比值换算：`物理坐标 = 宿主坐标 × (所在屏缩放 ÷ 宿主窗口 DPI 缩放)`，覆盖 system-aware / unaware / per-monitor 宿主及 100%/150%/200% 混合副屏；跨屏时按边中点逐屏尝试并校验落在工作区。
- 所有落位统一钳进对应显示器工作区；具体见 `win_popup.rs`。

### 6.3 macOS（AppKit / AX）

- `mac_win.rs`：GPUI 建窗后以 AppKit `NSWindow` 执行 `orderFrontRegardless` + 浮动层级，按 CG→AppKit 坐标换算落位；菜单栏状态项替代 Windows 托盘（同六项语义）。
- `mac_ax.rs`：AX 直调读取前台窗口聚焦元素；输入框光标用 `AXBoundsForRange`，安全输入框用 `AXSecureTextField` 识别，密码填充走 `AXValue`；未授权辅助功能时查询返回空，不猜测落点。
- `mac_filejump.rs`：识别 `open-panel`/`save-panel`（及结构兜底），Finder 目录取 `AXDocument`，跳转用系统 `Cmd+Shift+G` → 输入路径 → 回车，不注入宿主进程。

### 6.4 浮窗布局与避让（共用规则）

- **队列 HUD**：按独立锚点 `queue_hud_rect` 落位；FIFO/LIFO、HUD 开启且主弹窗隐藏即显示（空队列显示 `F 0` / `L 0`）。
- **行内补全卡片**：锚点与 HUD 相同；HUD 可见时贴 HUD **右侧、上下居中**（右侧放不下翻左侧并钳进工作区）；HUD 位置绝不因卡片出现而移动。
- **输入法候选窗避让**（HUD 与卡片共用 `obstruction_avoid_step`）：优先抬到候选窗上方 6px；上方不足挪到右侧 8px，最多检查 2 层。
- **落位去重**：GPUI 浮窗缓存实际位置，坐标未变不重复 `SetWindowPos`；候选窗弹/收即使锚点未变也补推帧重算。
- **平滑跟随**：`follow_anim.rs` 的 `FollowAnim` 在锚点变化时从当前插值位置向新目标做 150ms 三次缓出（16ms tick）；`anim_gen` 代际取消旧 tick；设置 `follow_anim_enabled`（默认 true，`followanim`）可关闭。

## 7. 输入与粘贴链路

### 7.1 键盘路由

- 主面板、行内补全、文件跳转、密码库等浮层不抢焦点；键盘事件由平台钩子采集（Win `WH_KEYBOARD_LL`；mac 会话级主动 `CGEventTap`），统一交 `keymap.rs` 纯函数路由（可见级别/隐藏级别/长按/修饰键仲裁），`gesture.rs`/`modifier.rs` 处理手势与 Alt 裸按状态。
- macOS 差异：修饰键 `flagsChanged` 只记账放行（无单按 Alt 进菜单问题）；普通键仍吞 down 必吞 up；Cmd 组合先原样路由，未命中再当 Ctrl 重路由，Control/Cmd 未命中绑定放行给系统。
- 终端（Windows Terminal、PowerShell、cmd、ConPTY 宿主等）走 quirks 表控制粘贴等待与行内补全开关。
- 详见 [KEYMAP.md](KEYMAP.md)。

### 7.2 粘贴

1. 目标可粘贴性判定（Windows 高完整性进程跳过合成键并提示手动 Ctrl+V；macOS 按辅助功能授权执行 Cmd+V / AX 直填）。
2. 写剪贴板（按条目类型写 text/HTML/图片/CF_HDROP；ClipboardGate 置位屏蔽监听）。
3. 按设置模拟粘贴组合键；双击/触摸等场景按配置等待。
4. 资源管理器/桌面（Windows）无输入焦点且开启 `paste_to_file_enabled` 时落成时间戳文件再以文件列表粘贴。
5. Gate 延时复位，恢复监听。
6. 队列批次按队列顺序逐条推进（粘贴完成回调后出队并推进下一条），避免乱序与重复粘贴。

## 8. 安全与隐私

- 默认全本地存储；不联网同步；更新检查与 OCR 模型/`bw` 下载是显式可控的网络行为。
- 密码管理器前台或敏感剪贴板格式不落库（M1 网关）；`clipx-vault` 类型层无密码字段，主密码只进单次子进程（`--passwordenv`），会话 key 用 `Zeroizing`，输出截断 1MB + 超时 kill，错误/Debug 脱敏。
- 密码库填充走 ephemeral 通道：现取 → 备份当前剪贴板 → 写入 → 粘贴 → 恢复 → 清零；菜单复制 15 秒自动清除。
- 快速解锁只存会话 key（非主密码）：Windows 用 DPAPI 用户域加密 `Data/vault_hello.bin` + Windows Hello 交互门；macOS 用 `LAContext`（Touch ID/登录密码）+ 登录钥匙串存会话。
- 浮层窗口不激活、不进任务栏/Dock；剪贴板监听对自身写入有 Gate 防护。

## 9. 平台策略

| 能力 | Windows 10/11 x64 | macOS | Linux |
|---|---|---|---|
| UI / 主链路 | GPUI 全量 | GPUI + AppKit 适配（核心链路） | GPUI 构建骨架 |
| 剪贴板监听 | 事件驱动 | changeCount 轮询 | 未落地（monitor 显式 bail） |
| 粘贴模拟 | SendInput | CGEvent Cmd+V / AX 直填 | 未落地 |
| 键盘/鼠标全局输入 | WH_KEYBOARD_LL / WH_MOUSE_LL | CGEventTap（主动键盘 / listen-only 鼠标） | 未落地 |
| 光标定位 / 行内 / HUD | TSF 注入 + UIA + 几何 + 选区锚点 | AX（`AXBoundsForRange` 等） | 未落地 |
| OCR | Media OCR + RapidOCR | Vision | RapidOCR 计划 |
| 文件对话框跳转 | ShellNavigate DLL 注入 | AX 识别 + `Cmd+Shift+G` | — |
| 全盘检索 | Everything / FindX / 本地兜底 | Spotlight `mdfind` + read_dir | — |
| 密码库快速解锁 | Windows Hello（DPAPI） | Touch ID + 登录钥匙串 | 未验证 |
| 系统集成 | 托盘、计划任务自启 | 菜单栏状态项、登录项自启 | — |
| Windows 专属无对位 | Win+V 接管、管理员提权、WPF 导入、系统剪贴板历史 | 不支持 | 不支持 |
| 发布产物 | setup.exe + portable zip | ad-hoc 签名 dmg（`scripts/build_macos.sh`） | deb + tar.gz |

## 10. 构建、测试与发布

- **测试**：`cargo test --workspace --locked`（CI 三平台）；`cargo test -p clipx-app --bin clipx`（当前基线 319+ passed）。纯 Rust 层另在 Linux runner 交叉检查 `aarch64-apple-darwin`、`x86_64-unknown-linux-gnu`。
- **Windows release**：`cargo build --release --locked -p clipx-app`；额外构建 `clipx-tsf` x64 与 `i686-pc-windows-msvc` x86（改名 `clipx_caret_beacon32.dll`），落位 `ClipboardXShellNavigate*.dll`，覆盖 DirectML 真运行库，再用 Inno Setup 打安装包与便携 zip。
- **macOS release**：`bash scripts/build_macos.sh` 构建 `clipx.app`（ad-hoc 签名，不通过 Gatekeeper 公证）并打 dmg；需要辅助功能授权做键盘监听/粘贴。
- **Linux release**：构建 `clipx-app` 并打 deb + tar.gz（目前仅骨架可构建，桌面后端未完成）。
- **版本同步**：`Cargo.toml` workspace version、`Cargo.lock`、`CHANGELOG.md`、README/docs 状态头、`scripts/clipx.iss`、`.github/workflows/release.yml` 默认值。
- **发版流程**：更新版本与 CHANGELOG → 全量测试 → release 构建并本机安装验证 → `git commit` → `git tag vX.Y.Z` → `git push origin main` + `git push origin vX.Y.Z` → 检查 GitHub Actions 与 Release 产物。
- **工程陷阱**：DirectML 占位 DLL 规避 ort-sys copy-dylibs CI 失败；Windows 专有函数需 `#[cfg(windows)]` 或 `#[cfg(not(windows))]` 兼容实现；macOS 新模块大多 `#![cfg(target_os = "macos")]`；设置分组顺序有单测锁定；详见 [CLAUDE.md](../CLAUDE.md)。