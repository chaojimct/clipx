# clipx

Windows 为主力的跨平台剪贴板管理器与输入增强工具：**Rust + GPUI（gpui-kit）原生渲染**，常驻系统托盘/菜单栏，热键呼出**不抢焦点**的浮窗，SQLite（WAL + FTS5）本地存储，支持拼音搜索、批量队列粘贴、行内补全、OCR、文件对话框跳转与密码库只读填充。Windows 功能最完整；macOS 已实现核心链路（AppKit/AX/CGEventTap/Vision/Spotlight/Touch ID）；Linux 目前为构建骨架。

当前版本：**v0.10.50**（2026-12-26）。完整变更见 [CHANGELOG.md](CHANGELOG.md)。

---

## 核心能力

### 剪贴板历史
- 采集文本、富文本（HTML）、图片与文件列表；blake3 强哈希去重；单次原子快照避免并发剪贴板竞争把富文本误判为纯文本。
- SQLite（WAL + FTS5）持久化，schema **v13**；列表采用 **keyset 分页**，搜索下推 store，不把全量历史读进内存。
- 中文搜索支持全拼、首字母、次读音与常见模糊音（`z/zh`、`c/ch`、`s/sh`、`an/ang`、`en/eng`、`in/ing`），英文/数字走 FTS 前缀匹配。
- `payload_search` 窄表 + 触发器同步拼音字段，列表查询不触碰图片大字段；图片缩略图与载荷按需加载、用后即释。
- 置顶、常用短语、来源应用、保留天数、应用/标题/内容排除规则、敏感内容过滤；总条数与图片条数分别按容量裁剪。

### 主面板（GPUI）
- 无焦点置顶窗：呼出时不夺走前台应用焦点，键盘输入走低级键盘钩子 + 独立键映射表。
- 外观可配置：亮/暗/跟随系统、材质（Acrylic / Glass）、列表 / 平铺布局、三档密度、自定义主题色、透明度。
- 预览面板：文本、图片（真实色彩）、OCR 文本与图上文字框选复制、富文档原生渲染（Word / Excel / PowerPoint / Markdown / ODF / MSG / CSV / TSV / PDF 页面预览，另有 RTF 文本摘录）、链接元数据。
- 多文件条目预览：Files 条目内多个文件逐个切换（缩略图条、`<`/`>`、`Left/Right`、`PgUp/PgDn`），每个文件独立加载图片/OCR/富文档/PDF/纯文本预览；支持图片与文档混合。底部切换条文件名单行省略、页码独立一行，可见项较少时按剩余宽度自动加宽，不折行不叠字。
- 文档文字可选中复制：docx / Markdown / pptx / xlsx / PDF（文本层）/ 纯文本 / 代码均支持拖选高亮、双击选词；有选区时顶栏按钮变为「复制选区」，预览打开时 `Ctrl+C` 直接复制选区并入库。
- 多选粘贴、双击粘贴、时间戳/来源展示、托盘菜单、主弹窗位置跟随光标或居中可选。

### 批量队列（FIFO / LIFO）
- `Alt+/` 全局切换 普通 / FIFO / LIFO；切到队列模式即实时显示队列胶囊（`F 0` / `L 0`），入队数量实时更新。
- 队列 HUD 始终按**独立锚点**原地落位；行内补全卡片从 HUD **右侧**出现（右侧放不下才翻到左侧），避免两者整体居中导致 HUD 左移闪烁。
- 普通模式的选中标记与队列兼容：`Ctrl+Enter` 按队列顺序粘贴全部并清空；`Enter` 粘贴队首；`Ctrl+Shift+V` 全局批量粘贴；`Alt+点击` 入队/出队。
- 队列 HUD 与行内卡片共用输入法候选窗避让规则（优先抬到候选窗上方，上方不足挪到右侧）。
- 桌面悬浮队列环（设置中可启停，小/中/大三档尺寸、环心可仅显示类型）：普通态玻璃圆球 + 呼吸细环 + 环心最新剪贴板内容；FIFO/LIFO 显示模式色进度弧、光点、涟漪、计数徽标与模式标签；悬停展开状态胶囊（条数 + 最新/下一条摘要），点击打开主面板，可拖动并记住位置。

