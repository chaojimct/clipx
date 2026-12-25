# CLAUDE.md

本文件为在本仓库工作的开发者 / AI 辅助工具提供规约与踩坑记录。配合 [README.md](README.md) 与 `docs/` 阅读。

## 项目状态

- 当前版本：**v0.10.49**（2026-12-26）。主力平台 Windows 10/11 x64，Rust 2021 + **GPUI（gpui-kit 0.9.1）** + SQLite（WAL + FTS5，schema **v13**）。
- 平台：Windows 完整；**macOS 核心支持已落地**（AppKit/GPUI 无焦点浮层与菜单栏、CGEventTap 键鼠、AX 光标与文件跳转、Vision OCR、Spotlight、Touch ID/钥匙串快速解锁、Cmd+V/AX 直填、登录项自启、ad-hoc dmg）；Linux 仅构建骨架。
- 15 个 crate：`clipx-core` / `clipx-store` / `clipx-monitor` / `clipx-ocr` / `clipx-doc` / `xdoc-model` / `xdoc-gpui` / `findx2-pinyin` / `clipx-everything` / `clipx-filejump` / `clipx-jump` / `clipx-tsf` / `clipx-host` / `clipx-vault` / `clipx-app`。
- 近期能力线：分页 + 搜索下推、融合排序 / 拼音 v2、OCR 词框选复制 + RapidOCR / Vision、文件条目内图片逐文件 OCR（schema v13 `file_ocr`）、富文档原生预览（xdoc-model/xdoc-gpui：docx/xlsx/pptx 绝对坐标幻灯片版式与可选中文本/md/odf/msg/csv + PDF 页面预览与文本层；RTF 文本）、多文件条目缩略条逐文件切换预览、docx/md/pptx/xlsx/PDF 文本可选区与「复制选区」、密码库只读填充（Windows Hello / Touch ID）、行内补全、TSF 真光标（x64/x86 信标）/ macOS AX、队列 HUD 独立锚点 + 行内卡片贴右、只读选区锚点、浮窗平滑跟随动画、macOS 核心支持。
- 老版 WPF ClipboardX 仅保留首启自动导入 / `--import-wpf <db>`，不再是规格与路线基线。

## 必读文档

1. [docs/PRD.md](docs/PRD.md) — 当前范围、功能优先级、验收指标
2. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — crate 分层、数据流、schema v13、定位/输入/粘贴链路
3. [docs/INTERACTIONS.md](docs/INTERACTIONS.md) — 呼出/轮选/队列/HUD/行内/选区交互规格
4. [docs/KEYMAP.md](docs/KEYMAP.md) — 键盘/鼠标路由与优先级
5. [docs/VISUAL_SPEC.md](docs/VISUAL_SPEC.md) — 视觉 token 与动效
6. [docs/ROADMAP.md](docs/ROADMAP.md) — 现状、后续与发版清单

## 硬约束（违反即返工）

- 图片 blob 懒加载、用后即释，禁止长生命周期缓存；OCR 必须保留且有界队列，OCR 后立即释放图片 bytes。
- 去重哈希用 **blake3**，禁止弱哈希（`DefaultHasher` 等）。
- `clipx-core` / `clipx-store` / `clipx-monitor` / `clipx-ocr` / `clipx-doc` / `xdoc-model` / `findx2-pinyin` / `clipx-host` / `clipx-vault` 不依赖 UI 框架；`xdoc-gpui` 只依赖 `gpui-kit`（配色/图片解码由宿主注入）；平台差异放 `#[cfg]` 模块或 `clipx-host::platform` trait 后。
- **文档预览约束**：`xdoc-model` 启用 `pdf` feature，走纯 Rust `hayro` 跨平台页面光栅（**禁止重新引入 pdfium 原生库/随包 DLL**）；`pdf-extract` 只负责文本摘录与降级。PDF 首页在解析 worker 中预热进 `RichDoc::Pdf(Arc<PdfPreview>)`，UI 翻页时按需调用 `PdfDocument::render_page` 并缓存单页 `RenderImage`；PDF 文本层由 `PdfDocument::extract_text_lines(page)` 提取归一化 `PdfTextLine`/`PdfTextWord`，预览复刻图上选词/框选与「复制选区」。`xdoc-gpui` 的默认 `pdf` feature 仅负责把 `PdfPage` 转 GPUI 位图/纸张样式，不承载翻页外壳。未嵌入的 CJK 字体按需回退系统字体（`XDOC_PDF_FALLBACK_FONT` 可覆盖）。预览解析只在 worker 线程，不进 FTS、不缓存文档模型；单文档 64 MB（Markdown 16 MB）上限，失败降级元数据卡；`FALLBACK_EXTS` 中的二进制/安装包/压缩包类型仅在系统无既有预览器时注册为结构化文件信息卡，不覆盖第三方真实预览器。`xdoc-gpui` 的 `gpui-kit` 版本必须与 `xdoc-gpui::GPUI_KIT_VERSION` 精确一致（当前 `=0.9.1`）。
- 线程通信只用 channel（worker 持 Sender，消费侧持 Receiver）；禁止跨线程共享 Mutex 状态机。
- 按应用特判优先加 `clipx-host::quirks` 表行，禁止在逻辑层散写 `exe.contains(...)`。
- 边界代码禁止裸 `unwrap` 与静默 `.ok()`：剪贴板/OCR/IO/探测失败必须降级为日志或可见状态，不能崩。
- 数据库结构变更必须走 `PRAGMA user_version` 迁移并补迁移单测；禁止改表不升版本，禁止每次启动无脑重建 FTS。
- 密码明文/主密码/会话 key 不进日志、不进历史库、不落盘；密码库只读集成走 ephemeral 填充通道。

