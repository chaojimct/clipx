# clipx 路线图

> 状态：v3.5 · 2026-12-30 · 当前版本 **v0.16.10**（修复「副屏窗格尺寸只有一半 / 切换文件后不显示 / 主副屏拖动后错位」：三处根因叠加 —— ① 预览处理器线程处在 DPI 虚拟化坐标系，`SetRect` 造出的 `ClipxPreviewHandlerWindow` 实测只有 155×292 且贴着屏幕外，新增 `DpiPm2Scope` 在窗口几何操作期间把线程切到 PerMonitorV2；② GPUI 的 `Window.scale_factor()` 跨屏后不刷新，`PanePlace` 改用 `window.scale_factor()` 折算逻辑尺寸并新增 `nudge_pane_dpi()`（`WM_DPICHANGED` 建议矩形宽 +1px 迫使 `WM_SIZE → bounds_changed`）；③ `SetWindow` 换父窗口后同步 `ui.parent`，避免矩形基准归一误判；诊断日志改为默认关闭（`CLIPX_PANE_TRACE=1` 才写盘）。副屏实测窗格 309×517 稳定、主副屏来回移动 `1.00 ↔ 2.00` 自动切换。0.16.9 修复「只要资源管理器在副屏（100%），预览窗格内容就放大一倍，不用拖动也复现」修复「只要资源管理器在副屏（100%），预览窗格内容就放大一倍，不用拖动也复现」：真因是浮窗在主屏创建、隐藏状态下被 `SetWindowPos` 直接挪到副屏，系统不给隐藏窗口发 `WM_DPICHANGED`，GPUI 的 `scale_factor` 停在主屏 2.00；且即便补发消息，建议矩形与当前物理尺寸相同就不产生 `WM_SIZE`，GPUI `bounds` 仍停在旧 DPI 折算值，每帧把窗口拉回小尺寸，与落位反复拉扯。改法：`rect_target_scale` 按目标屏 DPI 折算排版尺寸、`sync_hwnd_dpi_to_rect` 在 HWND ops 阶段先错开 1px 再同步补发 `WM_DPICHANGED`、窗格改为先亮窗再落位、空格浮窗同步接入，并新增 `--pane-demo <path> [x,y,WxH]` 自检入口；副屏实测 760×560 @96dpi、`scale=1.00`，主屏 200% 无回退。0.16.7 修复「双屏不同 DPI 之间拖动后资源管理器预览窗格内容缩成一条」：窗格逻辑尺寸统一走 `pane_logical_size`（物理矩形 ÷ GPUI 自己的 `scale_factor`），`Frame` 与 `PanePlace` 两处不再各写一份口径、也绝不用 Explorer 预览宿主子窗口的 DPI（混合 DPI 下它停在旧屏 96dpi，逻辑宽被算成 2 倍）；定位心跳 200ms→50ms，跨屏被 `WM_DPICHANGED` 建议矩形改小后尽快钉回。0.16.6 文案与实现逐条对齐：出厂热键 `Ctrl+`` 不再被说成「推荐 Alt+`` 躲 Win+V」、按住功能键只认 `↑↓←→`（PgUp·PgDn 从未映射）、「不穿透」按 `pass_through_combo` 真实口径改写（Win+* / Alt+Tab / Alt+F4 仍放行）、Tab 只四档循环（代码/链接/颜色/短语在底栏类型菜单）、文件快搜快选是 `Ctrl+1…9`；面板快捷键速查 9 行补齐英/繁与 macOS 键位。0.16.5 修复「跨屏 / 混合 DPI 下预览错位与空白」：空格浮窗与资源管理器窗格浮窗一律按 GPUI 自己的 `scale_factor` 折算物理/逻辑（不再用 monitor effective dpi，也不再拿 Explorer 子窗口 DPI 折算窗格宽）；空格浮窗新增 250ms 尺寸自愈（物理矩形被系统 `WM_DPICHANGED` 改掉就重钉，GPUI bounds 与排版尺寸差 >2px 就按真实 bounds 修正并重画）；docx 虚拟列表块高加下限，杜绝「块高 0 → 正文整片空白」；新增 `--space-demo <path> [WxH]` 真机自检入口。0.16.4 修复「呼出后用 Ctrl 全局快捷键会吞 Ctrl」：断链清理注入改为按物理 Ctrl 状态决策（用户按着就只补修饰键抬起、不再注入 Ctrl 对）、注入的 `Ctrl↑` 不再改写记账、Ctrl 自愈从「替你注入抬手」改成「只补记账」、面板可见时未绑定的 Ctrl/Win 组合键一律放行；0.16.3 修复「图片条目预览被 OCR 文字顶替」：文件型图片条目采集时把原图（≤4MiB）留档进 `payloads.image_blob`，预览按「原路径 → 入库原图 → 入库缩略图 → 明示原图已不在磁盘」四级兜底；0.16.2 修复安装后无图标：新增 `build.rs` 把 `assets/clipboard.ico` + VERSIONINFO 编进 exe、`win_icon` 给所有窗口设 `WM_SETICON`、Inno 补 `SetupIconFile` / 快捷方式 `IconFilename`；0.16.1 为托盘一键修复剪贴板 + 更新器黑窗/进度提示闪烁修复；0.16.0 为面向 Agent 的只读 MCP 服务：Streamable HTTP `127.0.0.1:52888` + `--mcp-stdio`、Bearer 令牌、5 个只读工具、设置页服务状态 / 工具清单 / 一键添加至 Claude Desktop·Cursor·VS Code·Windsurf·Claude Code、托盘直达、引导页插件步骤与 `docs/MCP.md` 同步）。完整历史见 [CHANGELOG.md](../CHANGELOG.md)。

## 1. 当前状态

clipx 已形成以 Windows 为主力、macOS 核心链路可用的完整日用形态：

- **剪贴板核心**：文本/富文本/图片/文件采集、blake3 去重、SQLite WAL + FTS5、schema v13（含 `file_ocr` 文件图片 OCR）、keyset 分页、搜索下推、拼音模糊搜索、置顶/短语/过滤/保留/容量。
- **GPUI 主面板**：无焦点置顶、键盘钩子路由、预览（文本/图片/OCR/富文档原生渲染/链接）、主题/材质/布局/密度/主题色/透明度。
- **批量队列**：FIFO/LIFO、`Alt+/` 切换、队列 HUD 独立锚点固定落位、行内卡片贴 HUD 右侧、候选窗避让、队列空 `F0/L0` 常显、列表入队顺序与出队一致性回归。
- **行内补全与定位栈**：Windows TSF 信标 x64/x86 注入 + `GetTextExt`、UIA/光标/几何回退、多屏混合 DPI 归一化、只读选区锚点、150ms 平滑跟随动画（可配置）；`inline_match_mode` 三档匹配、当前应用亲和与稳定排序、排除应用、剪贴板备份恢复与高权限兜底、结构化诊断日志；macOS AX 定位（`AXBoundsForRange`/安全框/控件框）与共用浮层/动画。
- **OCR 与文档预览**：Windows RapidOCR 默认精度引擎 + Media OCR 回退、行/词框交互复制；macOS Vision（行/词框）；富文档原生预览（`xdoc-model` + `xdoc-gpui`：docx/doc/odt/ott/msg、xlsx/xlsm/xls/ods/ots/csv/tsv、pptx/ppt/odp/otp、md/markdown/mdown、PDF 页面光栅；docx/md 虚拟滚动、xlsx 多表标签/选中格/首屏快照+后台整表补全、pptx 虚拟滚动/首屏前 3 页+后台补全/绝对坐标版式与独立备注块、PDF 多页翻页 + 长页滚动；RTF 文本摘录）。
- **Windows 增强**：文件对话框跳转（ShellNavigate）、Everything/FindX 快速查找、Bitwarden/Vaultwarden 只读填充（登录类条目 + 多 URI、严格 host 匹配与自动弹出收紧、`bw serve` 锁文件 / 孤儿回收 / 健康自检、空闲与锁屏自动锁定、填充角色守卫与多步骤重探、Windows Hello / 内置 `bw` 下载）；macOS 为识别与填充（自动弹出与自动锁定以 Windows 为主）。
- **macOS 核心支持**：AppKit/GPUI 无焦点浮层与菜单栏、CGEventTap 键盘/鼠标（Cmd 重路由 Ctrl、修饰键放行）、AX 光标与文件跳转（`Cmd+Shift+G`）、Cmd+V/AX 直填、Vision OCR、Spotlight（`mdfind`）、Touch ID/钥匙串快速解锁、登录项自启、ad-hoc 签名 dmg。
- **界面语言与新手引导**：`i18n` 模块（`ZhCn` / `ZhTw` / `En`，Windows 按 `GetUserDefaultUILanguage`、其他平台按 `LC_ALL`/`LC_MESSAGES`/`LANG` 解析「跟随系统」，繁中经词表 + 字表转换）；设置、托盘菜单、主面板关键 chrome、引导页均已本地化；`onboarding` 状态机区分首次安装 / 升级 / 手动三种模式与步骤表；`gpui_onboarding` 引导窗逐步引导关键功能并即时写回配置，其中「输入增强五件套」专页逐项说明触发 / 操作 / 快速试用并提供即时生效的启用开关。项目官网（`site/`）经 GitHub Pages 发布。
- **只读 MCP 服务**：`crates/clipx-app/src/mcp.rs` 提供 Streamable HTTP（默认 `127.0.0.1:52888`，`POST /mcp`）与 `clipx --mcp-stdio` 逐行 JSON-RPC；Bearer 令牌认证、Origin 白名单、只读工具 `list_recent_clipboard` / `search_clipboard` / `get_clipboard_item` / `get_clipboard_stats` / `list_clipboard_sources`；设置页「MCP 服务」展示状态 / 端点 / 统计 / 工具清单并支持客户端配置一键写入或复制片段；托盘 / 菜单栏直达；`docs/MCP.md` 说明协议、安全边界与排障。
- **系统集成**：托盘/菜单栏、热键、自启（Windows 计划任务 / macOS 登录项）、通知、更新检查/自动更新、便携数据目录。

老版 Windows ClipboardX（WPF）历史库已支持首启自动导入 / `--import-wpf` 手动重跑，不再维护迁移专项路线。

## 2. 已完成里程碑

| 阶段 | 交付 |
|---|---|
| M0 骨架 | workspace、事件监听 → core 去重 → SQLite、无焦点弹窗、连续复制验收 |
| M1 Windows 日用 | 键盘导航、拼音搜索、粘贴回写 + ClipboardGate、托盘、设置持久化、单实例 |
| M2 图片与 OCR | 图片采集/缩略图/懒加载、OCR 回填、4K 预览限长边、图片容量独立裁剪 |
| M3 打磨与老库导入 | 多屏定位、收藏、右键菜单、自启、预览；老版 WPF 历史库自动导入 |
| M4 Everything | WM_COPYDATA IPC 协商与检索、资源管理器快速查找 |
| M5 FileJump | 原生 ShellNavigate DLL 复用、对话框检测/路径采集/注入、WPS 排除、快速查找整合 |
| v0.10.x 能力线 | OCR 行/词框选复制、RapidOCR 拓展包、文档预览、历史分页 + 搜索下推、融合排序/拼音 blob v2、密码库只读填充、行内补全、TSF 光标、队列 HUD 与平滑跟随、只读选区锚点 |
| macOS 核心支持（2026-12-20，随 v0.10.44 发布） | AppKit/GPUI 无焦点浮层与菜单栏、CGEventTap 键鼠、AX 光标/密码框/文件跳转、Vision OCR、Spotlight、Touch ID/钥匙串、Cmd+V/AX 直填、登录项自启、`scripts/build_macos.sh` dmg |
| 富文档原生预览（2026-12-21，v0.10.45） | 迁入 FindX 抽库 `xdoc-model`/`xdoc-gpui`/`findx2-pinyin`；`PreviewFloat` 原生渲染 docx/xlsx/pptx/md，docx/md 虚拟滚动、xlsx 多表/选中格、docx 内嵌图片缓存；RTF/PDF 文本摘录保留；修复 Markdown 嵌套列表块顺序与编号 |
| 跨平台 PDF 页面预览（2026-12-21，v0.10.46） | `xdoc-model` 的 `pdf` feature 从 pdfium 切换为纯 Rust `hayro =0.10.0`（MSRV 1.92），删除所有 pdfium 依赖；新增 `pdf::PdfDocument`/`PdfPage` 光栅与 CJK 系统字体回退、`examples/pdf_render`；`xdoc-gpui` 新增 `pdf_page_image`/`render_pdf_image`/`render_pdf_page`；`clipx-doc` 新增 `RichDoc::Pdf` 首页预热 + 文本摘录降级；`PreviewFloat` 原生 PDF 页面 + 上一页/下一页 + 错误重试；FindX 等其他调用方可直接复用 |
| 预览体验三合一（2026-12-21，v0.10.47） | 文件条目内图片逐文件自动 OCR（schema v13 `file_ocr`，聚合参与搜索）；多文件条目缩略条/左右键逐文件切换与富预览；`SelectableStyledText` 让 docx/Markdown/pptx/xlsx/PDF 文本层可拖选/双击选词/复制选区，xlsx 预截断 + 格浮层 occlude，PDF 文本层 `PdfTextLine`/`extract_text_lines`，顶栏「复制选区」+ 全局 Ctrl+C 入库；同步 `xdoc-model`/`xdoc-gpui` 到 FindX |
| PPT 幻灯片版式预览（2026-12-25，v0.10.48） | `xdoc-gpui` 新增 `render_pptx_deck`：按预览宽等比缩放幻灯片，渲染背景/母版装饰/绝对定位形状/图片（裁切/旋转/翻转，`ImageProvider::image_box`）/表格/组合/可选中文本，备注过滤模板占位符后置于卡片下方独立块；无 layout 的传统 `.ppt` 保留文字流回退；`xdoc-model` 备注解析跳过日期/页码/页眉页脚占位符 |
| 大 PPTX 渐进秒开 + 虚拟滚动（2026-12-25，v0.10.48） | `xdoc-model::pptx::{parse_fast, FAST_PREVIEW_SLIDES}` 首屏只解析前 3 页（`Deck::truncated/total_slides`，30MB/93 页真实文件 debug 893ms→69ms）；`clipx-doc::pptx_full_preview` + `clipx-pptx-full` 后台线程补全完整 Deck 并原位替换；`xdoc-gpui::render_pptx_slide` + `gpui_kit::list` 虚拟滚动、未解析页占位卡片、右侧细滚动条；多文件切换条单行省略 + 可见项按剩余宽度加宽（上限 168px） |
| 设置与悬浮球体验修复（2026-12-25，v0.10.48） | 修复设置窗无标题/点击穿透/不可拖拽关闭，设置页按子分组卡片重构、下拉选择器改锚定浮层不推挤页面；修复右键切换内容预览触发 UAC 闪退；悬浮球新增右键菜单、双击间隔阈值可配置、拖动时剪贴板弹窗跟随；双击悬浮球直达粘贴改为挂起单击等双击窗口，弹窗全程不闪现 |
| 资源管理器预览窗格跟随修复（2026-12-26，v0.10.49） | 窗格浮窗去掉 `window_min_size`（GPUI 折成 `WM_GETMINMAXINFO` 最小跟踪尺寸会钳制 `SetWindowPos`），浮窗与 Explorer 预览子窗逐像素一致、不再溢出 Explorer 右边界；`set_pane_z_above_owner` 在已紧贴 owner 正上方时改用 `SWP_NOZORDER`（原先拿 `GW_HWNDPREV(owner)`＝窗格自己当 `hWndInsertAfter` 是静默 no-op，移动/缩放全丢 → 拖 Explorer 不跟随、延迟数秒）；`spawn_pane_watcher` 每 ≈200ms 心跳复报 `PanePlace`，GPUI 侧比对窗口实际矩形与 z-order（点一下 Explorer 会把窗格压到预览宿主窗后面）并强制重新落位 |
| 按住功能键 + 方向键导航（2026-12-26，v0.10.50） | 面板呼出后按住功能键（Alt+` 的 Alt / 默认 Ctrl+` 的 Ctrl / Win+V 的 Win）：`↑/↓` 上下选择、`←/→` 左右翻页（多文件预览逐文件切换，否则滚一屏），导航即算「轮选过」，松开功能键直接粘贴当前条并关窗；`keymap::Flags.summon_mod_held` + `route` 第 6 段、`gesture::cycle_nav`、`KeyEvt::CycleStep/CyclePage`、`logic::{cycle_step,cycle_page}`；Win 接管新增 `WIN_CYCLE_NAV` 会话位，置位期间方向键转面板导航 + `WIN_CONSUMED_KEYS` 成对吞掉，不合成 Win 组合；修复 `set_visible(true)` 误清 `WIN_CYCLE_NAV` 导致 Win 方向键仍穿透，补真实时序回归用例与全局态测试锁 |
| 国际化与引导页（2026-12-26，v0.11.0） | 新增 `i18n.rs`（`Lang::{ZhCn,ZhTw,En}`、`t/tf/tr`、英文词典、繁中词表 + 字表、`GetUserDefaultUILanguage` 系统语言解析），`settings.language`（`system` / `zh-CN` / `zh-TW` / `en-US`，默认跟随系统）即时生效并联动托盘 / 引导；`section.rs` 全量本地化设置项并新增「常规 → 界面 → 界面语言」；新增 `onboarding.rs` + `gpui_onboarding.rs` 分步引导窗（首次安装 / 升级 / 手动三种步骤表，欢迎、本版新功能、呼出热键、粘贴方式、关键功能、外观、完成摘要），当场写回语言 / 热键 / 粘贴 / 主题 / 悬浮球 / 自启 / 更新检查；`onboarding_version` 记录已看版本避免重复弹出，托盘 / 菜单栏新增「新手引导」；重写 README、补齐 MIT LICENSE，新增 `site/` 官网与 `.github/workflows/pages.yml` 部署 |
| 输入增强五件套引导页（2026-12-26，v0.12.0） | `onboarding.rs` 新增 `Step::Enhancers`（首次安装 / 手动引导 7 步、升级引导 6 步，位于核心功能之后、外观之前），`OnboardingSnapshot` 新增 5 个增强开关字段与 `enhancers_enabled()`；`gpui_onboarding.rs` 渲染五张增强卡（文件夹快速跳转 / 文件快搜 / 预览窗格替代 / 空格预览 / OCR），每张含平台标注、一句话说明与「如何触发 / 如何操作 / 快速试用」三行提示，右侧「已启用 / 未启用」开关复用 `AppEvt::CfgBool`（`fj` / `qf` / `shellprev` / `spaceprev` / `ocr`）即时落盘、`apply_live_settings` 扇出并由 `push_onboarding` 回推刷新，预览处理器注册失败沿用既有回滚；完成页摘要新增「输入增强：N / 5 项已启用」，欢迎页与升级亮点同步植入五件套介绍；`i18n.rs` 的 `EN_ONBOARDING` 补齐英文翻译（繁中沿用词表 + 字表） |
| 全界面多语言与悬浮球 / 队列前置引导（2026-12-26，v0.13.0） | 主弹窗 / 悬浮球 / 引导 / 设置 / 对话框接入简中 / 繁中 / English 三语并即时切换；首次与升级引导把全局悬浮球与 FIFO / LIFO 队列步骤排到欢迎页后最前，队列步骤改为「默认普通模式 + 两种特殊模式介绍 + 一键试用并自动恢复」；官网与 README 同步 |
| 引导页效率巡礼（2026-12-27，v0.14.0） | 引导页 Features 页重构为两列六卡（数字快贴与多选、快捷短语、快捷键与类型筛选、右键菜单与粘贴为文件、隐私与数据、外观与可选增强），升级引导扩为 10 步；呼出热键步补「按住方向键 · 连点轮选，松开直接粘贴且不穿透」；官网 / README 接入实拍组图与完整特色功能 |
| 行内补全与只读密码库产品化（2026-12-27，v0.15.0） | WP1.1–WP1.6 + WP2.1–WP2.7：行内补全设置补齐（排除应用、三档匹配）、store 召回与稳定排序过滤、120/280/650ms 自适应跟随、剪贴板备份恢复与高权限提示、诊断日志与引导卡；密码库登录条目与多 URI 模型、严格 host 匹配与自动弹出收紧、`bw serve` 锁文件 v2 / 孤儿回收 / 健康摘要、状态向导与只读自检、空闲 / 锁屏自动锁定、填充角色守卫 / 多步重探 / 剪贴板恢复 / 结构化日志、引导直达入口与 README / 官网能力边界同步 |
| 只读 MCP 服务（2026-12-27，v0.16.0） | `mcp.rs` 实现 Streamable HTTP（默认 `127.0.0.1:52888`）与 `--mcp-stdio`、Bearer 令牌、会话 / 统计与重启；5 个只读工具覆盖历史、深度搜索、条目详情（含 OCR 摘要）、统计与来源；Claude Desktop / Cursor / VS Code / Windsurf / Claude Code 一键写入合并配置或复制片段；设置页「MCP 服务」状态 / 工具清单 / 一键添加，托盘与 macOS 菜单栏直达；引导页第三张插件卡、升级 What's New、`docs/MCP.md`、README、官网与 `shot-mcp-settings.webp` 同步 |

## 3. 后续计划

### 3.1 近期维护
- **三平台构建与真机验证**：保持 Windows 全量回归；macOS 核心链路与 Linux 构建骨架在 CI 绿灯；macOS 按真机反馈继续打磨 AX/IME/多屏，Linux 桌面后端按需推进，不阻塞 Windows 主线。
- **定位与兼容回归**：持续覆盖企业微信（主屏/副屏、x86 宿主）、微信、Cursor/Electron、zen/Firefox、Edge/Chromium、中文 IME 组字。
- **性能基线更新**：在大库、万条历史、连续图片/OCR 场景记录内存与搜索/翻页耗时，继续守住“列表查询不碰大字段、搜索下推、锚点探测节流”。
- **文档随代码同步**：版本、README/PRD/ARCHITECTURE/INTERACTIONS/KEYMAP/VISUAL_SPEC/CLAUDE 与 CHANGELOG 同一提交更新。

### 3.2 中期演进
- **输入增强 runtime**：沿 `clipx-host` quirks 表 / 窄腰模型 / 平台 trait 继续收敛按应用特判与内部插件事件（见 [runtime-design.md](runtime-design.md)）；新应用适配优先加表行，不散写 if。
- **行内补全与浮窗体验**：继续打磨候选窗避让、复杂宿主锚点、多屏/混合缩放边界；保持默认关闭、可配置、不破坏 IME。
- **可选能力维护**：密码库、文件跳转/快速查找的兼容跟随外部工具更新（Everything 版本、WPS/对话框变化、Bitwarden CLI 版本）。
- **跨平台后端**：在保持 core/store/OCR/文档纯库边界的前提下，继续补强 macOS 真机兼容与 Linux X11/Wayland 后端（详见 [CROSSPLATFORM.md](CROSSPLATFORM.md)）。

### 3.3 非目标（暂缓）
- 云同步、移动端、自建密码库、第三方插件市场、AI 助理模式。若启动需单独立项并更新 PRD。

## 4. 遗留验证与已知欠账

以下为已知需要在真实交互桌面环境人工复核或后续单开的项（工具宿主无法覆盖全部 UI/输入注入场景）：

| 项 | 状态/入口 |
|---|---|
| macOS 真机全链路：辅助功能/输入监控授权、CGEventTap 键鼠、AX 定位与行内/队列浮层、Cmd+V/AX 直填、文件跳转、Touch ID、菜单栏/登录项自启 | 核心实现已落地（2026-12-20，随 v0.10.44 出 ad-hoc dmg）；真机细节待持续验证 |
| Linux 桌面监听/粘贴/热键/托盘 | 未落地（当前仅构建骨架） |
| 企业微信/微信主屏副屏、Cursor/Electron、zen 中文 IME、Edge HUD 跟手 | 本轮 v0.10.43 前已多点真机回归；发版后按 INTERACTIONS §6 抽检 |
| 高完整性（管理员）目标粘贴降级提示 | 真机提权/非提权各一轮 |
| Win+V 替换副作用（开始菜单、松 Win、连按） | 1–2 次真机回归 |
| Electron（WorkBuddy）弹窗相对输入框定位在对话小窗/首页偶发不贴合 | 已知遗留，单开处理，不退回几何估算堆叠 |
| Everything / FindX 活体查询 | `cargo test -p clipx-everything -- --ignored`（依赖本机服务） |

## 5. 发版检查清单

1. `cargo check --workspace --all-targets` 确认无新增警告；`cargo test --workspace --locked` 0 failed；`cargo test -p clipx-app --bin clipx` 全绿（活体/手动测试保持 `#[ignore]`）。
2. 版本号同步：根 `Cargo.toml` workspace version、`Cargo.lock`（非 `--locked` 刷新）、`scripts/clipx.iss`（`AppVersion` + 四段 `VersionInfoVersion`）、`.github/workflows/release.yml` 默认版本、README/文档状态头。
3. CHANGELOG：把 `Unreleased` 内容归入新版本段并写日期。
4. `cargo build --release --locked -p clipx-app --bin clipx` 通过；本机安装并启动验证；Windows 随包 DLL（TSF x64/x86、ShellNavigate x64/x86、DirectML）与 exe 同目录。
5. `git add` → `git commit` → annotated tag `vX.Y.Z` → `git push origin main` + `git push origin vX.Y.Z` → 检查 GitHub Actions CI/Release 绿灯。
6. 复核 `git diff --stat` 与关键文档行，确保文档改动真实落盘。