### 行内补全与浮窗跟随
- 行内补全（默认关闭，可在设置开启）：在输入位置就地预览匹配的剪贴板/短语条目，`Tab` 补全，支持前缀、拼音与模糊音匹配；对 IME 组合输入与终端做兼容处理。
- 光标定位栈：TSF 信标 DLL 注入（x64 / x86，`clipx-tsf`）+ `ITfContextView::GetTextExt` 真实插入点，配合 UIA / 传统光标 / 控件几何回退；TSF 坐标按宿主窗口 DPI 与所在屏 DPI 精确归一化，支持多屏与混合缩放。
- 只读场景选区锚点：无法输入光标的应用/网页中，拖选或双击选词并 `Ctrl+C` 后，队列 HUD 以选区收笔点为锚点展示；点击别处、切换前台窗口、开始打字或闲置超时后自动失效。
- **浮窗跟随平滑动画**（默认开启，可配置关闭）：HUD 与行内卡片跟随插入点/选区变化时约 150ms 缓出滑动；目标连续变化从当前插值位置接续，不回跳。

### OCR 与文档预览
- 默认启用 `ocr-rapid`（RapidOCR ONNX / PP-OCRv6 small，DirectML 加速）；模型按需下载到 `Data/ocr-models/`，失败或未启用时回退 Windows Media OCR；macOS 使用系统 Vision（accurate，zh-Hans/zh-Hant/en-US）。
- 识别结果保留行框与词框，支持预览图上悬停高亮、单击选词、框选多行按阅读序复制，预览正文支持原生拖选复制。
- **文件条目图片自动 OCR**：Files 条目里的图片文件自动进入 OCR 队列，按文件独立保存状态/文本/行框（schema v13 `file_ocr` 表），聚合后的 OCR 文本写入 `payloads.ocr_text` 并可被搜索命中；预览时与单图条目一样支持选词/框选复制。历史文件条目升级后自动回填待处理图片。
- `clipx-doc` 在 worker 线程解析文件，预览不进 FTS 索引；大 xlsx 与 pptx 均采用两阶段渐进：首屏快速解析立即出图，后台线程补全完整模型后原位替换（不重置滚动位置）；富文档复用 FindX 抽出的两个独立库：
  - **`xdoc-model`**：纯解析/版式模型，无 UI 依赖。docx/doc/odt/ott/msg → 文档块模型（标题、段落、表格、列表、图片）；xlsx/xlsm 走 `parse_fast` 首屏快照 + `parse_full` 全量补全，xls/ods/ots/csv/tsv → 工作簿模型；pptx/ppt/odp/otp → 幻灯片模型（pptx/odp 含绝对坐标版式、图片裁切/旋转/翻转与备注；备注解析过滤日期/页码等模板占位符；pptx 提供 `parse_fast` 只解析前 3 页并标记 `Deck::truncated` / `Deck::total_slides`，完整 `parse` 在后台补全）；md/markdown/mdown → Markdown 块模型；RTF 走文本摘录；PDF 走纯 Rust `hayro` 页面光栅（跨平台、不打包 pdfium，未嵌入的 CJK 字体自动回退系统字体），并提供 `extract_text_lines(page)` 归一化文本行/词框供预览选区；`pdf-extract` 仍用于信息栏文本摘录与降级。
  - **`xdoc-gpui`**：GPUI 原生渲染（配色与图片解码由宿主注入）。docx/markdown 按块虚拟滚动、自带右侧细滚动条；xlsx 虚拟表格 + 多工作表标签 + 单元格选中 + 横向滚动；pptx 按页虚拟滚动（`render_pptx_slide` 单页渲染，只画视口附近页，未解析页显示等宽高比占位，右侧细滚动条），每页按绝对坐标渲染背景/母版装饰/形状/图片裁切与 90° 旋转/翻转/表格/组合/文本，备注以独立块显示在卡片下方（过滤日期/页码等模板占位符），无版式的旧 `.ppt` 回退文字流；PDF 以纸张样式渲染单页（首页在 worker 线程预热，支持上一页/下一页与长页纵向滚动）；docx 内嵌图片与 PPT 图片按需解码、缓存并限制最大边 1600px。
  - **文本可选区**：`SelectableStyledText` 把 docx/Markdown/pptx/xlsx 的文本接入 `gpui_kit::base::TextSelection` 窗口选区（跨块按阅读序），预览内可拖选高亮、双击选词；xlsx 单元格在渲染前按估算宽度预截断加 `…`，保证选区高亮/复制与可见文本一致且不误触发列表自动滚动；PDF 文本层复刻同一套选词/框选高亮与「复制选区」。
  - 解析上限：结构化文档 64 MB、Markdown 16 MB；超限或解析失败自动降级元数据卡，预览永不 panic。纯文本/代码仍走 64 KB 头部摘录（UTF-8/BOM/UTF-16LE/GBK 回退）。