## 构建、测试与发布

```powershell
$env:Path="$env:USERPROFILE\.cargo\bin;$env:Path"
cargo check --workspace --all-targets
cargo test --workspace --locked
cargo test -p clipx-app --bin clipx --quiet
cargo build --release --locked -p clipx-app --bin clipx
```

- **DirectML 占位坑**：Windows 无 dev-mode 机器上 `ort-sys` 的 copy-dylibs 可能失败；按 `.github/workflows/ci.yml` 方式先在 `target\debug\{examples,deps,build,build\examples,build\deps}` 建目录并放占位 `DirectML.dll`；release 打包时用下载缓存里的真 DLL 覆盖。已有真 DLL 不要用 symlink（`is_symlink()` 分支可能重建失败）。
- **OCR 精度引擎**：默认 feature `ocr-rapid`（RapidOCR/ort；模型约 32MB 下到 `Data/ocr-models/`，缺失时首启自动下载，切换引擎需重启）。应急瘦身 `--no-default-features`。
- **Windows 完整发布**：还需构建 `clipx-tsf` x64 与 `i686-pc-windows-msvc` x86（改名 `clipx_caret_beacon32.dll`，供企业微信等 32 位宿主），并落位 `ClipboardXShellNavigate*.dll`；release.yml 负责校验与打包安装版/便携 zip。
- **macOS 构建/发布**：`bash scripts/build_macos.sh [--skip-build]` 生成 `clipx.app` 并 ad-hoc 签名打 dmg（未公证，用户首次需右键打开并授予辅助功能权限）；`platform_macos` 模块以 `#![cfg(target_os = "macos")]` 或 `#[cfg(target_os = "macos")]` 隔离，改跨平台调用时保持非 macOS 编译通过。
- **版本同步**：根 `Cargo.toml`、`Cargo.lock`、`scripts/clipx.iss`（`AppVersion` + 四段 `VersionInfoVersion`）、`.github/workflows/release.yml` 默认版本、README/文档状态头、CHANGELOG。发版：commit → annotated tag `vX.Y.Z` → push main + tag → 看 CI/Release。
- **构建前结束运行中的 `clipx.exe`**，避免 exe 占用导致链接失败。
- **CI 是三平台矩阵**（Windows/macOS/Linux 的 `cargo test --workspace` + 纯 Rust 层 cross-check）：测试路径用 `Path::new(...).join(...)`，不要硬编码盘符/反斜杠/行尾；平台相关断言加 `#[cfg(windows)]`。
- **cfg 双实现**：调用 `win_popup` 等 Windows 专有函数时，调用点加 `#[cfg(windows)]`，或在旁边补同签名 `#[cfg(not(windows))]` 兼容实现；只在本机 Windows `cargo check` 全绿不代表 CI 绿，推 main 后看三平台 job。
- 活体/手动测试（Everything/FindX、真机注入、全链路 UI）用 `#[ignore]`，默认测试集必须确定性全绿。

## 代码约定