### 文件跳转、快速查找与密码库
- **文件对话框跳转**：热键呼出，收藏/最近文件夹与模糊搜索。Windows 通过 `ClipboardXShellNavigate` 原生 DLL 驱动打开/保存对话框切目录；macOS 通过 AX 识别打开/存储面板，用系统 `Cmd+Shift+G` 跳转（不注入宿主）。
- **全盘/快速查找**：资源管理器/桌面上下文下的快速定位。Windows 支持 Everything、FindX 与当前目录 `read_dir` 降级；macOS 使用 Spotlight（`mdfind`）与 `read_dir`；`clipx-jump` 提供跨平台 reveal/open。
- **密码库只读填充（可选）**：对接 Bitwarden / Vaultwarden CLI（`bw`），主密码与会话内存化（`zeroize`），支持解锁 / 同步 / 检索 / 填充、快速解锁与内置 `bw` 一键下载；不建库、不落盘明文密码。Windows 快速解锁用 Windows Hello（DPAPI 保护会话），macOS 用 Touch ID / 登录密码（`LAContext` + 登录钥匙串）。

### 系统集成
- **资源管理器预览插件（设置 → 插件）**：
  - **预览窗格（`IPreviewHandler`）**：启用后把 Clipx 注册为资源管理器预览窗格处理器（HKCU，按扩展名与 WPS/Office 等类型的 ProgID 覆盖并备份原处理器），覆盖图片、PDF、Office/Markdown/文本代码等格式；关闭时恢复原有预览器。对 `.exe`、`.msi`、`.zip`、`.7z`、`.iso`、`.apk` 等无法提取正文的二进制/安装包/压缩包类型，仅在系统原本没有第三方预览器时注册文件信息卡兜底（显示文件名、类型、大小、修改时间、完整路径），不覆盖已有真实预览器。从网上下载且带 Mark-of-the-Web 标记的文件在预览前会先显示 Windows 自身的安全确认「仍然预览」，属于系统安全门控（非 Clipx 弹窗）；点击即可预览，或在文件属性中「解除锁定」。处理器以独立 COM DLL（`clipx_preview_handler.dll`）实现，CLSID 绑定系统预览处理器代理宿主（`AppID={6d2b5079-2f0b-48dd-ab7f-97cec514d30b}`，由 `prevhost.exe` 加载），不直接加载进 `explorer.exe`；仅实现 `IInitializeWithFile`（不使用 `IInitializeWithStream`，低完整性 prevhost 无法写临时目录，走文件路径可稳定解析 docx/xlsx/pptx 等 Zip 文档）。界面不另起一套渲染：处理器通过隐藏桥窗口把文件与窗格子窗口句柄发给主进程，由同一个 GPUI `PreviewFloat`（`xdoc-gpui`）贴齐 Explorer 预览窗格渲染，与空格预览、剪贴板预览画面完全一致；仅当 Clipx 未运行或桥不可用时回退 DLL 内置 GDI 渲染兜底。窗格浮窗为普通非置顶顶层窗，通过 `SetWindowPos` 精确插在所属资源管理器窗口正上方：资源管理器在前台时正常显示，切到其他程序时被那个程序自然遮挡（不再靠前台 watcher 隐藏，因此失焦、切换窗口或截图工具激活都不会把预览藏成空白），资源管理器最小化/关闭时隐藏、回到前台自动恢复；底层处理器窗口在委托态保持留白，不会露出误导性的「正在加载预览…」占位。外观保持直角/无边框/无阴影并跟随全局 Acrylic/Glass 窗口材质（半透明面板更通透）；窗格使用独立的 GPUI `PreviewFloat` 窗口、消息通道与代际，与空格预览互不抢占，因此空格预览居中打开时右侧窗格预览仍可同时显示，按 Esc 关闭空格后窗格继续保留。
  - **空格预览（Quick Look 式）**：在资源管理器文件列表选中文件按空格弹出预览浮窗，再按空格或 Esc 关闭；点击别处、切换窗口或焦点进入编辑框时自动收起（Shift 等修饰键与系统截图键不会误关预览，Shift+滚轮可横向滚动）。浮窗围绕资源管理器窗口居中、按内容自适应尺寸（图片按比例、文本按行数、文档按类型），精简为单行标题栏（文件名 + 类型/大小 + Esc 关闭）与正文；使用独立浮窗与资源管理器右侧预览窗格可同时存在，互不干扰。启用时可检测占用空格预览的冲突软件（如 PowerToys Peek、QuickLook、Seer）并给出提醒（只提醒，不自动关闭对方）。
  - 三者（主面板剪贴板预览 / 资源管理器空格预览 / 资源管理器预览窗格）共用同一套支持格式矩阵（`clipx-doc::SUPPORTED_EXTS` 与仅做信息卡兜底的 `clipx-doc::FALLBACK_EXTS`）、统一单文件加载入口（`clipx-doc::load_file_preview`：图片 WIC/`image` 边解边缩 + `clipx-doc`/`xdoc-model` 富文档解析 + PDF hayro 光栅 + 二进制文件信息卡）、外观主题与 GPUI `PreviewFloat` 渲染引擎；空格预览与预览窗格各用独立的 `PreviewFloat` 实例（独立窗口/通道/代际），可同时显示。图片在空格预览与预览窗格中同样支持**异步 OCR 可拖选复制**（独立线程与独立结果缓存，不阻塞图片秒开）与**二维码识别**（随帧解码，图上绿色定位框 + 视口底部内容条，可复制或打开网址；`clipx-ocr::qr`，基于本地 `rqrr`，不联网）。
- 托盘/菜单栏常驻与菜单、全局热键、开机自启（Windows 计划任务 / macOS 登录项）、Win+V 替换（Windows 可选）、通知、GitHub Release 更新检查与可选自动更新。
- 便携数据布局：所有数据位于 exe 同级 `Data/`（`clipx.db`、`settings.json`、OCR 模型、日志等），整个目录可随盘迁移。

---

## 平台状态

| 平台 | 状态 | 说明 |
|---|---|---|
| Windows 10/11 x64 | **主力平台，完整功能** | 安装版 / 便携版；全部 Windows 增强能力可用 |
| macOS | **核心功能支持（CI 出 ad-hoc 签名 dmg）** | AppKit/GPUI 无焦点浮层与菜单栏、CGEventTap 键鼠、AX 光标与文件跳转、Cmd+V/AX 直填、Vision OCR、Spotlight、Touch ID 快速解锁、登录项自启；无 TSF 信标/Win+V 接管/管理员提权/WPF 导入等 Windows 无对位能力 |
| Linux | 构建骨架（CI 构建） | 纯 Rust crate 跨平台检查与 release 构建通过；剪贴板监听/粘贴等桌面后端尚未落地 |

---

## 快速开始

1. **Windows**：从 GitHub Releases 下载 `clipx-<version>-setup.exe` 安装，或解压 `clipx-<version>-win-x64-portable.zip` 即用（便携版目录需可写）。
    **macOS**：下载 `clipx-<version>-macos.dmg`，将 `clipx.app` 拖入应用程序；dmg 为 ad-hoc 签名未公证，首次需右键「打开」，并在「系统设置 → 隐私与安全性 → 辅助功能」授予权限（键盘监听/粘贴/光标定位依赖该权限）。
2. 首次启动常驻托盘（Windows）/菜单栏（macOS）；设置中可调整热键、外观、容量、队列、行内补全、OCR 与密码库等分组。
3. 默认热键（均可在「设置 → 常规 / 文件跳转 / 密码库」修改）：

| 热键 | 作用 |
|---|---|
| Ctrl + 反引号（可改为 Alt + 反引号） | 呼出 / 隐藏主面板 |
| `Alt+/` | 全局切换 普通 / FIFO / LIFO 模式，并实时显示队列 HUD |
| `Ctrl+Shift+V` | 全局批量粘贴当前队列 |
| `Ctrl+G` | 呼出文件对话框跳转（Windows 注入 / macOS `Cmd+Shift+G`） |
| `Ctrl+Alt+L` | 密码库自动填充（启用后） |

老版 Windows ClipboardX（WPF）历史库在首次启动时自动导入，也可用 `clipx --import-wpf <clipboard_history.db>` 手动重跑；其余不再展开。

详细交互与键位见 [docs/INTERACTIONS.md](docs/INTERACTIONS.md)、[docs/KEYMAP.md](docs/KEYMAP.md)。

---

## 构建与测试

环境：Rust stable；Windows 使用 MSVC 工具链 + PowerShell 7，macOS 使用 `scripts/build_macos.sh`（Xcode Command Line Tools）。