- 改动前先确认归属 crate；跨层/架构变化同步更新 ARCHITECTURE/PRD/INTERACTIONS 等文档。
- 面向用户的后台/托盘动作必须有可见反馈（toast/状态行/托盘提示），禁止静默 `return`；长任务进度需显式区分成功/失败/终态，不同事件不要共用通道（如 OCR 模型下载与更新检查分开）。
- 「仅启动时读一次」的开关在设置中改为开启时，保存逻辑要比较 `prev_*` 并补触发一次运行时副作用（如自动检查更新）。
- 托盘菜单保持高频项（显隐/暂停/清空/设置/关于/退出）；配置类/低频诊断放设置窗。
- 设置分组顺序由 `section.rs` 注册表与单测锁定（当前：`clipboard` / `search` / `regular` / `filejump` / `qf` / `inline` / `ocr` / `vault` / `advanced` / `about`）；增改顺序需同步单测与快照序号。
- 新设置字段：`settings.rs` 默认值 + serde 别名兼容；`section.rs`/`gpui_settings.rs` 暴露 UI；逻辑层 `cfg_*` 热生效；补默认值/序列化兼容单测。
- 数据目录：exe 同级 `Data/`（`clipx.db`、`settings.json`、`ocr-models/`、`bin/`、各类日志）；便携/安装同构，整个目录可迁移。
- 主题/视觉改动需同时检查浅色与深色两套；视觉 token 集中在 `Pal` 与各 GPUI 组件，不在渲染点散写色值；模式色统一 FIFO `#2563EB` / LIFO `#CA8A04`。

## UI / GPUI 陷阱

1. **浮窗不抢焦点**：Windows 主面板/设置/浮窗均为 `WS_EX_NOACTIVATE` 类无焦点窗口；macOS 用 AppKit `NSWindow` `orderFrontRegardless` + 浮动层级（`mac_win.rs`）；所有键盘输入由键盘钩子（Win `keyboard_hook.rs` / mac `keyboard_hook_mac.rs`）+ 共用 `keymap.rs` 路由，不依赖窗口焦点与 `event.modifiers`（宿主线程 `GetKeyState` 可能粘住）。不要把输入逻辑写成普通获焦窗口。
2. **浮窗位置**：`gpui_float.rs` 提供 `prepare_float*` / `set_float_pos*`；落位坐标需按实际窗口尺寸与工作区钳制；GPUI 侧缓存实际位置并去重，坐标未变不重复 `SetWindowPos`。
3. **跟随动画**：`follow_anim.rs` 的 `FollowAnim`（150ms 三次缓出、16ms tick）+ `anim_gen` 代际取消；中途新目标从当前插值位置接续。HUD/卡片允许逐帧移动 HWND，但主面板入场不要逐帧移动 HWND；设置 `follow_anim_enabled` 可关闭。
4. **HUD 与行内卡片**：HUD 按独立锚点 `queue_hud_rect` 原地落位；行内卡片贴 HUD 右侧 8px 上下居中（右侧不足翻左）。不要按“两者整体居中”布局（会导致 HUD 左移闪烁）。输入法避让走共享 `obstruction_avoid_step`（上抬 6px，其次右移 8px，最多 2 层），候选窗弹/收即使锚点未变也要重算。
5. **主面板入场/滚动与富文档预览**：列表滚动保持整条吸附、点击无闪烁；图片预览需真实色彩（WIC 解码）；细滚动条保留。富文档（`gpui_popup.rs::PreviewFloat::render_rich_body`）：docx/markdown 用 `gpui_kit::list` 按块虚拟滚动（必须持有稳定的 `ListState`，块数变化先 `reset_with_uniform_height`，首次布局后补一次 `with_uniform_item_height` 防滚动条比例失真）；xlsx 用 `render_sheet_progressive` 虚拟网格（外层必须有确定高度；滚动条按 `total_rows` 展开，首屏未载行显示占位，`clipx-xlsx-full` 后台 `parse_full` 推送同 gen `PreviewReady` 原位替换）+ 多 sheet 标签/选中格；docx 内嵌图片经 `DocImageCache` 按 key 解码缓存。按 `doc_path` 重置滚动/工作表/选中/图片缓存/文档选区/PDF 页码；富文档预览宽度固定 520（可手动调整）。正文文字通过 `xdoc-gpui::SelectableStyledText` 接入 `gpui_kit::base::TextSelection` 窗口选区（跨块阅读序，有选区时顶栏显示「复制选区」，预览打开时全局 Ctrl+C 钩子复制选区入库）；xlsx 用 `fit_sheet_cell_text` 渲染前预截断保证选区索引与可见文本一致且不触发列表自动滚动，格浮层必须 `.occlude()` 防穿透。多文件条目（`preview_file_paths`/`preview_gallery`/`preview_file_idx`）显示底部缩略图条，`Left/Right`、`PgUp/PgDn` 逐文件切换，图片文件读 `file_ocr` 独立 OCR 行。`--preview-demo`（配 `--uitest --shell-demo`）是隐藏视觉自检入口，启动后自动弹主面板并打开预览浮层。
6. **对话框/弹层**：`gpui_filejump` / `gpui_quickfind` / `gpui_vault*` 都是独立浮窗；显示/隐藏后首帧要完整，必要时重新布局/刷新，避免复用缓冲残影。
7. **视觉自检**：改 UI 后构建并在真实交互桌面验证；CLI 提供 `--uitest`、`--snapshot`、`--anchor-probe`、demo 参数（以 `main.rs` 实际解析为准），并注意 `run_as_admin=true` 时提权重启可能丢命令行参数。