```powershell
# 开发构建
cargo build -p clipx-app --bin clipx

# 全量单测（Windows 基线当前 325+ passed）
cargo test --workspace --locked
cargo test -p clipx-app --bin clipx --quiet

# Release 构建（Windows 含 icon 资源与随包 DLL staging）
cargo build --release --locked -p clipx-app --bin clipx

# macOS 打包（clipx.app + ad-hoc 签名 dmg）
bash scripts/build_macos.sh
```

Windows 完整发布还包括 64 位与 32 位 `clipx-tsf` 信标 DLL（32 位宿主需要 `clipx_caret_beacon32.dll`）、`ClipboardXShellNavigate*.dll` 与 DirectML 运行库；这些由 `.github/workflows/release.yml` 打包进安装版与便携包。macOS 产物为 ad-hoc 签名 dmg（未公证，首次需右键打开，并在系统设置授予辅助功能权限）。版本号由 tag `v*` 驱动。

仓库结构（15 个 crate）：

```
clipx-core       纯逻辑：条目模型、去重、搜索语义、拼音、容量与配置
clipx-store      SQLite（WAL + FTS5）、分页查询、迁移、文件图片 OCR 表、WPF 历史导入
clipx-monitor    剪贴板监听（Windows 事件驱动 / macOS changeCount）
clipx-ocr        OCR trait 与调度（Windows Media/RapidOCR；macOS Vision；支持剪贴板图片、文件内图片、空格/窗格异步 OCR）与二维码解码（rqrr）
clipx-doc        文档型预览解析与摘录（worker 线程解析，不进 FTS）
xdoc-model       文档解析/版式模型库（docx/xlsx/pptx/markdown/odf/msg/csv/pdf，含 PDF 页面光栅与文本层，无 UI 依赖）
xdoc-gpui        GPUI 文档渲染组件库（docx/markdown/pptx/xlsx/pdf 与可选中文字，配色与图片由宿主注入）
findx2-pinyin    xdoc-model 依赖的拼音检索库
clipx-everything 全盘检索（Windows Everything / macOS Spotlight / FindX）
clipx-filejump   文件对话框跳转（Windows / macOS 后端）
clipx-jump       跨平台 open/reveal
clipx-tsf        x64/x86 TSF 光标信标 DLL（Windows）
clipx-host       输入增强 runtime 底座：quirks / 窄腰模型 / 平台 trait
clipx-vault      Bitwarden/Vaultwarden 只读填充（bw CLI）
clipx-app        GPUI UI、托盘/菜单栏、热键、逻辑状态机与平台装配
```

---

## 文档索引

| 文档 | 内容 |
|---|---|
| [docs/PRD.md](docs/PRD.md) | 产品定位、场景、功能清单、非目标与验收口径 |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 当前架构、crate 分层、数据流、schema v13、输入/定位/粘贴链路 |
| [docs/INTERACTIONS.md](docs/INTERACTIONS.md) | 主面板、队列、HUD、行内补全、选区锚点与粘贴的交互规格 |
| [docs/KEYMAP.md](docs/KEYMAP.md) | 键盘与鼠标路由规则、按键分级、文本编辑语义 |
| [docs/VISUAL_SPEC.md](docs/VISUAL_SPEC.md) | 视觉 token、模式色、组件与动效规范 |
| [docs/ROADMAP.md](docs/ROADMAP.md) | 当前状态、已交付里程碑、后续计划与发版检查 |
| [docs/CROSSPLATFORM.md](docs/CROSSPLATFORM.md) | 平台现状与跨平台演进边界 |
| [docs/PAGINATION_FTS_PLAN.md](docs/PAGINATION_FTS_PLAN.md) | 分页 + 搜索下推重构记录（已完成） |
| [docs/runtime-design.md](docs/runtime-design.md) | 输入增强 runtime 与内部插件事件模型（当前落地范围 + 演进） |
| [CLAUDE.md](CLAUDE.md) | 开发与真机验证规约、硬约束、常见坑 |

研究底稿归档（保留作参考，部分版本描述早于当前实现）：[electron-uia-research.md](docs/electron-uia-research.md)、[tsf-caret-research.md](docs/tsf-caret-research.md)、[listary-reference.md](docs/listary-reference.md)、[perf-baseline.md](docs/perf-baseline.md)、[search-scoring.md](docs/search-scoring.md)、[migration-research.md](docs/migration-research.md)、[research/next-references.md](docs/research/next-references.md)。

---

## 许可证

MIT