## 输入、光标定位与 IME 陷阱

1. **键态唯一仲裁**：`modifier.rs` 的 `held = session && !up_seen && (latch || physical)` 是「功能键是否按着」唯一答案；逻辑层不得重算，`row_click_enqueues` 只此一个入口。`gesture.rs` 负责轮选/点击真值表，`keymap.rs` 是纯函数路由，`keyboard_hook.rs` 只做采集/接管/落地。
2. **热键断链与自愈**：呼出后首次修饰键抬起要吞掉并补 `Ctrl↓Ctrl↑` 再补修饰键抬起（防 Alt 进窗口菜单 / Win 弹开始菜单）；补发前检查物理态；Win 左右键扩展位区分；看门狗只做双向自愈，不在低级钩子回调里 `SendInput`。
3. **批量推进**：`keyboard_hook::paste_advance_arms` 在 KEYDOWN 判定并置 `PASTE_ARMED`，KEYUP 只消费武装位（无论是否推进都清）；修饰键取记账位（`CTRL_HELD`/`ALT_HELD`/`SHIFT_HELD`），不要用「物理态 OR 记账」判粘贴推进（物理态卡 down 会把普通字母 `v` 当成 Ctrl+V）。范围限 `V` / `Insert`。
4. **终端判定**：不要把 `cursor` / `code` 按进程名当终端（会把编辑器/对话输入框强制 Shift+Insert 并去 CR）；只认真实控制台/终端类名与进程（`ConsoleWindowClass`、`CASCADIA_*`、`cmd`/`pwsh`/`conhost`/`mintty`/`wezterm-gui` 等）。改动同步 `terminal_class_and_process` 测试。
5. **TSF 信标铁律**（`clipx-tsf`）：绝不吞键（`ITfKeyEventSink` 恒返 FALSE）；绝不写 keyboard openclose compartment（否则宿主输入法可能永久关闭）；Deactivate 保留 sink 持续应答。协议为共享内存 `Local\clipx-tsf-caret` 控制块 + 64 槽环形结果（含 `request_seq/cancel_seq`），改动需保持 x64/x86 两版一致。
6. **TSF 坐标归一化**：`物理 = 宿主坐标 × (所在屏缩放 ÷ 宿主窗口 DPI 缩放)`；system-aware/unaware 宿主（如企业微信）在 100% 副屏也可能返回 2 倍逻辑坐标，必须按比值换算并校验落在工作区；不要用“只在缩放>1 时才除”的启发式。
7. **企业微信/微信**：企业微信走 32 位 TSF 信标真光标；失焦/拿不到真光标直接隐藏行内卡片与队列 HUD（禁止几何估算/最近点击点兜底、禁止幽灵浮窗）；x86 信标后台异步预热，失焦分支短退避，不套用通用链 2.5s 退避。微信维持 UIA/TSF 优先 + 空框 BBox/输入区几何兜底。
8. **UIA 慢宿主（Edge/Chromium）**：锚点探测成功后有 250ms 复用窗口（`QUEUE_HUD_ANCHOR_TTL_MS`），TTL 内不每键重查 UIA，否则连续打字会积压逻辑线程导致 HUD 慢数秒；卡片显示期间清空独立锚点新鲜度，卡片消失后重探。
9. **IME 兼容**：行内补全不能因拼音组字整体禁用（Cursor/Electron 会彻底不触发）；`Tab`/方向/Enter 等会被钩子接管的键仍按组字检测补放；Firefox/zen（`MozillaWindowClass`）走 TSF，跳过外部 IMM context 查询避免跨线程 HIMC 干扰组字；`TextActivity` 事件不调用 `ToUnicodeEx`；打字期间不注入 TSF。
10. **选区 HUD**：`mouse_hook` 记录拖选（≥4px）或双击选词手势与时间戳；仅在最新条目为文本/富文本、同前台窗口、手势与点击落点/时间匹配且新鲜（复制 30s、闲置 120s）时建立会话；点击别处/切窗/开始打字/打开主面板/点外隐藏即清空，避免拖窗口/滚动条产生幽灵 HUD。
11. **队列顺序**：列表点选入队（FIFO 必须保持最早入队为队首，不能被最后一项替换）；`Ctrl+Enter` 无多选标记也粘贴整个队列并出队，`Enter` 贴队首，`Ctrl+Shift+V` 全局批量；列表顺序、角标、粘贴/出队顺序必须一致，改动必补/跑队列回归测试。

## macOS 平台陷阱

1. **键盘 `CGEventTap`（`keyboard_hook_mac.rs`）**：会话级主动 tap；普通键一旦吞 down 必须吞 up；修饰键 `flagsChanged` 只记账并放行；`Cmd` 组合先原样路由，未命中再当 `Ctrl` 重路由；`Control/Cmd` 未命中绑定必须放行系统（保住 Cmd+C/V/Q）。需要辅助功能授权，未授权时每 2s 重试并弹授权框，期间不做键盘接管。
2. **键盘 tap 回调内禁止 AX 调用**：AX 跨进程可能阻塞导致 tap 被系统禁用；前台态由 120ms 观察线程写原子量，回调只读原子量。
3. **鼠标 tap（`mouse_hook_mac.rs`）**：只 listen-only；判断是否点外部/内部必须用 `CGWindowListCopyWindowInfo` 枚举本进程在屏窗口，不要靠旧窗口矩形（隐藏窗仍可能有历史 frame）。
4. **AX 坐标与安全框（`mac_ax.rs`）**：AX 坐标是 CG 全局左上原点，落窗前再换算 AppKit 坐标；`AXSecureTextField` 识别密码框走 AXValue 直填；AX 查询带消息超时，未授权返回空，不猜落点；不得在键盘 tap 线程直接调用。
5. **文件跳转（`mac_filejump.rs`）**：只认 `open-panel`/`save-panel`（AXIdentifier 优先、结构兜底）；Finder 当前目录取 `AXDocument`；跳转用系统 `Cmd+Shift+G` → 路径 → 回车，不注入宿主进程。
6. **Touch ID 快速解锁（`hello.rs`）**：`LAContext` `DeviceOwnerAuthentication`（Touch ID/登录密码）只解锁登录钥匙串里的会话 key，不存主密码；钥匙串项按服务名稳定保存，退出/锁定清理逻辑与 Windows DPAPI 对齐。
7. **OCR / Spotlight**：Vision 用 `VNRecognizeTextRequest` accurate（zh-Hans/zh-Hant/en-US），词框 `boundingBoxForRange:` 后翻左上坐标；Spotlight 用 `mdfind` + `kMDItemFSName` 通配、`parent:` 走 `read_dir`，单查 200–400ms，超时预算下限 1.5s。

## 剪贴板写入与检索陷阱

- **写剪贴板必须单周期原子写 + 真实等待重试**：`paste.rs::write_clipboard_atomic` 一次 `OpenClipboard` 内 `EmptyClipboard` + 写全格式，失败 `sleep(15ms)` 重试 20 次。不要用 `clipboard-rs` 的 `clear()`+`set_text()`（两周期，中间失败会留空剪贴板），也不要信 `new_attempts` 的假重试（只 `Sleep(0)`）。Electron 目标（Cursor/VS Code 等）异步读剪贴板，重叠概率高；失败必须可见提示/日志，不能静默。
- **拼音搜索走 `payload_search` 窄表**：拼音列不要和 `image_blob` 同表扫描（前导通配会跨溢出页，实测慢 20–30 倍）；窄表由 `payloads` 上三个触发器自动同步，回填走 `INSERT ... SELECT` 不会重复触发。深搜才 JOIN `payloads`。`payload_search` 行数应与 `entries` 一致。
- **FTS 迁移纪律**：只有 v1/v2→v3 需要重建 FTS；后续迁移走 `ALTER TABLE + 回填`，不在 `Store::open` 同步路径做秒级全量重建。FTS5 trigram 对两字中文词召回为 0，不可单独替代 LIKE。
- **分页**：浏览态 keyset 行值比较 `(pinned, created_ms, id) < (...)` + 总量占位窗口；不要用 OR 展开（索引失效），不要用时间游标冒充融合排序。占位行不得被当成真实条目粘贴/删除/计数。

## 托盘 / 热键 / 鼠标钩子静默失效

1. **托盘图标 `hIcon` 不能为空**：空 HICON 时 `Shell_NotifyIconW(NIM_ADD)` 返回成功、右键菜单正常但不显示图标；`tray::spawn` 必须带首帧图标状态，资产失败有内置兜底；`Data/tray.log` 记 `NIM_ADD ok icon=... src=asset|fallback`。
2. **呼出修饰键断链**：见「输入陷阱 #2」；面板可见期间新按 Alt 走单击菜单语义；注入事件带 `dwExtraInfo` 标记防自触发，但不要一律跳过 `LLKHF_INJECTED`（输入法/热键软件合成事件也需断链）。
3. **点击外部隐藏判内部**：常驻隐藏窗口的 `GetWindowRect` 仍返回旧矩形；必须 `IsWindow` + `IsWindowVisible` 且矩形命中才算内部，`GetWindowRect` 失败判外部，否则面板可能永远关不掉。排查看 `Data/hotkey_debug.log`（`CLIPX_DEBUG=1`）、`Data/hwnd_ops.log`。
4. **Win+V 接管**：从真实 `Win↓` 开始接管（否则松 Win 弹开始菜单）；接管期间物理态不可信，`latch_mask`/`hotkey_modifiers` 并入 `win_taken()`；看门狗跳过 Win 家族并 5s 超时自愈；每次 V 按下都必须进热键处理（`used` 只决定语义，不决定是否处理）。

## 密码库 `bw serve` 生命周期

- `Data/bw_serve.json` 必须同时记 **port + app pid + daemon pid**；认领条件：daemon pid 活着、确实是 `bw.exe`、`/status` 通；旧格式/异常直接删锁文件，防 PID 复用认领旧 daemon。
- 正常退出要杀掉认领/自起的 daemon（非子进程用 `taskkill /F /PID`，先验明是 `bw`）并删锁文件，避免孤儿占满 8087–8099 端口。
- 解锁优先 daemon，失败（除未登录外）自动回落 CLI unlock；每次 serve 解锁成功后补一次 CLI unlock 拿回会话 key。
- 前台匹配 host 核心词用整词匹配（`has_word`），禁止子串（`open` 会命中 `opencode-desktop`、`app` 会命中 `AppData`）。
- 排查：`Get-Process bw`、`Get-NetTCPConnection -State Listen` 看 8087–8099、`http://127.0.0.1:<port>/status`。

## 数据与老版导入

- 便携数据目录：exe 同级 `Data/`（`clipx.db`、`settings.json`、`ocr-models/`、`bin/`、`bw_serve.json`、调试/崩溃日志）。
- 老版 WPF 历史库首启后台自动导入（`wpf_import::spawn_auto_import`，候选路径：`%LocalAppData%\ClipboardX\clipboard_history.db` → 同级 `Data/` → `../clipboard/Data/`），写 `Data/.wpf-import.json` 后不再自动跑；手动 `clipx --import-wpf <db>`。其余不再展开。

## 真机验证提示

- 涉及 `SendInput` / 窗口捕获 / 焦点 / 输入法 / CGEventTap / AX 的验收必须在真实交互桌面完成；受限进程可能出现 `SendInput`/`BitBlt` 全失败（与锁屏症状相似），先确认执行环境权限。macOS 需先在“系统设置 → 隐私与安全性”授予辅助功能权限。
- 改代码后至少：`cargo test -p clipx-app --bin clipx`（或全量 workspace）→ 构建 → 结束运行中的 clipx.exe → 启动验证。
- 日志与快照检查时记得还原临时改动的 `settings.json`；排查残留提权实例可用 OpenProcess+TerminateProcess 或任务管理器。