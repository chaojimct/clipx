# Changelog

本项目遵循里程碑发版（见 docs/ROADMAP.md），tag `v*` 触发 CI。

## v0.16.10 — 2026-12-30

### 修复：资源管理器预览窗格在双屏混合 DPI 下的显示异常（副屏尺寸不对 / 切文件后消失 / 拖动后错位）

在 **主屏 200%（2880×1920，DPI 192）+ 副屏 100%（1920×1080，DPI 96）** 的真实双屏上逐窗口取证，修复三处彼此叠加的根因：

1. **预览处理器线程处在 DPI 虚拟化坐标系（`ClipxPreviewHandlerWindow` 被缩成一半 / 摆到父窗口之外）**
   - 实测（`pane-handler.log`）：同一台机器上，Shell 交给我们建子窗口的父窗口 `0x805C0`，在 pmv2 探针里是 `4166,273 309×583`，但处理器线程 `GetWindowRect(parent)` 读到的是 `8332,546 0×0`、`GetAwarenessFromDpiAwarenessContext(th)` 为「非 PerMonitor」—— 线程处于 2 倍虚拟化空间，于是 `SetRect(0,0,309×583)` 造出来的真实窗口只有 `155×292`，并且贴着屏幕外。
   - 修法：新增 `DpiPm2Scope`（`SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)` + Drop 还原），在 `create_ui`、`Ui::set_rect` 的窗口几何操作期间把处理器线程切到物理像素坐标系。修复后实测：`create-geo` 里 `th=0x22 th_aw=DPI_AWARENESS(2)`、`parent=(4166,273,309,583)`、`child=(4166,273,309,583)`，与 Explorer 完全一致。
2. **GPUI 窗口的 `scale_factor` 跨屏后不更新（内容放大一倍/字号巨大）**
   - GPUI 的 `Window.scale_factor()` 只在 `bounds_changed()`（由平台 `WM_SIZE` 触发）时从平台层重读；窗口被我们 `SetWindowPos` 摆到另一块屏幕时系统不会补发 `WM_DPICHANGED`，且即使收到、建议矩形与当前相同也不会产生 `WM_SIZE`。
   - 修法：`SpacePreviewMsg::PanePlace` 改用 `window.scale_factor()` 折算逻辑尺寸（不再用 Explorer 子窗口的 DPI），并新增 `nudge_pane_dpi()`：当 GPUI 的 scale 与目标屏不一致时，后台线程 `SendMessageTimeoutW(WM_DPICHANGED)` 投递「建议矩形宽 +1px」，迫使 GPUI 走一次 `WM_SIZE → bounds_changed` 刷新 scale，下一拍心跳自愈贴回精确矩形。
   - 实测：副屏 `child_scale=1.00 / gpui=1.00 / lw=309.0`；主屏 `child_scale=2.00 / gpui=2.00 / lw=309.0`；`[nudge-dpi] cur=192 want=96 sent=true after=96`。
3. **`SetWindow` 换父窗口后未更新 `ui.parent`**：后续矩形归一（屏幕基准 → 父客户区）会拿旧父窗口判断，导致 `client_rect_for` 误判。已同步更新。

**回归自证（真实双屏 + 真实 Explorer 窗口树）**：副屏新开窗口选中 png / pdf / png 反复切换，`Zed::Window` 实测始终 `309×517`、位于 Explorer 窗口内；主副屏来回移动后 `gpui` 自动在 `1.00 ↔ 2.00` 切换、窗格尺寸稳定。

**另外**：`pane-diag.log` / `pane-handler.log` 两份诊断日志改为默认关闭（仅在 `CLIPX_PANE_TRACE=1` 时写盘），避免窗格打开期间每拍心跳都写盘的常驻 I/O。

## v0.16.9 — 2026-12-30

### 修复：资源管理器预览窗格「直接打开一片空白」—— 预览子窗口被推到屏幕外

**现象**：资源管理器停在 100% 副屏、打开预览窗格，窗格区域**完全空白**；有时又能显示，但内容明显比以前小。0.16.8 把跨屏 DPI 折算修对了，这一版才摸到真正的错位来源。

**取证（枚举真实窗口树，非推测）**：主屏 200% / 副屏 100% 的机器上，副屏资源管理器窗口在屏幕 `(3092,147) 1391×753`，Shell 预览宿主 `Shell Preview Extension Host` 在 `(4166,283) 309×583`，而我们的预览子窗口 `ClipxPreviewHandlerWindow` 实测在 **`(8332,566) 309×583`**。

`8332 = 4166 + 4166`、`566 = 283 + 283` —— 子窗口位置被**多加了一次父窗口原点**，正好等于 2 倍的宿主屏幕坐标，于是跑到屏幕外（副屏右边界只到 4800）。主进程的窗格浮窗是贴着这个子窗口的屏幕矩形显示的，所以也跟着贴到屏幕外，用户看到的就是「窗格一片空白」。

**根因**：`IPreviewHandler::SetWindow` 的 `prc` 规范上是「相对 `hwnd` 客户区」，但 Windows 11 的 Shell 在这一路径上给下来的是**屏幕坐标**（至少在 Explorer 处于非主屏、混合 DPI 时如此）。我们把 `prc` 直接交给 `SetWindowPos`，而 `SetWindowPos` 对 `WS_CHILD` 子窗口要求的是**相对父窗口客户区**的坐标 —— 等于又加了一次父窗口原点。

**改法**：

1. 新增 `child_rect_in_parent(parent, rc)`：按父窗口的屏幕矩形判断 `prc` 是哪一种基准 —— 明显超出父客户区范围、却正好落在父窗口屏幕矩形里 → 判为屏幕坐标，用 `MapWindowPoints(HWND_DESKTOP → parent)` 转回父客户区；已经是客户区坐标（或父窗口在屏幕原点、两种基准等价）则原样使用。`create_ui` 与 `Ui::set_rect` 都走这一处归一。
2. `SetWindow` 切换父窗口后**同步更新 `ui.parent`**：Shell 会先用一个临时宿主窗口调一次 `SetWindow`，再换到真正的预览宿主；不更新的话后续归一化会按旧父窗口的屏幕矩形判断。
3. 新增处理器侧落盘日志 `%LOCALAPPDATA%\clipx\pane-handler.log`（记录 `SetWindow` 收到的矩形与归一前后结果）；主进程侧新增 `%LOCALAPPDATA%\clipx\pane-trace.log`（记录 `[pane-place]` / `[present]` / `[place-pane]` / `[dpi-sync]` 的矩形、`gpui_scale`、`win_dpi`）。GUI 子系统本来没有可见 stderr，这两份日志让这类问题能直接取证。
4. 新增 `--pane-host-demo <path> [x,y,WxH]` 自检：真实建出「顶层宿主窗 + 填满它的 `WS_CHILD` 子窗口」这对窗口，再走 `open_pane`，`GetWindowRect(child)` / `GetDpiForWindow(child)` 全部来自真窗口 —— 原来的 `--pane-demo` 用钉死的探针矩形短路了这些取值，所以复现不出这类错位。

**回归锁**：`rect_basis_tests` 四组断言（副屏宿主屏幕坐标要识别、正常客户区坐标不许误判、父窗口在原点时按客户区处理、主屏宿主同样要识别），`cargo test -p clipx-preview-handler` → **11 passed / 0 failed**。

**自检实测（副屏 `3000,200,760x560`，真实宿主窗口结构）**：`pane-trace.log` 显示 `rect=760x560@3000,200`、`gpui=1.00`、`win_dpi=96`、窗口实测 `760x560`，跨屏那次 `[dpi-sync] cur=192 target=96` 成功把 `GetDpiForWindow` 从 192 校正到 96。

## v0.16.8 — 2026-12-30

### 修复：只要资源管理器在副屏（100%），预览窗格内容就放大一倍 —— 不用拖动也会出现

**现象**：主屏 200%、副屏 100% 的机器上，资源管理器只要开在副屏并打开预览窗格，窗格里正文的字号就约两倍、每行只剩 2–3 个字，整页被裁。**不需要拖动窗口**，稳定复现。0.16.7 把「物理矩形 ÷ GPUI `scale_factor`」统一到两处口径后仍然错，因为问题不在折算公式，而在 GPUI 的 `scale_factor` 本身没跟上。

**根因（两层）**：

1. 浮窗一律在主屏创建，之后在**隐藏状态**下被 `SetWindowPos` 直接挪到副屏。Windows 不给隐藏窗口发 `WM_DPICHANGED`，GPUI 的 `scale_factor` 就一直停在主屏那档（2.00）。它随后按 2.0 排版：逻辑宽 = 物理宽 ÷ 2，内容按两倍宽绘制、被窗口裁掉，看到的就是「只剩中间两三个字」。
2. 即使补发 `WM_DPICHANGED`，若建议矩形与当前物理尺寸**完全相同**，系统不会发 `WM_SIZE`，GPUI 的 `bounds`（逻辑尺寸）仍停在旧 DPI 下算出的值（物理 ÷ 2）。于是它每帧把窗口拉回那个小尺寸，与我们的落位反复拉扯——实测窗口会停在 380×280（目标 760×560）。

**改法**：

1. 新增 `rect_target_scale(rect)`：排版逻辑尺寸按**目标矩形所在显示器**的 DPI 折算，不再按 `window.scale_factor()`。浮窗刚挪到副屏的那几拍 GPUI 还停在主屏那档，按它会算错；按目标屏算，等 DPI 消息生效后两者恰好一致。
2. 新增 `sync_hwnd_dpi_to_rect(raw, rect)`：`GetDpiForWindow` 与目标屏 DPI 不一致时，先把物理尺寸**错开 1px**（`(w-1).max(1)`，肉眼不可见），再同步 `SendMessageW(WM_DPICHANGED, dpi|dpi<<16, 建议矩形)`。1px 的差让随后的建议矩形产生真实尺寸变化 → 系统发 `WM_SIZE` → GPUI 按新 scale 重算 `bounds`。
3. 该校正放在 `place_pane_hwnd` / `place_space_hwnd`（HWND ops 阶段，已不持 GPUI 借用）：放在 `cx.update_window` 里做同步 `SendMessage` 会重入窗口过程、二次借用 App，直接 `RefCell already borrowed` panic（本轮实测踩到过）。空格浮窗同样接入。
4. 窗格模式改为**先亮窗再落位**：Windows 只在可见窗口跨屏移动时补发 `WM_DPICHANGED`，顺序反过来是静默的。
5. 新增 `--pane-demo <path> [x,y,WxH]` 自检入口：走真实 `pane_mode` 渲染链路，把窗格矩形钉到任意物理坐标，可在副屏复现/验收，不必在真实桌面操控资源管理器；`--space-demo` 也支持 `x,y,WxH` 了。

**验收（本机双屏：主屏 200% / 副屏 100%）**：

- 副屏 `3000,200,760x560`：窗口实测 **760×560 @96dpi**，GPUI `scale=1.00`，标题与正文一行到底、字号正常（截图对照 0.16.7 的「大字裁切」）。
- 主屏 `400,500,700x600`：`scale=2.00`、逻辑 350×300、渲染正常，无回退。
- `cargo test -p clipx-app --bin clipx --quiet` → **418 passed / 0 failed / 6 ignored**；`pane_float_logical_size_uses_gpui_scale` 增补三组源码回归锁：禁止用 `window.scale_factor()` 折算窗格、必须补发 `WM_DPICHANGED`、必须先错开 1px 触发 `WM_SIZE`。

## v0.16.7 — 2026-12-30

### 修复：双屏不同 DPI 之间拖动，资源管理器预览窗格内容「缩成一条」

**现象**：把资源管理器窗口从 100% 屏拖到 200%（或 150%/125%）屏，完全落到新屏后，右侧预览窗格里的正文只剩中间一列字、字号巨大、整片被裁——看起来就像预览「尺寸变得很小」。

**根因**：窗格浮窗的逻辑尺寸（GPUI 排版用的宽高）是按「物理矩形 ÷ Explorer 预览宿主子窗口的 DPI」折算的。首帧（`SpacePreviewMsg::Frame`）当时已改成按 GPUI 自己的 `scale_factor` 折算，但随后每 200ms 一次的定位心跳（`SpacePreviewMsg::PanePlace`）还留着旧口径 `let sc = scale.max(0.5)` —— 那个 `scale` 是 Explorer 子窗口的 DPI。混合 DPI 双屏下这个子窗口常停在旧屏的 DPI（96），于是逻辑宽被算成物理宽的 1 倍（该除 2），内容按两倍于窗口的宽度排版，只剩中间一列可见。两处口径不一致，是这次反复的根源。

**改法**：

1. 抽出唯一口径 `pane_logical_size(rect, gpui_scale)`：物理矩形 ÷ **GPUI 自己的 `scale_factor`**（GPUI 渲染时就是用它把逻辑换成物理的），并对非法/退化 scale 用 1.0 兜底。`Frame` 与 `PanePlace` 两处都只走这个函数，不再各写一份。
2. 窗格定位心跳从每 8 拍（≈200ms）提到每 2 拍（≈50ms）：跨屏瞬间系统会用 `WM_DPICHANGED` 的建议矩形把我们的浮窗改小/挪位，心跳负责尽快钉回 Explorer 的预览窗格矩形，消除「跟随延迟」的观感。
3. `CLIPX_DEBUG` 下新增 `[pane-dpi] child_scale=… gpui_scale=… rect=… logical=…` 诊断行，下次遇到跨屏问题能直接看出是哪边的比例错。

**测试**：`cargo test -p clipx-app --bin clipx --quiet` → **418 passed / 0 failed / 6 ignored**（新增 `pane_float_logical_size_uses_gpui_scale`：验证 100%/125%/150%/200% 与退化 scale 的折算，并用源码回归锁禁止 `scale.max(0.5)` 这类「拿子窗口 DPI 折算窗格宽」的写法再出现）。

## v0.16.6 — 2026-12-30

**引导页 / 面板 / 文档文案与真实实现逐条对齐（八处描述性错误 + 快捷键速查面板补齐三语）**

- **起因**：引导页「选择呼出快捷键」一步被指「文案是错的」。对着实现逐条核完，确认不是一句话的问题，而是同一批错误描述在引导页、面板底栏与快捷键速查、README、官网四处重复。
- **改法（对齐实现，不是改实现去迁就文案）**：
  1. **推荐热键与理由**：出厂默认其实是 `Ctrl+``（`settings.rs::default_hotkey`），原文写「推荐 Alt+`，避开与系统 Win+V 的冲突」——`Ctrl+`` 与 Win+V 毫无关系。改为「`Alt + `（少冲突）`」/「`Ctrl + `（出厂默认）`」，理由改成「VS Code、终端、JetBrains 常把 `Ctrl+`` 占作切换面板，撞车就换 `Alt+``」。
  2. **按住功能键的键位**：`gesture.rs::cycle_nav` 只映射 `↑↓←→`（单测明确 PgUp/PgDn 返回 None），原文却写「↑↓←→ / PgUp·PgDn」。删掉 PgUp·PgDn。
  3. **「不穿透」说过头**：`keymap.rs::pass_through_combo` 明确放行任何 `Win+*`、`Alt+Tab`、`Alt+Esc`、`Alt+F4`、`Alt+Space`、`Ctrl+Esc`。改为「这四个方向键由面板接管、不漏给系统（Alt+Tab、Alt+F4、Win+其他 等系统组合仍照常放行）」，引导页、悬浮球尾注、README、官网交互段同步。
  4. **Tab 筛选不是 8 档**：`logic.rs::cycle_filter` 只有 全部 → 文本（含富文本）→ 图片 → 文件 → 全部；7–8 档（代码/链接/颜色/短语）来自 `apply_filter_set`，是底栏「类型」菜单点选。原文「Tab 循环筛选 8 种类型」在 README、官网、面板底栏、面板快捷键速查里各写了一遍，全部改为「Tab 四档循环 + 底栏类型菜单」。
  5. **文件快搜快选是 `Ctrl+1…9`**：`KeyEvt::QfQuickSelect` / `reindex_labels` 给前 9 行标 1–9，原文写 `Ctrl+N`——连产品自身的 `explorer_quickfind.rs::DEFAULT_HINT` 也是错的。引导页、官网、README 与该 hint 一起改。
  6. **数字快贴**：`index_of_display` 只认 1–9（`Ctrl+0` 无效），且「主键」指面板主键（默认 Ctrl）。明确写成「`Ctrl+1…9` 快贴当前列表第 N 条（主键默认 Ctrl，可设改）」。
  7. **快捷键速查面板（F1）**：「主键+N 快贴当前可见序号」同上改法；「Tab 筛选类型」同上改法。
  8. **快捷键速查面板原来整块没进多语言**：9 行中文在英文/繁中界面下原样回退中文。这次给 9 行全部补上英文与 macOS 三元组（Control / Option / fn+Delete 键位差异），并同步 `EN_POPUP` 与 `MAC_TEXT`。
- **同步面**：`gpui_onboarding.rs`（热键步 desc + 两个选项 + 如何触发 / 如何操作 + Welcome 卡 + 悬浮球尾注 + Features 两张卡 + 文件快搜 how）、`i18n.rs`（MAC_TEXT / EN_ONBOARDING / EN_POPUP 三表）、`gpui_popup.rs`（`HELP_LINES` 两行）、`explorer_quickfind.rs`（`DEFAULT_HINT`）、`README.md`（4 处）、`site/app.js` 与 `site/index.html`（中英 6 处）。
- **测试**：`cargo test -p clipx-app --bin clipx --quiet` → **417 passed / 0 failed / 6 ignored**。新增两条回归锁：`onboarding_and_help_copy_match_implementation`（源码里再出现「Ctrl+N 快选」「PgUp·PgDn + 按住功能键」「Tab 筛选 文本/代码」「主键+N 快贴当前可见序号」「绝不会穿透给系统」等与实现不符的说法就直接失败）与 `help_panel_lines_have_translations`（快捷键速查九行必须简/繁/英齐全，漏词条会静默回退中文）。
- **本机**：release 热替换部署到安装目录（单实例、托盘正常），`--onb-demo` 实拍核对引导首屏排版与三语切换按钮。

## v0.16.5 — 2026-12-30

**跨屏 / 混合 DPI 下的空格预览与窗格预览不再错位、不再空白（四处口径统一 + 尺寸自愈）**

- **现象**：双屏（一块 200%、一块 100%）来回切换后，空格预览和资源管理器右侧窗格预览出现「尺寸不对、字号显得巨大、标题折三行、每行只剩两三个字」，甚至窗口开着但正文**整片空白**；同时"空格浮窗与窗格浮窗互不干扰、可同时存在"的能力看起来也退化了。
- **取证（不是猜）**：新增 `--space-demo <path> [WxH]` 自检入口（直接渲染空格预览、不挂前台 watcher，`WxH` 用来复现窄小窗口）。用它 + `CLIPX_DEBUG=1` 打印的 `[space-geom]` 拿到的实测值：
  - 200% 屏：`want=763x470 rect=(678,442) 1525x940 gpui_bounds=460x210 scale=2.00` —— 物理/逻辑换算本身对，但 **GPUI 的 bounds 落后一拍**，下一帧才追上。
  - 另有一次抓图踩到自己的坑：DPI-unaware 进程调 `GetWindowRect`/`PrintWindow` 会被 96-DPI 虚拟化，返回「物理/2」的假尺寸（1525x940 报成 763x470），一开始据此误判成"窗口被系统改小"。抓图脚本已改为先 `SetProcessDpiAwarenessContext(PerMonitorV2)`。
  - 窄窗 620x420 上 docx 正文正常，**但块高为 0 时虚拟列表会整体塌成 0 高**，这是"空白"的可复现路径之一。
- **根因（四处口径不一致，各自独立）**：
  1. **空格浮窗没有尺寸自愈**：它只在 `space_rect` 变化时才 `PlaceSpace`，跨屏 `WM_DPICHANGED` 用系统建议矩形把它改掉之后就再也不会恢复（窗格有 200ms 心跳，空格没有外部驱动）。
  2. **落位用的 scale 不是渲染用的 scale**：`space_layout_for_content` 用 `GetDpiForMonitor` 的 effective dpi 折算物理/逻辑，而 GPUI 用自己窗口的 `scale_factor` 排版；两者短暂不同步时物理与逻辑差一倍。
  3. **窗格的逻辑宽按 Explorer 子窗口 DPI 折算**：`lw = pw / d.scale`，与 GPUI 渲染用的 scale 不一致 → 窗格变窄一半，就是「每行两三个字」。
  4. **docx 虚拟列表没有块高下限**：`avg_block_height()` 返回 0 / NaN 时 `reset_with_uniform_height(n, 0)` 让整份正文塌成 0 高，窗口开着也是空白。
- **改法**：
  - `space_layout_for_content(frame, want_lw, want_lh, gpui_scale)`：物理尺寸一律 `逻辑 × GPUI scale`，monitor dpi 只做 `gpui_scale <= 0.1` 时的兜底；macOS 分支同步。
  - 新增 `PreviewFloat::heal_space_place`（每 250ms 心跳，独立于消息通道）：①物理矩形与期望不符 → 重钉 `PlaceSpace`；②物理对但 GPUI 的 bounds 与排版尺寸差 >2px → 以真实 bounds 修正 `space_w/space_h/main_h` 并 `cx.notify()` 重画。这样"窗口被改小/排版画到窗外"两种错位都能自愈。
  - 窗格分支的 `sc` 改用 `window.scale_factor()`（GPUI 真实渲染口径），不再用 Explorer 子窗口 DPI。
  - docx 块高兜底：`avg` 非有限或 <8 时按 40 处理。
  - 诊断常驻但在新版本里默认静音：`CLIPX_DEBUG=1` 才会打印 `[space-geom]` / `[space-heal]`。
- **测试**：`cargo test -p clipx-app --bin clipx --quiet` → **415 passed / 0 failed / 6 ignored**。
- **真机**：同一台双屏机（`(0,0,2880,1824) dpi=2.00` + `(2880,-1,4800,1031) dpi=1.00`）上，`--space-demo` 三档（默认/620x420/文本）实拍：标题居中、正文完整、右侧滚动条正常，`[space-heal]` 无告警。

## v0.16.4 — 2026-12-30

**呼出后的 Ctrl 组合键不再被吞（断链清理 / 记账 / 自愈 / 未绑定组合四处收口）**

- **现象**：呼出剪贴板后用 Ctrl 类全局快捷键，试几次就把 Ctrl 弄丢一次；用户多次强调「快捷键不许穿透」，实际表现是「吞修饰键」。
- **根因（四条独立路径，都在改用户的 Ctrl）**：
  1. 断链清理**不看用户有没有按着 Ctrl**：热键带 `Alt`/`Win` 时，`take_phases` 第四段吞掉真实的修饰键抬起、补发 `Ctrl↓ Ctrl↑` 让前台恢复，并在 12ms 后再补一发 `Ctrl↑` 尾巴。呼出后紧接着 `Ctrl+C` / `Ctrl+Tab` 的正常节奏正好落在这两发上，系统把 Ctrl 打成已松开，应用只收到孤立字符。
  2. 我们自己注入的 `Ctrl↑` 被 `note_modifier` 当成真实抬起写记账，`CTRL_HELD` 被抹掉，而用户手上还按着 —— 记账与物理从此不一致。
  3. `heal_stuck_modifiers` 对 Ctrl 命中 `(物理 down, 记账 up)` 时**注入 Ctrl↑ 替用户松手**，而每次呼出都会跑一遍自愈，于是「真按着 → 被松手」。
  4. 面板可见时 `rung_unknown_visible_key` 对绑定表不认识的键一律吞掉：`Ctrl+Shift+S` 这类系统/第三方全局快捷键，修饰键放行、字母键被吞，前台只收到半个组合。
- **改法（`modifier.rs` 全部抽成纯函数，便于断言）**：
  - `chord_plan(ctrl_phys, re_pressed)` → `CtrlPairThenUp` / `CtrlPairOnly` / `ModifierUpOnly` / `Nothing`：物理 Ctrl 按着就**只补修饰键抬起**，一个 Ctrl 事件都不发；`chord_actions(plan)` 返回实际要发的动作；`chord_tail_allowed(sent_ctrl_up, ctrl_phys)` 规定只有本次真发过 `Ctrl↑` 且此刻没按 Ctrl 才补尾巴。
  - `ctrl_heal(physical, latch)` → `None` / `LatchOn`：Ctrl 自愈只补记账，**永不注入 keyup**。
  - `inject_chord_cleanup` 清理前读物理 Ctrl（0x11 / 0xA2 / 0xA3，`GetAsyncKeyState`），按计划发键；尾巴前再查一次，按着就跳过并记日志 `chord cleanup tail skipped (ctrl held by user)`。
  - `note_modifier` 的 Ctrl 抬起加 `!injected` 门控：合成抬起不改写记账，真实抬起照旧。
  - `heal_stuck_modifiers` 的 Ctrl 分支改走 `ctrl_heal`，`LatchOn` 时补记账并记 ring 日志，彻底去掉「替用户松手」。
  - `rung_unknown_visible_key` 新增 `if ctrl_or_win_down() { Pass }`（新增 `ctrl_or_win_down()`：物理 0x11/0xA2/0xA3 + 0x5B/0x5C 与 `CTRL_HELD`/`WIN_HELD` 记账取并集）。
- **测试**：`cargo test -p clipx-app --bin clipx --quiet` → **415 passed / 0 failed / 6 ignored**。新增 `chord_never_touches_ctrl_the_user_is_holding`（四象限全表 + `chord_actions` 期望）、`chord_tail_is_skipped_while_ctrl_is_held`、`ctrl_heal_never_injects_keyup`；同时删掉被取代的 `ChordInjection` / `chord_injection()` 与旧用例，避免两套口径并存。
- **真机**：本机部署 v0.16.4 后按「呼出 → Ctrl+C / Ctrl+Tab / Ctrl+Shift+S 连续多轮」复测；需要取证时以 `CLIPX_DEBUG=1` 启动，`Data\hotkey_debug.log` 里可看到 `chord cleanup vk=… ctrl_phys=… plan=…` 与 `tail skipped (ctrl held by user)`。
## v0.16.3 — 2026-12-29

**图片条目不再被 OCR 文字冒名顶替（入库留原图 + 预览三级兜底）**

- **现象**：预览里明明是张图片（列表条目 `…_d.jpg`，来源 omnipanel-native），右侧却只显示身份证 OCR 文字，徽标还写着「文件」。
- **根因（只读查库取证，不是猜）**：这些条目 `kind=2`（文件型），`file_paths_json` 全部指向**别人的临时目录** `C:\Users\<user>\AppData\LocalLow\Tencent\WeType\ClipboardTmp\`（微信输入法剪贴板暂存），实测文件早已被清理；全库 758 条文件型条目里 `payloads.image_blob` 有值的**为 0**，`thumb_blob` 只有 264 条。旧 `load_files_preview_at` 在解码失败时把 `ocr_text` 直接当正文，UI 侧 `image.is_none()` 就渲染文字 —— 于是"图片预览"变成了纯文本。
- **改法**：
  - **采集侧留档**（`clipx-core::first_image_file_copy`）：文件型条目里第一张图片（≤4MiB、文件仍在、魔数确认是图片）把原图字节 + 尺寸 + mime 一并写进 `payloads.image_blob/image_w/image_h/image_mime`。原来这一列对文件条目完全空着，源文件一被清理就永久失图；现在预览/粘贴都有本地副本可依。
  - **预览侧三级兜底**（`logic.rs::load_files_preview_at`）：原路径 → 入库原图副本 → 入库缩略图；三者都没有时才退到文字，并且**正文第一行**先写「原图片文件已不在磁盘：<path>」+「下面只是入库时识别出的文字，图片本身已无法预览或粘贴。」，底栏同步给出「原图已不在磁盘 · 显示入库副本 / 显示入库缩略图 / N 行文字」。
  - 中/繁/英三语词条补齐（`原图片文件已不在磁盘：{path}`、`显示入库副本` 等 6 条；繁中走既有字词转换）。
- **测试**：`clipx-core` 新增 `keep_original_copy_of_image_file`（原图字节原样、尺寸、mime、混合列表跳过文本、文件消失返回 None）；`clipx-store` 新增 `files_payload_keeps_image_copy_for_later_preview`（入库后能取到原图、源文件删掉后仍在、纯文本文件不留图）；`clipx-app` 新增 `stale_image_notice_states_the_truth` 与 `stale_image_info_prefers_thumbnail_then_text`。

## v0.16.2 — 2026-12-28

**安装后终于有图标了（exe 资源 + 每个窗口 + 安装包）**

- **根因（三处都缺，不是一处）**：
  - 仓库里早有 `crates/clipx-app/app.rc`（`1 ICON "assets/clipboard.ico"`，WPF 时代的图标），但当年负责编译它的 build 脚本在后续重构里被删掉了 —— `app.rc` 从此是孤儿文件，**exe 根本没编进图标资源**，于是资源管理器、Windows 搜索、任务栏、文件属性全是系统默认的空白图标；exe 也没有 VERSIONINFO（文件说明 / 产品名称 / 版本全空）。
  - 运行期从未设过 `WM_SETICON`，即便 exe 有图标，窗口标题栏 / Alt-Tab / 任务栏按钮也拿不到。
  - `scripts/clipx.iss` 没有 `SetupIconFile`，快捷方式也没有 `IconFilename`，所以安装器本身、开始菜单 / 桌面快捷方式、控制面板「应用」列表同样是空白图标。
- **修复**：
  - 新增 `crates/clipx-app/build.rs`：按 `CARGO_PKG_VERSION` **生成** `.rc`（`1 ICON` 与 `app.rc` 同一 id）+ VERSIONINFO（FileDescription / ProductName / FileVersion / OriginalFilename），再交给 `embed-resource`（workspace 已有依赖，不新增 crate）编译进 exe；`#[cfg(windows)]` 门控，mac/Linux 构建不碰资源编译器。版本号由 Cargo.toml 派生，不再手抄；`.rc` 里路径统一换正斜杠（反斜杠是 rc 的转义符，`\t` 会被吃成 TAB，rc 报 `RC2135` 找不到文件）。
  - 新增 `crates/clipx-app/src/win_icon.rs`：自带 ICO 目录解析（不依赖 `image` 的 ico feature），按 16 / 48 各取最合适尺寸，用 `CreateIconFromResourceEx` 造 HICON，并挂在全库窗口句柄唯一出口 `gpui_popup::hwnd_raw()` 上（`WM_SETICON` 大/小图标，同一 hwnd 只做一次；HICON 进程内常驻，因为 `WM_SETICON` 不接管所有权）。3 项单测：真解析自带 ico（含 PNG 载荷与 256 的宽度 0 约定）、尺寸选择不许把小图标选成大的、坏容器（空 / 光标类型 / 偏移越界）拒绝且不 panic。
  - `scripts/clipx.iss`：`[Setup]` 加 `SetupIconFile=..\crates\clipx-app\assets\clipboard.ico`；`[Icons]` 给开始菜单与桌面快捷方式加 `IconFilename: "{app}\clipx.exe"`；`#ifndef AppVersion` / `VersionInfoVersion` 默认值同步到 0.16.2。
- **测试与验收**：`cargo test -p clipx-app --bin clipx --quiet` → **406 passed / 0 failed / 6 ignored**（原 403 + 3 项图标）；`cargo check --workspace --all-targets` 通过；构建后 `ExtractIconEx` 从 exe 取到图标句柄、`VersionInfo` 有 FileDescription / ProductName / FileVersion，说明资源真的进了二进制（不是改完就算）。

## v0.16.1 — 2026-12-28

**托盘「修复剪贴板」+ 检查更新两个体验硬伤（黑窗、进度提示反复弹起）**

- **托盘「修复剪贴板」（新模块 `crates/clipx-app/src/clip_repair.rs`）**：
  - 系统剪贴板是进程间**独占句柄**：只要有程序 `OpenClipboard` 后没 `CloseClipboard`（远程桌面重定向进程 `rdpclip.exe` 卡死最常见），全系统复制 / 粘贴同时失效，Win32 只回 `ERROR_ACCESS_DENIED`，用户看不出是谁占着。
  - 菜单项位于「清空历史」之下：体检用「轮询 `OpenClipboard`」判定（240ms 起，交接瞬间的单次失败不算坏），占用者按 `GetOpenClipboardWindow` → `GetClipboardOwner` → hwnd → pid → 进程名 + 窗口类定位；**只有进程名是 `rdpclip(.exe)`（远程桌面剪贴板重定向）才结束它**并在 1.6s 内复检——窗口类 `CLIPBRDWNDCLASS` 不算判据（实测微信也用它注册监听窗，按类名杀会杀掉用户正在用的程序）；普通应用只如实报告「谁（PID 多少）占着」，**绝不自动强杀**：第一次点击只报告并「武装」该 pid，30 秒内再点一次同一占用者才走 `force_kill(pid)`（执行前重新确认占用者仍是这个 pid，避免误杀别的程序）；结果（健康 / 已修复 / 待确认 / 强制已修复 / 失败原因）走自绘提示条（`notify_always`，跳过可能被系统关掉的系统通知），并用 `Data/clip_repair.log` 留痕。
  - 三语覆盖菜单、进行中、四类结果与两条失败模板；`clip_repair` 新增 3 项单测（链判定、探针不 panic、结果可记录）。
- **检查更新不再弹 curl 黑窗**：`update.rs::download()` 的 `Command::new("curl")` 之前漏了 `CREATE_NO_WINDOW`（同文件其它 spawn 站点都已带），整个下载过程会开一个黑框 cmd 窗口。现补 `creation_flags(0x0800_0000)`，并新增真跑一遍 `download()` 的单测（用 `file://` 当源，走同一段 spawn + stderr 进度解析 + 落盘校验，无 curl 环境自动跳过，不假成功）。
- **右下角进度提示不再反复弹起 / 一直闪**：根因是 `Toast::apply` 每次收到 `Show` 都重置 `t` / `started` 并重铺窗口（`SetWindowPos` + `ShowWindow` + 重设亚克力），而更新下载每 tick 都发一条 `Show`。现把判定抽成纯函数 `plan_toast()` 并固化 4 种处理：**入场**（仅首次或退场中：播动画 + 重铺）、**原地续推**（同一条进度提示：只换文字/进度，动画与位置都不动）、**替换**（已显示时换新内容：不重播）、**换明暗/材质**（只重铺不重播）。同时在下载侧做进度节流（百分比跨 1% 或 ≥250ms 才回投一条），把每秒几十次的刷新压到肉眼需要的频率。`gpui_popup` 新增 2 项计划单测。
- **测试与验收**：`cargo test -p clipx-app --bin clipx --quiet` → **403 passed / 0 failed / 6 ignored**（原 400 + 新增 6 项里 3 项计入本版：链判定 + 探针 + 下载路径；i18n 与提示条计划用例同步补齐）；`cargo check -p clipx-app --bin clipx` 通过；本机 release 构建并热替换部署，验证托盘菜单出现「修复剪贴板」、点击后按预期给出「剪贴板正常」结果。


## v0.16.0 — 2026-12-27

**对外 MCP 服务：把本机剪贴板历史以只读工具开放给 Agent，含入口、状态展示与一键接入**

- **本机 MCP 服务端（`crates/clipx-app/src/mcp.rs`）**：
  - Streamable HTTP：仅绑定 `127.0.0.1`（默认端口 `52888`，可改 `1024–65535`），`POST /mcp`；JSON-RPC 2.0 支持 `initialize`（协商 `2025-06-18` / `2025-03-26` / `2024-11-05`，返回 `Mcp-Session-Id`）、`ping`、`tools/list`、`tools/call`、`notifications/initialized`（`202`）、`resources/list`、`prompts/list`、`logging/setLevel`；`GET /mcp` 返回 `405`，`GET /` 与 `GET /health` 返回服务信息（不含令牌），`DELETE /mcp` 返回 `204`；请求体上限 2 MiB，拒绝 chunked；Bearer 令牌认证失败返回 `401` + `WWW-Authenticate`；仅对 `localhost` / `127.0.0.1` / `[::1]` Origin 放行 CORS。
  - 5 个只读工具：`list_recent_clipboard`（置顶优先、类型 / 置顶筛选、游标分页）、`search_clipboard`（`deep=true` 深度搜索：正文 / 富文本 / 文件名 / 全文 / OCR 文字，支持中文与拼音）、`get_clipboard_item`（文本截断、HTML、文件路径、图片尺寸 / MIME / 字节数 + OCR 文本，不返回图片二进制）、`get_clipboard_stats`（`text` 与 `rich_text` 精确拆分）、`list_clipboard_sources`；全部标注 `readOnlyHint` / `destructiveHint: false`，不写剪贴板、不写数据库；未知方法 `-32601`、参数错误 `-32602`、条目不存在或不可读 `isError: true`。
  - `clipx.exe --mcp-stdio`：逐行 stdin/stdout JSON-RPC，stdout 只写协议 JSON；在打开数据库后、单实例锁与 GUI 之前处理，不触发保留期清理。
  - 运行态与配置：`mcp_enabled`（默认 `false`）、`mcp_port`（默认 `52888`）、`mcp_token`（默认空，首次开启自动生成 32 位十六进制令牌并落盘；关闭再开启沿用同一令牌）；`normalize` 端口 `<1024` 回默认、令牌 trim 限长 128；同配置不重启、改端口 / 重启按钮强制重建监听；全局指标记录请求数、工具调用数、会话数与最近请求时间。
- **设置入口、信息展示与托盘直达**：
  - 设置新增「MCP 服务」分组（位于「空格预览」与「关于」之间），三组内容：**服务状态**（开关、端口输入、运行中 / 未启用 / 失败原因、端点、重启服务、请求 / 工具调用 / 会话 / 最近请求统计；令牌保存于本机设置、不在界面明文展示）、**工具一览**（5 个工具及只读说明）、**一键添加**（Claude Desktop / Cursor / VS Code / Windsurf / Claude Code / 复制 HTTP 配置 / 复制 stdio 配置，自动带上端点与令牌）；关闭态仅展示开关、端口、未启用说明、工具清单与安全说明。
  - Windows 托盘菜单与 macOS 菜单栏新增「MCP 服务」直达入口；中 / 繁 / 英三语覆盖全部标签、帮助、toast 与错误提示。
- **Agent 一键接入**：
  - Claude Desktop 写入 `claude_desktop_config.json`（`mcpServers.clipx` = `command` 当前 clipx + `args: ["--mcp-stdio"]`，stdio 无需令牌）；Cursor 写入 `~/.cursor/mcp.json`（`mcpServers.clipx` = `url` + `headers.Authorization`）；VS Code 写入用户级 `mcp.json`（`servers.clipx` = `type: "http"` + `url` + `headers`）；Windsurf 写入 `~/.codeium/windsurf/mcp_config.json`（`mcpServers.clipx` = `serverUrl` + `headers`）；Claude Code 复制 `claude mcp add --transport http clipx <url> --header "Authorization: Bearer <token>"` 命令；另提供通用 HTTP / stdio JSON 片段复制。
  - 写入时合并并保留其他 MCP 服务与原有顶层字段；配置目录不存在或现有 JSON 非法 / 容器不是对象时不改动原文件，仅复制片段并提示原因；复制含令牌的内容前先武装剪贴板历史门控，配置片段不进入历史。
- **引导、文档与官网**：
  - 引导页「可选插件」步骤扩展为行内补全、密码库与 MCP 服务三张卡（默认关闭、开关即时保存）：讲清 MCP 的 5 个只读工具、HTTP / stdio 与触发 / 操作 / 快速试用，未安装客户端会改为复制片段，并带「去 设置 → MCP 服务 查看端点 / 一键添加 →」直达入口（`Nav::McpSettings`）；同步更新多语言词条与升级亮点 / 外观步中的插件提示。
  - 新增 [`docs/MCP.md`](docs/MCP.md)：协议端点、工具参数、客户端配置路径与格式、安全边界、故障排查与验证记录；README、官网中文与英文特性卡同步 MCP 能力，版本号统一升至 **v0.16.0**。
- **测试与验收**：新增 12 项 MCP 相关单测（令牌、工具 schema、版本协商、HTTP 401 → initialize → 通知 202 → search → 未知工具 → 405 → health、只读保证、富文本 / 文件 / 图片 OCR 形状、配置合并与非法 JSON 不改文件、客户端条目格式与平台路径、设置归一化）；`cargo test -p clipx-app --bin clipx --quiet` → 396 passed / 0 failed / 6 ignored；`cargo check --workspace --all-targets` 通过；隔离数据目录用 release 构建验证 `--mcp-stdio` 逐行 JSON-RPC 与 GUI 实例 HTTP 鉴权、初始化、深度搜索真实剪贴板记录。

## v0.15.0 — 2026-12-27

**两个半成品插件产品化：行内补全与 Bitwarden / Vaultwarden 只读密码库**

- **行内补全产品化（WP1.1–WP1.6）**：
  - **配置补齐与清理**：设置 → 行内补全 暴露「排除应用」输入框（逗号 / 空白分隔，保存去空、去重、小写化并热生效）；新增「匹配方式」下拉 `inline_match_mode`：`smart`（默认，短语 / 原文前缀优先 + 拼音 / 包含宽召回）、`prefix`（仅原文前缀）、`contains`（原文 + 拼音包含）；删除无使用点的遗留 `inline_ghost_dx / inline_ghost_dy / inline_ghost_offsets` 字段（旧配置自动兼容忽略），去掉「实验性」文案并补齐中 / 繁 / 英词条。
  - **候选质量与排序**：`clipx-store` 的 `search_inline` 支持匹配模式并扩大召回（`limit * 8`，上限 160）；应用层新增纯函数打分排序：短语前缀 > 原文前缀 > 非前缀短语 > 拼音 / 包含命中，同档内当前前台应用来源亲和、收藏、使用次数与最近使用时间依次加权，最后按更短 / 字典序稳定排序；过滤多行与超过 120 字符的候选，长预览截断为 `…` 且不再参与补全，去重后展示。
  - **跟随与接受兜底**：可见期间按上次锚点探测耗时自适应节流（快宿主 120ms / 中等 280ms / 慢宿主 650ms）；接受补全前备份原剪贴板文本，粘贴完成后约 180ms 恢复原内容，高权限 / 不可写窗口改为写入完整候选并 toast 提示手动 `Ctrl+V`，写剪贴板或恢复失败给出明确错误提示。
  - **诊断与引导**：`Data/inline_focus.log` 记录 `guard-off reason=...`、候选数 / 首项是否前缀、跟随耗时与接受分支（仅结构字段，不记键入原文）；设置页补充最近状态与日志位置说明；引导页新增「可选插件：行内补全与密码库（只读）」专页，逐项讲清触发、操作与快速试用并提供即时开关（默认关闭）；`docs/INTERACTIONS.md` 同步行内触发、匹配、跟随与验收用例。
- **Bitwarden / Vaultwarden 只读密码库产品化（WP2.1–WP2.7）**：
  - **条目模型与匹配**：`VaultItem` 仅保留登录类条目（`type == 1` / 含 `login`），解析全部 `uris`（保留首个用于展示）以及收藏、文件夹、修订时间；统一 host 归一化（去 scheme / 端口 / 路径 / userinfo、小写、去尾点与 `www.`、拒绝含空白畸形串），新增 `registrable_domain` / 子域识别与 `match_score_with_host` 分级（精确 host > 同可注册域 > 弱匹配）；空密码条目给出可读错误，不再误填。
  - **`bw serve` 生命周期与健康**：锁文件升级为 v2 原子写（临时文件 + rename，记 `port + app_pid + daemon`），校验端口范围、app / daemon pid 与进程身份，旧格式 / 异常自动清理；退出 / 锁定 / 登出清理自有 daemon 与锁文件，daemon 崩溃后指数退避（5 / 15 / 30 / 60s）；新增 `VaultHealth` / `health()` / `summary()` 供设置页与自检使用（无秘密），daemon 失败自动回落 CLI。
  - **严格站点匹配与自动弹出收紧**：Windows 通过 UIA 读取浏览器地址栏 host（仅内存、不落盘不写日志、200ms 缓存）；自动弹出仅接受精确 host 或同可注册域子域，弱标题 / 自定义词只允许手动呼出，host 未知不自动弹出；新增探针上下文 3 秒新鲜度与 350ms 焦点抖动去抖；「应用关联记忆」可在设置页查看并一键清除。
  - **设置页状态向导与只读自检**：`VaultStage` 拆分为 `NoCli / LoggedOut / Locked / Unlocked / Error`，每个阶段展示状态摘要、下一步与主操作；新增常驻「运行自检」只读动作（CLI 版本、状态、`bw serve` 健康、最近脱敏错误），异常阶段提供重试。
  - **自动锁定与隐私闭环**：新增 `vault_auto_lock_minutes`（默认 10 分钟，0 关闭，归一 clamp 0..=1440，旧配置兼容），设置页可选 0 / 5 / 10 / 15 / 30 / 60 分钟；随前台巡检轮询，空闲计时（Windows `GetLastInputInfo`）或系统锁屏（`WTSQuerySessionInformationW` 会话标志）触发 `bw lock`、清缓存并立即关闭填充窗，60 秒冷却防重入，日志只记原因与空闲秒数；登录 / 解锁成功清除冷却。
  - **填充兜底与诊断**：UIA 直填前严格确认字段角色（密码只进密码框、用户名不进密码框），多步登录页在账号填写后自动再探测一次密码框；填充失败立即中断并恢复 / 清空剪贴板，按原因给出可操作提示（含分步登录「先下一步 / 回车再按热键」）；填充日志结构化只记 `branch / result / app`（应用名清洗，最多 48 字符），不含账号、密码、TOTP 或 host；填充窗快照与动态提示全部接入三语 i18n。
  - **引导与文档同步**：引导页可选插件步骤新增密码库介绍卡与「去 设置 → 密码库 启用 / 下载 / 登录 →」直达按钮，明确只读、仅登录类条目、未启用不安装也不拉起 `bw`，说明平台边界；README 密码库段落按能力边界 / 状态向导 / 解锁与自动锁定 / 匹配填充 / 兜底安全 / 平台支持重写；官网中英文同步能力边界与引导入口。
- **测试稳定性**：修复并行测试下 `gpui_floatball::center_type_shows_kind_name_or_file_extension` 与 i18n 动态语言用例竞争全局语言状态的问题（复用 `i18n::test_lang_lock`）。
- **版本与产物**：Cargo 工作区、`Cargo.lock`、Inno Setup 脚本、`release.yml` 默认版本与官网下载资源名统一升至 **v0.15.0**。

## v0.14.0 — 2026-12-27

**主面板效率巡礼上线：把此前没讲清、没展示的特色功能全部补齐到引导页、官网与 README**

- **引导页 Features 页重构（首次与升级共用）**：原先 6 张卡里有 3 张与悬浮球 / 队列 / 输入增强步骤重复，还漏掉大量已交付能力；现改为两列六卡，只讲前面步骤没提过的部分——**数字快贴与多选**、**快捷短语**、**快捷键与类型筛选**、**右键菜单与粘贴为文件**、**隐私与数据尽在掌控**、**外观与可选增强**，底部补一行细节（链接卡片 / 颜色色块 / 多文件逐文件切换 / 文档正文拖选复制 / 二维码 / 富文本原样粘回）。同时修掉旧卡「Tab 预览」错误文案（`Tab` 实际是切换类型筛选，`Space` / `Ctrl+Space` 才是预览）。
- **升级引导由 8 步扩为 9 步**：与首次安装一致，加入「主面板效率巡礼」；「版本亮点」文案切到 v0.14.0 主题（主面板效率、快捷短语与右键转换、隐私与数据、外观与可选增强），首次欢迎页的「按住功能键 + 方向键」同步补充连点轮选与不穿透说明。
- **呼出热键步新增「按住方向键 · 连点轮选」引导卡**：讲清呼出后继续按住功能键 `↑↓` 选择 / `←→` 翻页，或按住功能键连点呼出键（`Alt+`` / `Ctrl+`` / `Win+V`）循环选下一条，松开直接粘贴，按键被面板吞掉不穿透；附触发 / 操作 / 快速试用三行。
- **粘贴步、OCR 卡与外观步补全**：粘贴步新增小贴士（富文本按原 HTML 格式粘回 Word / 浏览器；桌面 / 资源管理器直接粘贴文字或图片自动落成时间戳文件，右键可改选「作为文件粘贴」/「粘贴为 JSON 文件」）；OCR 卡补充二维码识别与 `Shift+Enter` 粘贴 OCR 文字；页脚补充多文件逐文件切换与文档正文拖选复制；外观步提示面板右上角外观菜单（材质 / 布局 / 密度 / 6 种主题色 / 透明度）及 设置 → 行内补全 / 密码库 入口。
- **三语**：新增 / 改写 30 余条文案全部补齐 `EN_ONBOARDING` 英文映射（繁體中文自动转换）；`--onb-demo <first|upgrade>[:5]` 可用于实拍与回归新的 Features 页。
- **官网（site/）**：挂回此前 `app.js` 里已翻译但 `index.html` 未挂载的「密码库只读填充」卡片；新增「快捷短语与面板效率」「数字快贴与多选」「右键菜单与粘贴为文件」「隐私与数据可控」「外观与个性化」5 张特色卡；快捷键区由 10 条扩至 20 条（Space / Ctrl+Space 预览、Ctrl+P 置顶、Del×2 删除、Tab 类型筛选、面板主键+数字快贴、主键+Tab 只看短语、多选连贴、Shift+Enter 贴 OCR、Alt+点击入队、右键菜单）；交互区补充连点轮选；修正界面示意里的「Tab 预览」旧文案；更新中英文 meta / 引导与下载文案，并新增引导页效率巡礼中英文实拍组图 `shot-onboarding-features.webp`。
- **README**：新增「快捷短语与面板效率操作」「右键菜单与转换」「隐私与数据管理」「密码库只读填充」完整说明，扩充主面板外观 / 链接 OG 卡片 / 二维码 / 富文本还原，新增引导页效率巡礼与升级引导 9 步说明，快捷键表补全，修正引导完成页摘要描述，更新版本与截图说明。
- **版本与产物**：Cargo 工作区、`release.yml` 默认值、`site` 下载资源名与 `app.js` 版本统一升至 **v0.14.0**。

## v0.13.1 — 2026-12-26

- **引导页「FIFO / LIFO 队列」步骤改为「两种特殊模式介绍 + 一键试用」，不再让用户当场做三选一**：日常就是普通模式，无需任何设置，这一步只负责讲清 FIFO 与 LIFO 并在用户好奇时给一个安全的试用入口。
  - **文案与结构**（`gpui_onboarding.rs`）：顶部说明「平时保持普通模式即可，无需任何设置；需要一次按顺序连贴多条时，再临时切到 FIFO 或 LIFO，贴完自动回到普通模式」；下方一条「默认：普通模式」安心条（运行时已处于队列模式且不在试用中时显示「当前已开启：FIFO / LIFO」）；接着是两张并排介绍卡 **FIFO · 先进先出** / **LIFO · 后进先出**，各带一句原理与生活化举例，右上角「试用一下」小按钮；原先的三选一单选行（`mode_option`）整体移除。底部「队列怎么用」卡改写为「正常使用完全不用管它；想一次连续贴多条时再切过来：Alt+点击入队/出队、FIFO 取最早、LIFO 取最新、Alt+/ 循环切换、Enter 贴下一条、Ctrl+Enter 一次贴完」，并给出快速试用指引；「贴完自动回普通 / 文本批量合并 / 队列状态浮窗」三个开关保留。
  - **试用会话可回滚**（`logic.rs` / `onboarding.rs`）：`State` 新增 `onb_trial_mode` / `onb_trial_prev` / `onb_trial_injected`，新增事件 `AppEvt::OnbQueueTry(mode)` 与 `AppEvt::OnbQueueStop`。点「试用一下」会记住试用前的模式、切到对应队列模式并复用 `demo_queue_for` 放入最多 3 条示例（不覆盖用户已有队列；剪贴板为空则如实提示）；试用中卡片高亮并出现横幅，实时显示剩余示例条数与 `Enter` / `Ctrl+Enter` 用法，带「结束试用」按钮。点「结束试用」、点击另一模式试用、或在本步点「下一步 / 上一步 / 完成引导」时都会调用 `onb_queue_trial_stop()`：恢复试用前模式、清掉引导注入的示例队列、落盘设置并同步托盘与队列浮窗。贴完三条后（`batch_auto_off_when_empty`）自动回到普通模式，试用横幅随之消失。快照新增 `queue_trial` / `batch_queue_len`。
  - **三语**：新增 / 改写 16 条引导文案全部进 `EN_ONBOARDING`（繁中沿用词表 + 字表转换），英文界面同步验证。
  - **自检参数**：`--onb-demo <first|upgrade|manual>[:step]` 增加可选 `@fifo` / `@lifo` 后缀（如 `--onb-demo first:2@fifo`），会先真实触发一次「试用一下」并多停留几秒，用于回归与实拍试用态。
  - **文档与官网**：`README.md` 与 `site/`（中英双语 `shots.0bd`）中「当场在 普通 / LIFO / FIFO 中三选一」改写为「默认保持普通模式；介绍两种特殊模式并可一键试用，结束或离开即恢复」；官网中英文引导第 3 步实拍与组图 `shot-onboarding-floatball.webp`、`shot-onboarding-i18n.webp` 重拍替换（旧图为三选一单选框）；版本号统一升至 v0.13.1。
- **验证**：`cargo check -p clipx-app --bin clipx` 通过；`cargo test -p clipx-app --bin clipx --locked -- --test-threads=1` → 368 passed / 0 failed / 6 ignored；`cargo build --release --bin clipx` 通过；本机部署 v0.13.1；隔离实拍核验中文 / 英文新队列步骤（默认普通模式安心条 + 两张介绍卡 + 「试用一下」），并核验试用后卡片高亮、横幅显示剩余示例数与返回普通模式的恢复行为。

## v0.13.0 — 2026-12-26

- **全界面多语言（简体中文 / 繁體中文 / English）补全**：
  - **主弹窗清零残留中文**（`gpui_popup.rs` / `logic.rs`）：快照层的条目计数与分页文案（`共 {} 项`、`共 {} 项 · 固定 {} 项`、`{} 条结果`、`第 {}/{} 页`）、解锁状态（`已解锁` / `解锁`）、文件条目标签（`{} 个文件`）、图片预览核心尺寸（`图片 {dims}`，新增 `localize_preview` 统一处理行 / 平铺卡）、网页概览占位（`正在获取网页概述…`）、PDF 报错（`PDF 位图数据无效`）、筛选标签「全部」→ `All` 等全部接入词典（`i18n.rs` 的 `EN_POPUP` 补齐 `共 {} 项 · 固定 {} 项`、`{} 条结果`、`图片 {dims}`、`正在获取网页概述…`、`PDF 位图数据无效`、`全部` 等词条）。
  - **实测**：隔离实例切 `en-US` 后主弹窗标题 `Clipboard 7 items`、模式标签 `Normal / FIFO / LIFO`、筛选 `All`、时间 `16 min ago`、底部 `Select / Paste / Preview / Page 1/1 · 1/7 / Unlock` 全量英文；英文引导页、悬浮球同步生效。
- **引导页新增「全局悬浮球」与「FIFO / LIFO 两种特殊队列模式」步骤，排在非常靠前的位置**：
  - **步骤编排**（`onboarding.rs`）：新增 `Step::FloatingBall`、`Step::Queue`。首次安装 / 手动引导 9 步：`欢迎（语言）→ 全局悬浮球 → FIFO / LIFO 队列 → 呼出热键 → 粘贴方式 → 核心功能 → 输入增强五件套 → 外观与启动 → 完成`；升级引导 8 步：`本版亮点 → 全局悬浮球 → FIFO / LIFO 队列 → 呼出热键 → 粘贴方式 → 输入增强五件套 → 外观与启动 → 完成`——**欢迎页之后立刻讲悬浮球，再讲队列**。
  - **悬浮球步骤**（`gpui_onboarding.rs`）：显示悬浮球开关、三档尺寸（小 / 标准 / 大）、环心显示内容预览开关，实时反映当前设置并即时保存生效；附「悬浮球怎么用」卡（如何触发 / 如何操作 / 快速试用：单击呼出、双击直贴队首、右键菜单切换普通 / FIFO / LIFO、内容预览等）。
  - **队列步骤**：普通模式 / LIFO 队列 / FIFO 队列三选一当场切换（`CfgChoice("batch")`），并附「队列怎么用」卡与「贴完自动回普通模式 / 合并文本 / 队列 HUD」开关；文案与真实交互一致：`Alt+点击` 入队或出队、双击始终直贴不入队、`Alt+/` 循环 `普通 → LIFO → FIFO`、`Enter` 贴下一条并出队、`Ctrl+Enter`（或 `Ctrl+Shift+V`）整队按顺序一次贴完、悬浮球右键也能切模式。
  - **快照与联动**（`logic.rs` / `onboarding.rs`）：`OnboardingSnapshot` 新增 `ball_size` / `ball_preview` / `batch_mode` / `batch_auto_off` / `batch_merge` / `queue_hud`；完成页摘要新增「队列模式」；欢迎页、升级亮点与核心功能卡改为突出悬浮球、队列与全界面多语言；外观步骤移除重复的悬浮球开关。
  - **三语**：新增 44 条引导文案全部进 `EN_ONBOARDING`（繁中沿用词表 + 字表转换）。
- **自检参数（开发用）**：`--onb-demo <first|upgrade|manual>[:step]` 直接打开引导页指定步骤、`--batch-demo <off|fifo|lifo>` 注入 3 条演示队列并保持窗口（延时 5s 便于截图），便于真机截图与回归。
- **README 与官网**：`README.md` 首屏亮点表把**全局悬浮球**与 **FIFO / LIFO 队列**置顶；📸界面预览首图换成「全局悬浮球 × FIFO / LIFO」实拍组图，随后是引导页第 2–3 步组图与英文界面（主弹窗 + 悬浮球、英文引导页）两图；功能总览新增置顶章节并更正手势细节；国际化与引导章节重写。官网 `site/` 同步更新版本徽标 v0.13.0、画廊与特性卡顺序（悬浮球 / 队列靠前）以及中英双语文案。
- **验证**：`cargo test -p clipx-app --bin clipx -- --test-threads=1` → 368 passed / 0 failed / 6 ignored（并行跑会因全局会话态互扰的既有 2 项除外）；`cargo build --release --bin clipx` 通过；本机部署并实拍核验：中文 / 英文引导页悬浮球与队列两步（开关、尺寸、预览状态与设置一致）、英文主弹窗（含 `All`）、FIFO / LIFO 队列主面板与悬浮球（蓝环 / 琥珀环、角标与剩余 3 条徽标）。

## v0.12.0 — 2026-12-26

- **新手引导新增「输入增强五件套」专页（首次安装 / 升级 / 手动引导均包含）**：
  - **步骤编排**：`onboarding.rs` 新增 `Step::Enhancers`，排在「核心功能巡礼」之后、「外观与启动」之前；首次安装 / 手动引导 7 步（欢迎 → 呼出热键 → 粘贴方式 → 核心功能 → 输入增强 → 外观 → 完成），升级引导 6 步（本版亮点 → 呼出热键 → 粘贴方式 → 输入增强 → 外观 → 完成）。
  - **五张功能卡（`gpui_onboarding.rs`）**：文件夹快速跳转、文件快搜、预览窗格替代、空格预览、OCR 图片文字识别；每张卡含平台标注（`Windows / macOS` 或 `仅 Windows`）、一句话说明，以及「如何触发 / 如何操作 / 快速试用」三行结构化提示（例如「打开记事本『另存为』，按 Ctrl+G 输入『桌面』回车」；预览窗格卡附「开启会写入当前用户预览处理器注册、自动备份原处理器，可随时关闭恢复」说明）。
  - **当场决定启用**：每张卡右侧带「已启用 / 未启用」状态与开关，复用既有 `AppEvt::CfgBool` 的 `fj` / `qf` / `shellprev` / `spaceprev` / `ocr` 五键——逻辑层即时落盘并 `apply_live_settings` 全量扇出（注册 / 反注册预览处理器、空格预览钩子、快搜钩子、OCR 开关等），`push_onboarding` 回推快照刷新界面；预览处理器注册失败时沿用既有回滚逻辑（开关自动关回并报错）。
  - **摘要与联动**：`OnboardingSnapshot` 新增 5 个增强开关字段（`filejump_enabled` / `quickfind_enabled` / `preview_pane_enabled` / `space_preview_enabled` / `ocr_enabled`）与 `enhancers_enabled()` 计数；完成页摘要新增「输入增强：N / 5 项已启用」；欢迎页亮点加入「输入增强五件套」一条；升级页亮点改为介绍本版增强引导、当场开关与多语言。
  - **三语**：`i18n.rs` 的 `EN_ONBOARDING` 补齐全部新增文案的英文翻译（繁中沿用词表 + 字表转换）；`onboarding.rs` 单测更新步骤断言（首次 7 步 / 升级 6 步，`Enhancers` 位于 `Features` 与 `Appearance` 之间）并新增 `enhancers_enabled_counts_the_five_toggles`。
- **修复**：升级亮点卡片在英文 / 繁體中文界面下长句不换行、向右溢出的问题——亮点行正文容器补 `flex_1().min_w(px(0.))`（与增强卡、核心功能卡一致），完成页摘要行同样补全自适应宽度，三语界面均可正常折行。
- **CI / 发布**：GitHub Actions（CI 与 Release 三平台构建任务）在 Checkout 后剥离 `.cargo/config.toml` 的国内镜像 `replace-with`，改走官方 crates.io 源，避免 rsproxy.cn 偶发 502 导致发布构建下载依赖失败（本地开发仍沿用原镜像配置）。
- **版本与文档**：版本号 0.12.0（Cargo.toml / Cargo.lock / Inno Setup / release 工作流默认值 / 官网静态资源名 / 文档状态头）；README「国际化与引导」补充输入增强引导说明；官网「多语言与新手引导」卡片与下载区文案同步提到引导页可逐项了解并开关输入增强；ROADMAP 记录本里程碑。
- **验证**：`cargo check -p clipx-app --bin clipx --locked` 0 error；`cargo test -p clipx-app --bin clipx --locked` 368 passed / 0 failed / 6 ignored；Release 构建并部署本机，真实启动实拍核验引导页「输入增强五件套」步骤（简体中文 / English / 繁體中文）顶部与滚屏渲染、开关即时落盘并回推界面（空格预览 开 → 关 → 开）、语言 chips 切换，以及「开始使用」写入 `onboarding_version: 0.12.0`。

## v0.11.0 — 2026-12-26

- **国际化：简体中文 / 繁體中文 / English 三语界面**：
  - **语言解析**：新增 `i18n.rs`（`Lang::{ZhCn, ZhTw, En}`）；设置项 `language` 取值 `system`（默认）/ `zh-CN` / `zh-TW` / `en-US`，`system` 时 Windows 读 `GetUserDefaultUILanguage`（0x0404/0x0C04/0x1404 判繁中，其余中文判简中，非中文判 English），macOS / Linux 读 `LC_ALL` / `LC_MESSAGES` / `LANG`；单测环境恒默认简中，避免英文 CI runner 影响既有中文断言。
  - **翻译接口**：`t(&'static str)` / `tf(&str)`（带 `{}` 占位与运行时片段）/ `tr(Lang, &'static str)`；英文词典覆盖设置项（含下拉候选、分组、说明）、设置窗、托盘菜单、主面板 / 密码库 / 引导窗标题、引导页全部文案；繁體中文经词表（`资源管理器→檔案總管`、`剪贴板→剪貼簿`、`快捷键→快速鍵`、`粘贴→貼上` 等）加字表逐字转换并缓存结果。
  - **接入位置**：`section.rs` 全量本地化并新增「设置 → 常规 → 界面 → 界面语言」下拉（即时生效，同时决定托盘菜单、设置项与引导页语言）；`gpui_settings.rs` 导航分组、计数、状态、快捷短语、穿透规则、老版迁移等 27 处界面文案；`tray.rs` / `logic.rs` 托盘菜单与勾选项；`mac_win.rs` 菜单栏；引导页与主面板 / 设置窗 / 密码库窗标题；`settings.rs` 新增 `language` 与 `onboarding_version` 字段（旧配置缺省自动兼容，非法语言值归一为 `system`）。
- **首次安装 / 升级后的新手引导页（Onboarding）**：
  - **触发规则**：新增 `onboarding.rs`，`entry_mode(onboarding_version, settings_existed, current)`：`onboarding_version` 已等于当前版本则不弹；否则没有旧配置（首次安装）走 `FirstRun` 步骤表（欢迎 → 呼出热键 → 粘贴方式 → 关键功能 → 外观 → 完成），已有旧配置（升级）走 `Upgrade` 步骤表（本版新功能 → 呼出热键 → 粘贴方式 → 外观 → 完成）；完成后写入 `onboarding_version`，同一版本不再重复弹出。
  - **引导窗口**：新增 `gpui_onboarding.rs`，760×580 独立 GPUI 窗口（标题「Clipx 引导」，可拖动、`Esc` 跳过、`Enter` 下一步、窗口关闭按跳过处理），头部 3px 进度条 + 「第 N / M 步」页脚，支持上一步 / 下一步 / 跳过引导 / 开始使用 / 打开设置。步骤内容：欢迎（语言选择）、本版新功能、呼出热键（`Alt+反引号` / `Ctrl+反引号` 两档预设 + 是否接管 `Win+V`）、粘贴方式（`Ctrl+V` / `Shift+Insert` + 双击粘贴 / 模拟键入 / 贴到光标处）、关键功能五张卡（呼出即搜、按住功能键 + 方向键导航、批量队列、空格预览与预览窗格、行内补全）、外观（跟随系统 / 深色 / 浅色 + 悬浮球 / 开机自启 / 更新检查）、完成摘要（呼出键 / 粘贴方式 / 外观 / 悬浮球）。
  - **当场生效**：引导页内所有选择都经既有配置通道即时写回并刷新运行中状态（`CfgChoice` 新增 `language`、`hotkey` 两项；其余复用既有键），无需重启；`apply_live_settings` 同步刷新当前语言。
  - **随时重看**：托盘菜单 / macOS 菜单栏新增「新手引导」项（`ID_ONBOARDING`），点击以 `Manual` 模式重新打开完整引导；托盘「再点一次确认清空」的二次确认判断同时识别英文 `Confirm` 文案。
- **文档与官网**：
  - 重写 `README.md`（徽标、核心亮点、功能总览、快捷键速查、安装、平台支持、架构与文档索引），补 MIT `LICENSE`。
  - 新增 `site/` 介绍网站（`index.html` / `styles.css` / `app.js` / SVG 品牌资源，中英双语切换、滚动出场、应用窗口 mockup、快捷键与键盘交互演示、动态拉取最新 Release 下载链接），`.github/workflows/pages.yml` 自动部署至 GitHub Pages：<https://chaojimct.github.io/clipx/>。
- **验证**：`cargo check -p clipx-app --bin clipx --locked` 0 error；`cargo test -p clipx-app --bin clipx --locked` 367 passed / 0 failed / 6 ignored（新增 i18n 4 项、onboarding 5 项）。

## v0.10.50 — 2026-12-26

- **修复按住 Win 时方向键仍穿透（Win+↑/↓/←/→ 仍会贴靠 / 最大化 / 最小化）**：
  - **根因**：`set_visible()` 的公共段（每次显隐都会执行）里清零了 `WIN_CYCLE_NAV`。Win+V 呼出时钩子在 V↓ 现场刚把这个「方向键归面板」会话位置起来，逻辑线程紧接着的 `show_popup → set_visible(true)` 立刻又把它清掉；之后按 `Win+↑/↓/←/→` 时 `intercept_win_v` 的导航分支不再命中，落回 `win_take_action` 的 `SwallowAsChord` → 合成完整 `Win+方向键` 注入系统 → 贴靠 / 最大化 / 最小化生效。
  - **修复**：把 `WIN_CYCLE_NAV` 的清零移进 `set_visible` 的 `if !v` 分支——只在隐藏（会话结束）时作废，显示面板不再清。
  - **回归测试**：`keyboard_hook::platform::route_tests::win_v_show_then_arrows_navigate_and_win_release_pastes`（按真实时序走 `Win↓ → V↓ → V↑ → set_visible(true) → ↓↓ → Win↑`，全程只经真实入口 `intercept_win_v` / `set_visible`，断言显示后导航位仍在、↓↓ 被吞并发 `CycleStep(1)`、Win↑ 发 `CycleRelease`）。
- **验证**：`cargo test -p clipx-app --bin clipx --locked` 358 passed / 0 failed / 6 ignored（连跑 4 次稳定）。顺带给会改全局会话态（`VISIBLE` / `WIN_TAKEN` / `WIN_CYCLE_NAV` / 修饰键账本）的单测加了一把 `GLOBAL_SESSION_TEST_LOCK`：原先进程内并行跑时，可见性/修饰键用例会把状态机用例的「隐藏态 / 接管中」前提顶掉（全量跑 1 次复现失败）。Release（sha256 `B8D21746…7AEA88E`）已重新部署本机（PID 97516）。
- **新交互：呼出后按住功能键点方向键上下选择 / 左右翻页，松开功能键直接粘贴，带功能键的方向键不穿透（R2 延伸）**：
  - **交互**：面板呼出后按住功能键（Alt+` 的 Alt、默认 Ctrl+` 的 Ctrl、Win+V 的 Win）：`↑/↓` 上下移动选中（与普通 `↑/↓` 同语义：到首/末条即停、不循环、跨页自动续取），`←/→` 左右翻页（多文件预览打开时逐文件切换，否则按一屏滚动，与 `PgUp/PgDn` 同语义）；方向键导航一下即算「本轮轮选过」，松开功能键直接走既有 R3 松手粘贴当前条并关窗。按住方向键的自动重复逐格/逐屏生效（不做连打轮选的 120ms 去抖）；功能键没按着时方向键原语义不变；呼出功能键为 Shift 时 `Shift+↑/↓` 仍归扩选。
  - **不穿透（根因 → 修复）**：① 普通路由：`keymap::Flags` 新增 `summon_mod_held`（唯一来源 `keyboard_hook::cycle_nav_mod_held()` = `modifier::held_any(CLIP_MOD | MOD_WIN, latch, phys)`，面板隐藏/非会话恒 false），`keymap::route` 新增第 6 段（裸 Shift 之后、Fallback 之前）：`gesture::cycle_nav(vk)` 把 `↑/↓/←/→` 映射为 `CycleStep(±1)` / `CyclePage(±1)`，命中 `Decision::Emit` 整体吞掉（原先落 Fallback 尾巴，`Alt+←/→` 会漏给系统做前进/后退）。② Win 接管：`intercept_win_v` 里 `Win+↑/↓/←/→` 原会被 `win_take_action` 判成 `SwallowAsChord` 合成 `Win+↑/↓/←/→`（贴靠/最大化/最小化/切虚拟桌面）。新增 `WIN_CYCLE_NAV`：本轮 Win+V 呼出面板（`SwallowAsHotkey` 非 repeat 且面板此前不可见）或面板已可见时重新按下 Win（`Swallow` 的 Win↓）置位；`Win↑`、单按 Win 补 tap、`set_visible(false)`、`set_replace_win_v(false)`、接管超时过期清零。置位期间在 `win_take_action` 之前把方向键转成 `CycleStep/CyclePage`，按下/抬起由 `WIN_CONSUMED_KEYS` 成对吞掉，不合成 Win 组合；松 Win 走既有 `CycleRelease` 粘贴并关窗。
  - **逻辑层**：`KeyEvt` 新增 `CycleStep(i32)` / `CyclePage(i32)`；`logic.rs` 新增 `cycle_step`（可见且非空 → `move_selection(clamp)` → `cycle_active = true`）与 `cycle_page`（可见 → `preview_step_image` 未消费时 `scroll_page` → `cycle_active = true`），松手复用既有 `cycle_release`；macOS `keyboard_hook_mac.rs` 的 `route_with` / `visible_key` 同步补 `summon_mod_held` 与武装。
  - **测试**：`gesture.rs` `arrows_map_to_step_and_page`、`keymap.rs` `summon_modifier_plus_arrows_steps_and_pages`（Alt/Win/Ctrl；功能键未按着 → Fallback；非方向键不受影响；Shift-only 优先、Alt+Shift 仍导航）、`keyboard_hook::platform::route_tests::win_cycle_nav_arrows_become_panel_nav_not_win_chord`（直接驱动真实 `intercept_win_v`：Win+↓/←/→ 按下被吞并发 `CycleStep/CyclePage`、按键记入 `WIN_CONSUMED_KEYS`、抬起成对吞掉不再发事件、置位 `CYCLE_ARMED`）、`logic.rs` `cycle_step_moves_selection_clamps_and_arms_release` / `cycle_page_scrolls_a_screen_and_arms_release`。
  - **验证**：`cargo test -p clipx-app --bin clipx --locked` 358 passed / 0 failed / 6 ignored（含上一条的时序回归用例）；`cargo check --workspace --all-targets` 通过；macOS 钩子文件 `rustfmt --check` 语法解析通过（本机无 macOS 工具链，实机待 CI/真机）；本机 Release 已部署运行（`kbd hook installed` / 热键注册日志正常）。键盘端到端手感需真机按键复验：钩子按设计放行注入键（`decide_down`/`handle_keyup` 对 `LLKHF_INJECTED` 直接放行），`SendInput` 合成手势无法驱动本链路。
- **修复 macOS / Linux 上 `cargo test --workspace` 编译失败（`clipx-preview-handler` 的 Windows 专用模块未做平台门控）**：
  - **根因**：`clipx-preview-handler` 是 Windows Shell 的进程内 COM 预览处理器，`windows` crate 只在 `cfg(windows)` 下声明为依赖；但 `lib.rs` 里的 `mod pane_bridge;` / `mod render;` 没有平台门控。`cargo test --workspace` 在 Ubuntu / macOS 上同样会编译这个 crate，直接报 `error[E0433]: cannot find module or crate 'windows'`，v0.10.48、v0.10.49 的 CI 均因此变红（与当次业务改动无关）。
  - **修复**：`lib.rs` 中 `pane_bridge`、`render` 改为 `#[cfg(windows)]` 门控，与 `clipx-tsf` 的非 Windows 存根同一处理思路；纯数据解析、不碰窗口 / GDI 的 `content` 模块保持全平台编译，其单测在非 Windows 上也能运行；非 Windows 平台仍由原有 `stub` 导出同名符号，Windows 产物形态不变。
  - **验证**：本机 `rustup` 装有 `x86_64-unknown-linux-gnu`，`cargo check -p clipx-preview-handler --target x86_64-unknown-linux-gnu --locked --all-targets` 改前复现 10 个 `E0433`、改后通过；Windows 宿主 `cargo test -p clipx-preview-handler --locked` 7 passed / 0 failed。

## v0.10.49 — 2026-12-26

- **修复资源管理器预览窗格尺寸溢出 Explorer、拖动 Explorer 时窗格不跟随或延迟数秒**：
  - **尺寸不对（根因 → 修复）**：窗格浮窗选项里设置了 `window_min_size: 280×200`，GPUI 把它折成 `WM_GETMINMAXINFO` 的 `ptMinTrackSize`（再加窗口边框偏移，宽度下限约 294 逻辑 px，125% 下滑放下约 368 物理 px）；`DefWindowProc` 对 `SetWindowPos` 同样按该最小值钳制。Explorer 预览宿主子窗在 125% 缩放下实测仅约 274 逻辑 px（342 物理 px）宽，落位宽度被静默钳到下限，浮窗比预览子窗宽出约 20 逻辑 px、右缘溢出 Explorer 边界且列被裁。现 `pane_preview_options` 不再设置 `window_min_size`，浮窗矩形与预览子窗逐像素一致。
  - **拖拽不跟随（根因 → 修复）**：`set_pane_z_above_owner` 拿 `GetWindow(owner, GW_HWNDPREV)` 当 `SetWindowPos` 的 `hWndInsertAfter`；稳态下该窗口正是窗格浮窗自己，而 `SetWindowPos(hwnd, hwnd, x, y, w, h, …)` 是静默 no-op——返回成功但 move/resize 全部被丢弃，浮窗就冻在首次落位的矩形上（拖 Explorer 全程不动）；只有 z-order 被别的操作（焦点切换等）改变后才“补一次”，体感即延迟好几秒。现若 owner 的 `GW_HWNDPREV` 已是浮窗自己，改用 `SWP_NOZORDER` 只做移动/缩放；否则沿用原插入逻辑（插到 owner 正上方）。
  - **自愈兜底**：`spawn_pane_watcher` 每 8 拍（≈200ms）心跳复报一次 `PanePlace`；GPUI 侧处理 `PanePlace` 时用 `GetWindowRect` 比对窗格实际矩形是否等于请求矩形，并检查 owner 的 `GW_HWNDPREV` 是否仍是窗格（点一下 Explorer 会把 Explorer 提到浮窗之上、窗格被预览宿主窗盖住），任一不满足就按几何变化强制重新落位。`CLIPX_DEBUG=1` 时落位结果写入 `Data/pane.log` 便于排查。
  - **验证**：`cargo test -p clipx-app --bin clipx` 352 passed / 0 failed / 6 ignored；Release 部署后真机实测（Explorer 1411×708 @125%，预览子窗 342×675 物理 px）：浮窗与预览子窗矩形完全相等、z-order 紧贴 owner 上方；以 16ms/步模拟拖动 Explorer 20 步，子窗每动一步后 1 帧内（≤35ms）浮窗即跟到同一坐标，停下即与子窗相等，拖动结束还原位置同样相等；改 Explorer 高度（560 / 860 / 708）、最大化 / 还原后浮窗矩形均与子窗完全相等；用 `BringWindowToTop` 把 Explorer 提到浮窗之上后，约 190~210ms 内浮窗自动插回 owner 正上方。

## v0.10.48 — 2026-12-25

- **修复 macOS / Linux 发布构建失败**：
  - `logic.rs` 中资源管理器空格预览调用 `explorer_shell::selected_files_for_frame`（该模块仅 Windows 编译）未做平台条件编译，非 Windows 平台改成空选中列表并按未选中收起预览；macOS 的 `foreground_at_show` 初始化改调实际存在的 `mac_win::frontmost_pid()`（原引用不存在的 `frontmost_app_pid`）。

- **修复悬浮球双击粘贴时剪贴板弹窗仍会闪现再收起**：
  - **问题**：旧实现第一击抬起即发送 `FloatBallClick` 呼出剪贴板，第二击才发送 `FloatBallDoubleClick` 粘贴并收起，双击时弹窗总会闪一下。
  - **修复**：`gpui_floatball` 新增 `PendingClick` 挂起单击——抬起只记录球位置与按下时刻，不立即呼出；16ms 轮询 `flush_pending_click` 在 `double_click_ms` 到期仍无第二击才结算为 `FloatBallClick`。窗口内第二次按下在 `begin_press` 消费挂起项改判双击，抬起直接发送 `FloatBallDoubleClick` 直达粘贴，弹窗全程不出现（窗口到期但轮询未结算时先补发上次单击；隐藏、开菜单、右键、弹窗开合变化都会清理挂起项）。`paste_from_ball` 在弹窗未打开时直接以当前前台窗为目标粘贴。
  - **验证**：`cargo test -p clipx-app --bin clipx` 352 passed / 6 ignored；Release 部署后窗口消息实测：单击 150ms 时弹窗未弹出、超过阈值后正常弹出并可再次单击收起；快速双击全程弹窗可见性采样均为 false 且数据库最近使用条目 `last_used_ms` 前移（确认粘贴直达）；慢速两击（间隔超过阈值）按两次独立单击正常开→关。

- **修复设置页下拉选择器变成整行内联列表、撑开页面**：
  - **问题**：上一版把下拉候选直接画在当前设置行下方并占满整行宽度，展开时把后续设置项整体下推，看起来像内联列表而不是下拉菜单。
  - **修复**：`cfg_row_element` 的 Choice 行改为真正的锚定浮层——触发器固定宽 172px、`on_prepaint` 记录 bounds，展开后用 `deferred` + `gpui_kit::base::Positioner`（底部、右对齐、间距 6px、视口边距 8px、自动避让窗口边缘）绘制宽 204px 的圆角浮层菜单，带 1px 细边、柔和投影、当前项浅底 + ✓ 勾选，去掉「当前」尾标；浮层不占布局、不推动任何设置行，点击外部或再次点触发器收起，选候选按原路径即时落盘生效。
  - **验证**：`cargo test -p clipx-app --bin clipx` 352 passed / 6 ignored；Release 部署后真机窗口消息 + PrintWindow 实测：设置窗展开「悬浮环尺寸」显示右侧对齐浮层（小 / ✓ 标准 / 大），下方「环心显示内容预览」等行位置完全不动；选「大」即时落盘并更新触发器文字，再点开选「标准」还原；点浮层外部空白处可收起；关闭设置窗后 `style=0x04000000` 无穿透样式。

- **修复设置窗无标题/点击穿透/不可拖拽关闭 + 设置项改下拉选择并重构分组排版**：
  - **设置窗根因与修复**：隐藏设置/密码库窗时误走 `hide_float`，对承载窗写入 `WS_EX_LAYERED | WS_EX_TRANSPARENT`，再次打开整窗点击穿透，无法点击、拖拽或点 × 关闭；同时 `gpui_popup` 里两个窗的 `TitlebarOptions.title` 为 `None`，任务栏只有图标没标题。现 `style_document` 显式清理 `WS_EX_LAYERED|WS_EX_TRANSPARENT` 并置 `WS_EX_TOPMOST|WS_EX_APPWINDOW`，新增 `hide_document`（Windows 只 `ShowWindow(SW_HIDE)`，不写穿透样式），设置窗/密码库窗隐藏改走它；补窗口标题「Clipx 设置」「Clipx 密码库」，设置窗尺寸调整为 860×640。
  - **设置界面重构**：`CfgRow` 增加 `group` 子分组；`CfgKind::Choice` 改为 `{key, value, label, options}`，所有点击循环项（主题、面板键、弹窗位置、点击隐藏、粘贴方式、悬浮环尺寸、对话框跟随、快速查找打开/跟随、检索引擎、OCR 引擎）全部改为锚定浮层下拉选择器（当前项浅底 + ✓ 勾选，点候选按原始值落盘、即时生效，展开不推挤其它设置行），不再「点一下换一档却不知道能切到啥」；`cfg_choice_apply(s, key, value)` 改为白名单按值写入并拒收非法值；右侧详情改为「模式色竖条 + 子分组标题 + 圆角分组卡片」，细化常规、剪贴板、记录与检索、文件夹跳转、快速查找、行内补全、密码库、OCR、预览窗格、空格预览、高级、关于各分区的分组与排版。
  - **双击悬浮球回归根因与修复**：旧实现按下只置 `pressing = true`，依赖 16ms 拖动轮询采样到左键松开后才结算发事件；首击呼出弹窗期间主线程忙碌，轮询若没采到两击之间的松开，第二击按下会被并入第一按压，最终只发一次 `FloatBallClick` 把首击打开的弹窗收起。现球元素直接绑定 `on_mouse_up`，抬起立即走唯一结算出口 `finish_press(cx)`（按配置 `double_click_ms` 在第二次按下判定双击、单击记按下时刻、双击/拖动清空）；轮询只负责拖动挪窗 + 丢 UP 兜底；新按压遇到未结算的旧按压先结算旧按压，绝不吞第二击。
  - **验证**：`cargo test -p clipx-app --bin clipx` 352 passed / 6 ignored（`cfg_choice_sets_known_values_and_rejects_unknown` 覆盖按值落盘/非法值拒收，新增 `choice_rows_expose_all_candidates_and_groups_are_contiguous` 锁定候选表与分组连续性）；Release 部署后真机实测：设置窗 `ex=0x00240008`（无 `WS_EX_LAYERED|WS_EX_TRANSPARENT`，含 `WS_EX_APPWINDOW`）、标题「Clipx 设置」；右键菜单打开设置→拖标题栏整窗平移→点导航切到剪贴板/高级/关于均正常→点开「悬浮环尺寸」下拉显示 小/标准/大 且当前项勾选「当前」→选「大」`settings.json` 即时落盘、再选回「标准」还原→点 × 正常隐藏且无穿透样式；悬浮球慢速两击（间隔 700ms）严格开→关、快速双击（100ms）首击开弹窗第二击触发粘贴（当前桌面处于锁屏状态，剪贴板写入被系统拒绝，`paste.log` 记录一次单条粘贴尝试，真实粘贴落入目标窗待解锁后复验）。

- **双击间隔阈值可配置 + 剪贴板弹窗跟随悬浮球拖动**：
  - **双击间隔阈值**：新增设置 `double_click_ms`（设置 → 剪贴板 → 「双击间隔阈值」，150~1000ms，默认 500ms）；列表行双击粘贴（`handle_row_click`）与悬浮球双击直达粘贴（`gpui_floatball`）共用同一配置，不再依赖系统固定 `GetDoubleClickTime`。GPUI 列表行点击统一交逻辑层判定单击/双击，避免系统阈值覆盖用户配置；悬浮球改为本地记录上一次单击抬起时间，按下时按配置阈值判定双击，拖动/右键菜单会清空待双击状态。
  - **弹窗跟随**：剪贴板主弹窗可见时，拖动悬浮球会在每帧移动球的同时，按拖动起点记录的「球→弹窗」相对位置一起平移主弹窗（并联动已展开的预览窗），按目标屏工作区钳制避免滑出屏幕；拖动结束弹窗停在跟随后的位置保持打开（不会因拖动关闭或跳回旧锚点）。
  - **验证**：`cargo test -p clipx-app --bin clipx` 351 passed / 6 ignored（新增阈值边界、弹窗相对位移/工作区钳制、设置解析钳制等用例）；Release 部署后真机验证悬浮球拖动时弹窗跟随：球移动 (-150,-80)，弹窗同位移跟随且保持打开，拖回原位后球与弹窗位置均还原。

- **修复右键切换「内容预览」触发 UAC、同意后 Clipx 直接闪退**：
  - **根因一（互斥体探测句柄泄漏）**：`ensure_single_instance` 在 `--restart` 等待旧实例退出时循环调用 `OpenMutexW`，返回的裸 `HANDLE` 从未 `CloseHandle`。新实例自己攥着探测句柄，旧实例退出后互斥体仍存在，一直等到 3s 超时返回「已在运行」并退出；旧实例此时已被 `request_quit()` 结束，于是提权重启/重启交接变成双实例全无。现每次探测后立即 `CloseHandle`，旧实例释放互斥体后新实例立刻接管。
  - **根因二（无关设置也触发提权重启）**：`apply_live_settings` 每次设置保存都按 `run_as_admin` 做提权/降权重启；非提升实例（`--restart` 启动）下改任何设置（包括悬浮球右键「内容预览」）都会弹 UAC 并退出旧进程。现仅在用户显式切换「以管理员身份启动」（`CfgBool("admin")`）时调用 `reconcile_admin_elevation`，其他设置保存不再触发 UAC/重启。
  - **验证**：`cargo test -p clipx-app --bin clipx` 349 passed / 6 ignored；Release 部署后两进程仿真 `--restart` 接管：旧实例启动后拉起带 `--restart` 的新实例，结束旧实例，新实例存活并写入热键与托盘日志；锁屏下用窗口消息实测右键菜单点「内容预览」：`preview` True↔False 两次翻转均保持同一 PID（60104）、无 `consent.exe`（不弹 UAC）、不退出，同时把悬浮球位置恢复为用户原位置 `x=4426 y=834`、预览恢复开启。

- **悬浮球新增右键菜单与双击直达粘贴，并修复快捷键切换模式后悬浮球不同步**：
  - **快捷键不同步根因**：全局热键注册失败或弹窗可见时由低级键盘钩子接管，钩子路径发的是 `AppEvt::Key(KeyEvt::BatchHotkey)`，`logic.rs` 里再递归转成 `AppEvt::BatchCycle` 执行；但外层帧刷新判定 `ball_event_relevant` 只认 `BatchCycle` 不认钩子 `Key(..)` 事件，导致模式已切换、悬浮球仍停在旧配色/旧队列状态。现把 `BatchHotkey / WinV / Toggle` 补进 `ball_event_relevant`，钩子路径切换模式或开关弹窗后同样立即重发悬浮球帧。
  - **右键菜单**：不新建窗口，直接在 `300×236` 透明承载窗内、球左侧绘制与悬停胶囊同语言的自绘菜单（圆角 12、97% 底色、1px 细边、无阴影）。内容：顶部标题「粘贴模式」；三行模式「普通模式 / FIFO 队列 / LIFO 队列」（模式色圆点 + 当前模式淡底高亮 + 右侧勾选）；分隔线；「内容预览」开关（勾选状态同步 `floating_ball_show_preview`）、「打开剪贴板 / 关闭剪贴板」（按弹窗开合态切换）、「设置…」；底部提示「双击悬浮球直接粘贴」。布局常量与矩形计算集中在 `float_ball.rs`（`ball_menu_rect_in_window`），三种球尺寸下均不遮球、不越窗。
  - **菜单命中与收起**：`gpui_float.rs` 新增活动菜单矩形原子与 `cursor_in_ball_menu`，`WM_NCHITTEST` 在菜单打开期间把菜单矩形也视为可交互区；光标在球或菜单上时维持禁用整窗穿透，其余透明区仍完全放行点击。右键再次点击或左键点球收起菜单；选项点击后立即收起；光标离开球与菜单约 450ms 后自动收起；菜单打开时隐藏悬停胶囊，球尺寸变化时同步更新命中矩形，隐藏窗口时清理菜单状态。
  - **双击直达粘贴**：新增 `AppEvt::FloatBallDoubleClick` 与 `paste_from_ball`；悬浮球 `begin_press` 按 `click_count >= 2` 在松手时直接发双击事件（不延迟单击，首击仍立即响应）。逻辑层抽出与列表回车共用的 `paste_list_item`：普通模式贴最新一条，FIFO/LIFO 贴队列消费顺序队首并出队，队列模式队列为空时回落贴最新一条；无内容提示「没有可粘贴的内容」，成功时同步收掉双击首击打开的弹窗并复用 350ms 防抖、目标窗恢复、卡修饰键自愈与高权限目标提示。
  - **验证**：`cargo test -p clipx-app --bin clipx` 349 passed / 6 ignored（新增 `ball_menu_rect_fits_and_never_covers_ball` 与 `float_ball_refreshes_on_hook_hotkeys_and_double_click`）；Release 部署后 PrintWindow 抓图确认右键菜单版式、三行模式全称、当前模式高亮与勾选、内容预览勾选同步；窗口消息实测点击模式行可切到 FIFO 并写盘、点击「内容预览」可翻转 `floating_ball_show_preview`、菜单项点击后立即收起；`WM_NCHITTEST` 实测菜单关闭时菜单区返回 `HTTRANSPARENT(-1)`、打开时返回 `HTCLIENT(1)`，球圆与透明区行为不变；光标离开后菜单自动收起。测试后已把用户原模式恢复为 `Off`、位置未动；因桌面处于锁屏，弹窗呼出/双击粘贴的真实鼠标闭环待在解锁桌面补一次手测。

- **修复按住 Win 连点 V 无法切换下一条（Win+V 轮选被全局热键退化为开关）**：
  - **根因**：`replace_win_v` 打开时 `register_all` 会先注册 `Win+V` 全局热键，注册成功分支又调用 `set_replace_win_v(false)` 关掉低级键盘钩子。钩子退出后 Win+V 只剩热键 `AppEvt::Toggle` 语义（开→关→开），不再有「同一轮按住 Win 期间重复 V = 切下一条、松开 Win = 粘贴并隐藏」的轮选行为；注册失败时才回退钩子拦截，所以早期现场正常、配置生效后反而回归。
  - **修复**：注册成功分支不再关闭 `set_replace_win_v`，Win+V 继续由低级键盘钩子接管（吞掉按键并负责连点 `cycle_advance` / 松手 `cycle_release`），已注册的全局热键仅作钩子失效时的兜底；同步修正 `HotkeySet.replace_win_v` 与 `hotkeys_from_settings` 的注释说明。
  - **验证**：`cargo test -p clipx-app --bin clipx` 347 passed / 6 ignored；用 debug 实例的注入键物理模拟开关（`CLIPX_TEST_KEY_INJECT` + `CLIPX_TEST_PHYS`，验证后已还原临时代码）注入 Win↓ + V×3 + Win↑：修复前 `hotkey_debug.log` 出现 `fire id=536870952 evt=Toggle`、`winv_debug.log` 为空；修复后 `winv_debug.log` 记录三次 `SwallowAsHotkey` + `INTERCEPT`，帧日志 `sel=0→1→2`，Win↑ 后 `hide ... cyc=1` 走松手粘贴，Release 部署后等待物理键盘实测。

- **「钉住窗口」移出更多菜单，改为顶栏独立图标按钮切换；顶栏同步收紧以容纳三项图标与队列胶囊**：
  - **改动**：主弹窗顶栏右侧由「筛选 → 外观 → 更多」改为「筛选 → 外观 → 钉住 → 更多」，钉住按钮用 `Pin` / `PinOff` 图标，已钉住时以主题强调色 + 淡主色底高亮（与外观/更多 `icon_button` 同一视觉语言），点击发送 `AppEvt::PinWindow`；更多菜单删除「钉住窗口 / 取消钉住窗口」项（保留快捷键、关于、帮助、清除未固定），清除项上间距随新顺序修正。
  - **顶栏适配**：新增第三个图标后在 422px 宽度会挤掉队列胶囊，故图标按钮由 28×28 缩到 24×24（圆角 7，与筛选按钮/模式切换轨道同高对齐，图标字号 14.5），右侧图标组间距 6→4，筛选按钮左右内边距 8→6、图文间距 3→2，模式分段宽 38→36，顶栏主间距 6→5；标题与模式切换之间留出约 40px 弹性空隙，队列胶囊（最小 22px + 4px 间距）出现时仍可完整容纳。
  - **验证**：`cargo test -p clipx-app --bin clipx` 347 passed / 6 ignored；Release 部署后真机截屏确认未钉住态顶栏三图标与筛选、模式控件对齐、标题到模式切换留白约 40px；点击钉住图标后弹窗在移开鼠标后保持显示、图标变主题色高亮、底部「释放」变「解除」，再次点击取消钉住并点击外部后弹窗正常隐藏。

- **悬浮球透明承载窗不再拦截下层点击（修复悬停预览隐藏后原区域仍吃鼠标的问题）**：
  - **根因**：悬浮球与悬停胶囊共用一块 `300×236`（随 DPI 缩放）的透明承载窗，此前只在 `WM_NCHITTEST` 里把球圆外返回 `HTTRANSPARENT`；但跨进程窗口不采纳 `HTTRANSPARENT`，`WindowFromPoint` 仍命中原窗，导致胶囊收起后的空白透明区域、以及球体四周都挡住下层窗口点击。而 DirectComposition 承载窗只有同时叠加 `WS_EX_LAYERED | WS_EX_TRANSPARENT` 才会被系统命中测试跳过，但该样式会让整窗（包括球体）一起穿透。
  - **修复**：新增 `set_ball_click_through`，按全局光标位置动态切换承载窗穿透态——光标不在球圆内时加 `WS_EX_LAYERED | WS_EX_TRANSPARENT` 让整窗透明区（含隐藏的悬停胶囊区域）真正放行点击；光标进入球圆或按压拖拽期间恢复原样式，保证球体悬停、点击呼出剪贴板与拖拽正常；`show`/`hide` 与初始化时也同步一次穿透态，避免残留可点击状态。悬停胶囊内容预览保持原样。
  - **验证**：`cargo test -p clipx-app --bin clipx` 347 passed / 6 ignored；真机 Release 部署后用 `WindowFromPoint` 验证光标在球外时透明区与球区均命中下层窗口、移入球体后球心恢复命中本窗并可点击/拖拽，悬停胶囊仍正常显示。

- **悬浮球环心默认改为展示「粘贴类型」+ 新增「环心显示内容预览」开关**：
  - **默认只展示类型**：新增 `floating_ball_show_preview`（默认 `false`，设置页「常规 → 环心显示内容预览」）：关闭时环心用线性图标 + 类型名展示即将粘贴的类型——图片/文本/代码/链接/颜色，文件展示大写扩展名（最多 5 字符，无扩展名显示 `FILE`，长扩展名自动收字号），空内容显示剪贴板图标；不再直接铺满图片缩略图或大段文字。开启后恢复原内容预览（图片圆形缩略图、文本摘要、链接域名、颜色色块等）。悬停胶囊始终展示具体条目预览，不受该开关影响；旧 `floating_ball_show_type` 配置与「环心仅显示类型」开关由新语义替换。
  - **顺带修复图标不绘制**：内联 `svg().data(...)` 在 GPUI 中走 `text.color` 单色 alpha 蒙版，`icon_el` 之前没设 `text_color`，所有环心图标（含空态、图片/文件回退图标）都不显示；现显式 `.text_color(col(color, alpha))`。
  - **验证**：`cargo test -p clipx-app --bin clipx` 347 passed / 6 ignored（新增 `center_type_shows_kind_name_or_file_extension` 并断言默认 `show_preview=false`）；Release 部署后 PrintWindow 抓图确认默认环心为「图标 + 文本」、开启开关后恢复内容预览、关闭后回到类型展示，100% 屏球体与环心居中正常。

- **悬浮球环心图片圆恢复正圆且居中（修复裁切/位置异常）**：
  - **根因**：普通态图片圆已放大到 `3.0em`（48px），但环心预览容器仍是旧文本尺寸 `2.55em × 2.4em`（40.8×38.4px）；GPUI 默认 `flex` 行布局会让子项按 `flex-shrink: 1` 在主轴上被压缩，实际图片容器被压成 `40.8 × 48`（200% 屏实测 82×96 物理像素）的椭圆/圆角矩形，半径按长边取 `sz/2` 后出现右侧/底部直边与偏位。
  - **修复**：新增 `center_image_diameter` / `center_preview_box`，图片态预览容器随 `normal_mix` 撑到至少与图片圆等边长（普通态 `3.0em` 正方形；队列态保留原 2.3em×2.2em 槽位，模式标签位置不变），非图片文本/链接仍保持原 2.55em 排版宽度；图片圆容器补 `flex_shrink_0()` 禁止被父布局压缩。
  - **验证**：`cargo test -p clipx-app --bin clipx` 346 passed / 6 ignored（新增 `center_image_preview_box_never_shrinks_circular_thumbnail` 覆盖三档尺寸/过渡值/换头缩放）；Release 部署后在 200% 屏（600×472）复制四象限测试图实测 PrintWindow 放大，图片呈完整正圆、四象限交点位于球心、无直边/偏移，随后恢复剪贴板内容。

- **悬浮队列环：修复拖拽时的系统强调色整窗边框 + 高 DPI 单击总被当成移动 + 跨 DPI 显示器拖拽样式错乱/裁剪**：
  - **金色边框根因**：`show_balloon` 把 `DWMWA_NCRENDERING_POLICY` 设成了 `1`（`DWMNCRP_ENABLED`，误当成关闭），且未关闭 Win11 圆角与系统边框色；悬浮球窗口一旦被激活（拖拽 `SetCapture` 等路径），DWM 就沿 300×236 透明承载窗画出系统强调色圆角框（用户截图采样为 `#FFB900`）。现改为 `DWMNCRP_DISABLED(2)` + `DWMWA_WINDOW_CORNER_PREFERENCE=DONOTROUND(1)` + `DWMWA_BORDER_COLOR=DWMWA_COLOR_NONE`，子类化 WndProc 同时吞掉 `WM_NCACTIVATE`/`WM_NCPAINT`，激活态下也不再出现整窗金色/灰色轮廓。
  - **单击总被当成拖动根因**：点击容差 `CLICK_SLOP_PX=3` 是物理像素，本机 200% 主屏上仅有 1.5 逻辑像素，正常单击轻微手抖即被判为拖动（抑制 `FloatBallClick`、只发 `FloatBallMoved`）。现改为 `CLICK_SLOP_DIP=4.0` 按按下时窗口 DPI 换算（100% 屏 4px、200% 屏 8px），点击/移动判定改用真实窗口位置 + 当前 DPI 反算球原点，不再用过期的按下坐标。
  - **跨 DPI 错乱根因**：旧版全链路用「窗口左上角」探测显示器 DPI 来定窗口尺寸，但跨在两块不同 DPI 屏上时窗口 DPI 由主体/球心决定，左上角与球心可能分属不同屏，导致 GPUI 按 1x 渲染而窗口被改成 2x（或反向：窗口 300×236 裁掉 600×472 渲染的右半边）；同时拖拽锚点固定为按下时窗口左上角，跨屏缩放后光标在球上的抓取点会跳变，松手又用滞后的 `last` 反算落点。现新增 `ball_placement`（按球心迭代取目标屏缩放）、`force_window_dpi`（先整窗挪进目标屏内部触发 `WM_DPICHANGED`，再移回最终位置并校正 `300×236 × scale` 物理尺寸）、`apply` 检测窗口 DPI 与目标屏不一致时重新落位；拖拽改为按光标所在屏缩放 + 归一化抓取比例 `grab_fraction`/`drag_ball_origin` 逐帧重算球原点，worker 按目标屏 DPI 同步落位；松手清空 `placed` 缓存，由逻辑层回发最终落点帧走完整 Show 统一收口。
  - **验证**：`cargo test -p clipx-app --bin clipx` 345 passed / 6 ignored（新增 `click_vs_drag_threshold_scales_with_dpi`、`drag_keeps_cursor_on_same_ball_point_across_dpi`）。真机 Release 部署后用真实鼠标输入回归：100%↔200% 拖拽全程窗口在 `300×236@dpi96` 与 `600×472@dpi192` 间正确切换，PrintWindow 抓图球体完整无裁剪；200% 屏按下后抖动 6px 松开正常打开剪贴板且悬浮窗位置不变；临时激活悬浮窗后桌面实拍逐像素扫描边框带金色像素 0；拖拽停在 DPI 边界线上松手后仍为 `300×236@dpi96` 且球体完整可见。

- **悬浮球普通态图片圆放大**：普通模式没有模式标签占位，环心图片圆的直径由 `2.2em`（约 35px）放大到 `3.0em`（约 48px，占球内圈直径约 86%），距内环沿留约 2.8u 呼吸间隙，不再浪费球心空间；队列态仍保持 `1.8em` 给下方 FIFO/LIFO 标签留位。`cargo test -p clipx-app --bin clipx` 344 passed / 6 ignored，Release 部署后 PrintWindow 抓图确认放大后的图片圆完整、不压内环。

- **桌面悬浮剪贴板队列环（按 OpenDesign `floating-icons.html` 1:1 还原）**：
  - **视觉与语义**：普通态为玻璃质感圆球 + 细环 4.4s 呼吸 + 环心最新条目预览；FIFO/LIFO 模式切换为设计模式色，显示 20 项满量程进度弧、>20 项外圈细轨、光点（FIFO 随进度绕环、LIFO 固定顶部）、入队/出队涟漪、计数徽标（>99 显示 `99+`）与环心模式标签；悬停时球体轻抬并在上方展开胶囊（模式圆点、模式名、真实条数/队列数、即将粘贴/下一个条目预览，空态显示「暂无记录/队列为空」）；`popup_open` 时隐藏胶囊并加 2px 模式色描边。新增「悬浮环尺寸」三档（小/中/大）与「环心仅显示类型」设置，数据来自真实剪贴板历史与批量队列。
  - **真彩渲染（根因修复）**：GPUI 的 `svg().data(...)` 是单色 alpha 蒙版（不设 `text_color` 直接不画，设了也没法表现多色渐变与白描边），旧版球体因此发灰、悬停后表面消失。现新增 `resvg` 依赖，用 resvg/tiny-skia 把静态球底（径向柔光 + 渐变底 + 1px 边框 + 顶部内高光）光栅为真彩 PNG 并按尺寸/主题/模式色缓存；轨道、进度弧、外圈细轨与光点改由 GPUI `canvas` + `PathBuilder` 直接矢量绘制（先画路径、再手工圆帽补齐 round cap），不再逐帧重光栅与 PNG 编解码（后续圆周灰边修复已把球底也改为全矢量并移除 `resvg` 依赖）。
  - **悬停/交互修复**：透明区 `WM_NCHITTEST → HTTRANSPARENT` 放行后 GPUI 收不到 mouse-leave，导致胶囊粘住；改为 40ms 全局光标轮询判定是否在球体圆内，并驱动呼吸动画；默认落点改到鼠标所在显示器工作区右侧（避开主屏桌面挂件），越界/失效屏夹回工作区；`show_balloon` 直接调整自身窗口尺寸并在显示后二次抬顶置，不再调用 `resize_hwnd` 覆盖 `POPUP_HWND`；修复 `compose` 粘贴动画以旧帧模式判定普通态点头/队列态换头。
  - **验证**：`cargo test -p clipx-app --bin clipx` 340 passed / 6 ignored（新增球体 PNG 光栅测试，并导出普通/FIFO/LIFO 三态预览）；真机部署 Release 后窗口实拍确认球体真彩渐变、环心最新剪贴板预览、悬停胶囊出现与移开后消失、真实条数 9053 同步。
  - **观感打磨（按真机反馈）**：图片缩略图给 `img` 自身补圆形圆角，修复父级 `overflow_hidden` 不裁切 GPUI 图片导致缩略图呈方形的问题；右下角计数徽标缩小（字号 `max(0.56em, 7px)`、高 `1.18em`、宽随位数自适应）并外移到球缘外侧，不再遮挡球面与 FIFO/LIFO 标签；去掉球体与悬停胶囊全部外投影/模糊光晕，只保留干净细描边。动画升级为常驻 16ms 帧循环：进度弧/外圈细轨/光点过渡 560ms，计数徽标数字逐帧滚动 + 宽度形变 + 入场缩放，普通→队列切换时数字从 0 滚到真实队列数，任意计数/队列变化自动触发心跳弹跳、涟漪与换头动画，环心预览与模式色平滑交叉淡入。
  - 验证补充：`cargo test -p clipx-app --bin clipx` 341 passed / 6 ignored；真机部署后 PrintWindow 抓图确认球体与胶囊无外阴影、悬停胶囊正常出现/移开消失，间隔帧像素差确认呼吸动画在运行，静置 CPU 约 1% 单核。
  - **丝滑度、队列进度与配色修正（按真机反馈）**：① 动画改由 `Render::render` 中 `window.request_animation_frame()` 按显示器 vsync 连续驱动，16ms 定时器只轮询全局光标悬停且仅在悬停态变化时 `notify`；② 抽 `queue_ring_targets`，普通态不再把历史总条数（如 9053）当队列进度，进入队列模式时弧长/外圈细轨/光点角度均从 0 顺滑填到真实长度（如 1 项=5% 弧 + 18° 光点），队列内增减从当前显示值接续，修复「先满圈清空再重填」；③ 悬浮球模式色对齐主面板粘贴模式：普通态用用户主题强调色（默认 `#139493`）、FIFO `#2563EB`（蓝）、LIFO `#CA8A04`（琥珀），环心标签/徽标使用实色模式底白字；④ 移除会缩放出圈的涟漪/脉冲绘制，外圈不再出现断续灰线，内圈轨道严格收在球半径以内（30.2u < 32u）。
  - 验证补充：`cargo test -p clipx-app --bin clipx` 344 passed / 6 ignored（新增队列进度目标、弧起点/顺时针方向单测与三模式配色断言）；真机部署 Release 后 PrintWindow 抓图确认普通态球体干净无外圈虚线、主题色对齐主面板，650ms 间隔帧采样差 153 像素证明 vsync 动画持续运行，悬停胶囊正常显示/收起。
  - **圆周灰边/不平整修复（按真机反馈）**：截图逐像素分析发现球缘外侧有一圈比背景和球面都更暗的 1px 灰线（例：背景 `(187,203,218)`、球面 `(248,248,248)`，边缘像素却是 `(155,169,185)`）。根因是 GPUI 的 `img` 走线性采样，而 PNG 是直通 alpha，圆外透明像素 RGB=0，GPU 双线性插值把白色边缘和透明黑的 RGB 混在一起产生暗边；再叠加缩小采样，圆周出现轻微毛刺与上下左右灰线。现去掉 PNG 贴图，球底（竖向渐变 + 左上模式色柔光 + 1px 内描边 + 顶部内高光）与圆环/进度弧/外圈细轨/光点全部由 `canvas` + `PathBuilder` 直接矢量绘制：渐变用 GPUI `linear_gradient`，描边与高光按圆弧路径绘制，GPU 原生抗锯齿、任意 DPI 无贴图采样抖动；同时移除 `resvg` 依赖和 PNG 缓存字段。
  - 验证补充：`cargo test -p clipx-app --bin clipx` 343 passed / 6 ignored；真机部署 Release 后 PrintWindow 逐像素采样确认球缘最外像素由旧版暗灰 `(155,169,185)` 变为干净亮白 `(253,252,251)`，无任何暗于背景/球面的灰线像素，斜向边缘为 4 级平滑抗锯齿过渡；桌面实拍与悬停胶囊正常，静置 CPU 约 0%。
  - **悬停胶囊改为展示「当前将要粘贴的内容」**：普通态前缀改「即将粘贴」、队列态保持「下一个」，去掉此前「图片 · 图片 1752×965」的类型重复（图片只显示 `1752×965`）。按条目类型渲染真实内容卡片——图片展示 68×46 圆角缩略图（按 `ThumbRow` 真实宽高比 contain，不裁切、不再只给类型图标）+ 尺寸说明；单文件/多文件展示扩展名徽标 + 文件名（多文件第二行显示第二个文件名或「等 N 个文件」）；文本/代码/链接显示最多两行摘要；颜色显示色块 + 色值；空态与「环心仅显示类型」仍显示简洁语义行。胶囊宽度/高度按内容自适应，最大高约 85；`BALLOON_TOP_INSET` 88→104 为加高后的预览卡留足顶部空间，不再裁掉圆角与标题行；新增 `clipx_floatball_preview` 单测覆盖标题去重与多文件拆分，新增 `CLIPX_FLOATBALL_FORCE_HOVER=1` 诊断开关供无交互桌面抓图验证。
  - 验证补充：`cargo test -p clipx-app --bin clipx` 344 passed / 6 ignored；Release 部署后 PrintWindow 抓图确认悬停预览卡完整显示「普通 · 共 9063 条 / 即将粘贴 · 图片 / 333×247」、缩略图清晰无裁切、卡片无外阴影；后续需以真实鼠标悬停复验移开自动收起。

- **资源管理器预览窗格失焦/切窗口不再空白或露出「正在加载预览…」**：
  - 复现后确认根因有两层：① 界面已委托给主进程 GPUI 浮窗渲染时，`clipx_preview_handler.dll` 的底层 GDI 子窗口仍保持 `Loading` 状态并绘制「正在加载预览…」占位；② 主进程按前台 watcher 隐藏置顶窗格浮窗，导致 Explorer 失焦/切换窗口/截图工具激活时预览被直接藏掉，底层留白（或旧占位）就暴露出来。
  - 现在 `Ui::paint` 在 `delegated` 委托态只填充背景、不绘制任何加载/内容文字；同时主进程窗格窗口改为**普通非置顶顶层窗**，通过 `SetWindowPos` 插在所属 Explorer 正上方（取 owner 前一个普通层窗口作为 `hWndInsertAfter`，没有则用 `HWND_TOP` 普通窗层顶端；不能直接传 owner，Win32 里那会把窗格插到 owner 下方）：Explorer 在前台时压住它，切到其他程序时由那个程序自然遮挡，不再隐藏窗格；Explorer 回到前台/从最小化恢复时重新插回正上方。窗格只在所属 Explorer 最小化或子窗口销毁时隐藏，截图、切窗口、失焦都不会再把预览藏成空白。空格预览仍是置顶独立浮窗，切前台自动关闭，并在窗格更新时保持在最上层。
  - 验证：`cargo test --release -p clipx-app --bin clipx space_and_pane` 通过；真机回归 Explorer 选中大 `.xlsx` 后在预览窗格正常渲染，前台切到其他窗口时预览窗格区域保持渲染、不再隐藏或变空白。

- **空格预览 / 资源管理器预览窗格：图片 OCR 可拖选 + 二维码识别**：
  - **图片 OCR 接入统一预览**：`PreviewFloat` 的图片视口能力复用到空格预览与资源管理器预览窗格：首帧先出图不等待识别，独立 `clipx-space-ocr` 线程按需构建 `AutoOcrEngine` 异步返回文字行/词框（按路径+修改时间+大小缓存 64 条），严格按 `gen + path` 校验当前帧后应用；行框高亮支持拖选、双击选词，选区浮条「复制 / 搜索」与右键复制在空格/窗格下直接写剪贴板或调默认浏览器搜索（逻辑层 `preview_open=false` 不参与的路径改走 `CopyPlain` / `OpenUrl`）。OCR 浮条与二维码面板加 `occlude()` 防止点击穿透到底层文字选区。
  - **二维码识别与展示**：`clipx-ocr` 新增 `qr` 模块（`rqrr 0.10.1`，关闭默认 feature），`decode_rgba` 透明像素按白底合成灰度，支持多码与相对整图的归一化定位框；`PreviewData`/`SpaceFilePreview`/`UiState`/`PreviewSnap`/`PreviewFloat` 透传 `qr`，图片页在图上绘制绿色定位框并在视口底部显示紧凑二维码条（最多 4 条，超出提示「另有 N 个二维码」；每条可复制，`http/https/www.` 文本提供「打开」走系统默认浏览器）。
  - **验证**：新增 `qr.rs` 真图解码与定位测试（`qr_url.png` / `qr_canvas.png`，600px 画布约 11ms）、`space_image_preview_carries_qr_result` 集成测试；`cargo test --release -p clipx-ocr` 19 passed / 2 ignored，`clipx-app` 333 passed / 6 ignored，`clipx-preview-handler` 7 passed，`xdoc-gpui` 8 passed / 1 ignored。真机资源管理器预览窗格确认图片秒开、二维码绿框/底栏、OCR 异步加载与拖选浮条；同步 Clipx 的表格锁轴补丁到 FindX 并推送 `main`。

- **资源管理器预览窗格空白修复 + 窗格材质 + 空格预览 Shift/截图不穿透**：
  - **侧边预览空白（根因）**：Explorer 默认在低完整性 `prevhost.exe` 中加载 `IPreviewHandler`，该进程无法访问 Explorer（中完整性）的父窗口句柄：`IsWindow(parent)=false`、`CreateWindowEx` 返回 `ERROR_INVALID_WINDOW_HANDLE`，且真实调用顺序是先 `SetWindow(父窗口, 0 尺寸矩形)` 就立刻 `DoPreview`（首次预览前不调 `SetRect`）。处理器注册时写 `DisableLowILProcessIsolation=1`（HKCU 镜像 + 尽量写 HKLM，Explorer 只采纳 HKLM，需管理员运行 Clipx）；`Handler` 新增 `pending` 记录父/矩形，父窗口有效时零尺寸也先建 1×1 子窗口，`SetRect`/`SetWindow` 带真实矩形再贴齐。应用侧窗格 watcher 不再把隐藏式 Shell 预览宿主的 `IsWindowVisible(child)` 当硬条件，初始 700ms 不要求前台匹配并识别任意 Explorer 前台窗口，避免空白/抖动。
  - **空格预览 Shift 穿透与表格横向滚动联动**：预览打开时修饰键（Shift/Ctrl/Alt/Win）与系统截图键（PrtSc、Win+Shift+S）在键盘钩子里直接放行且不关闭预览；GPUI 平台原生把 Shift+滚轮转成横轴 `ScrollDelta::Lines(x)`，Shift+滚轮横向滚动不再关掉预览或触发系统截图。xdoc-gpui 表格的纵向 `uniform_list`（渲染表格行列表的虚拟滚动组件）与单元格浮层加 `restrict_scroll_to_axis`，不再把横向 delta 回退映射成纵向滚动，修复 Shift+滚轮横向滚动时表格同时上下滚动的问题。
  - **预览窗格窗口材质**：窗格 `PreviewFloat` 跟随全局 Acrylic/Glass 与深浅主题（`apply_pane_acrylic_hwnd`：`DwmExtendFrameIntoClientArea(-1)` + `Accent=4` legacy 亚克力 + 窗格半透明底色），仍以 `DWMWA_WINDOW_CORNER_PREFERENCE=DONOTROUND`、`DWMWA_NCRENDERING_POLICY=DISABLED`、无边框色压回直角/无阴影/无边框原生轮廓。
  - 验证：真实 Explorer 新窗口选中 `sample.docx` 侧边窗格由同一 GPUI 引擎正常渲染（`sample.xlsx` 同链路通过）；`cargo test --release -p clipx-preview-handler` 7 passed，`cargo test --release -p clipx-app --bin clipx` 330 passed / 6 ignored。

- **资源管理器预览窗格：无法提取正文的文件展示文件信息卡**：
  - 新增共享 `clipx_doc::FALLBACK_EXTS`（`exe/msi/dll/sys/zip/rar/7z/tar/gz/xz/iso/apk/jar/bin/db/sqlite/woff2/lnk` 等 31 种二进制、安装包、压缩包、字体与快捷方式类型）。预览处理器注册时仅在这些类型尚无第三方预览器时写入 HKCU 映射，已有真实预览器（如字体预览或第三方压缩包预览）保持原样；关闭插件按备份恢复。
  - 元数据卡 `binary_card` 改为结构化文件信息（文件名、类型、大小及字节数、修改时间、完整路径），主面板、空格预览与资源管理器预览窗格共用；修改时间使用本地 `YYYY-MM-DD HH:MM`。
  - 说明：从网上下载且带 Mark-of-the-Web 标记的文件（如浏览器下载的 PDF）在 Explorer 预览窗前会由 Windows 自身弹「你尝试预览的文件可能对你的计算机有害…仍然预览」，该安全门控发生在调用 `IPreviewHandler` 之前，处理器无法绕过；点击「仍然预览」或文件属性里勾选「解除锁定」即可，Clipx 空格预览直接读文件不受影响。
- **空格预览与资源管理器侧边预览窗格改为独立窗口，可同时存在**：
  - 此前空格预览、主面板预览与资源管理器预览窗格共用同一个 GPUI `PreviewFloat` 窗口与同一 `SpacePreviewMsg` 通道/代际：按空格打开居中预览会清掉 `PANE_CHILD` 并把窗格浮窗挪作空格预览，右侧窗格只剩底层处理器子窗口的 GDI「正在加载预览…」占位。现在资源管理器窗格拥有独立的 `PreviewFloat` 窗口（`PendingGpui`/`run_loop` 启动时创建并常驻）、独立消息通道（`install_pane_gpui_sender`/`send_pane`）与独立代际（`PANE_GEN` 与空格 `SPACE_GEN` 分离，`LoadKind::Space/Pane` 分别路由），空格预览的 `open()`/`disable()`/`disable_space_only()` 与 watcher 不再触碰窗格状态；窗格 watcher 与隐藏逻辑也只作用于窗格通道。
  - 窗格更新置顶时通过 `SPACE_PREVIEW_HWND` 把可见的空格浮窗重新抬到最上层，避免空格预览打开期间在资源管理器切换文件时窗格盖住空格浮窗；`install_click_subclass` 窗口槽位从 4 扩到 16，避免多浮窗场景下子类槽位被覆盖。
  - 验证：`cargo test -p clipx-app --bin clipx` 330 passed / 6 ignored（新增双通道/独立代际单测，覆盖空格预览打开/关闭不影响窗格通道、代际与 `PANE_CHILD`，只有窗格自身 `hide_pane` 才隐藏窗格窗口）；真机确认安装版侧边窗格预览正常、空格预览独立浮窗正常；两窗同屏共存由独立窗口/通道/代际与置顶恢复逻辑保证。
- **资源管理器预览窗格改用与空格预览/剪贴板预览同一个 GPUI 引擎渲染**：
  - 之前预览处理器虽然共用 `clipx-doc::load_file_preview` 解析，但展示层仍是 `clipx-preview-handler` 自绘 GDI（`FlowDoc`），同一份 `.xlsx` 在空格预览有正常宽表/横向滚动，在 Explorer 右侧窗格却挤成竖排，且文档选字/滚动/PDF 翻页体验与主预览不一致。现在预览处理器优先通过 `pane_bridge`（`WM_COPYDATA`，魔数 `0x434C5058`，负载 `SHOW\t<child>\t<owner>\t<path>` / `HIDE\t<child>`）通知主进程隐藏桥窗口 `ClipxExplorerPaneBridge`（`explorer_pane.rs`，`WS_EX_TOOLWINDOW|WS_EX_NOACTIVATE`，`ChangeWindowMessageFilterEx` 放行低完整性 prevhost 消息），主进程调用 `space_preview::open_pane` 复用同一加载链路与 `PreviewFloat`（`xdoc-gpui`），以不透明置顶浮窗精确覆盖 Explorer 预览窗格子窗口；`space_preview` 每 25ms 跟踪子窗口矩形/DPI/可见性与所属 Explorer 前台状态，切到其它应用或资源管理器最小化时自动隐藏、切回自动恢复。
  - `PreviewFloat` 新增窗格模式（`pane_mode` / `pane_child` / `pane_owner`）：按 `PaneDock` 物理像素矩形与 `GetDpiForWindow` 缩放贴齐，强制不透明无亚克力、`HWND_TOPMOST` 不抢焦点，标题栏显示「资源管理器预览」并隐藏 `Esc 关闭`；窗格模式采用贴合 Windows 原生窗格的直角、无边框、无高光、无系统阴影样式（`DWMWA_WINDOW_CORNER_PREFERENCE=DONOTROUND` + `DWMWA_NCRENDERING_POLICY=DISABLED`，内容区边到边铺满），退出窗格后恢复系统圆角与默认非客户区策略，不影响空格预览/主弹窗。大 xlsx/pptx 在窗格模式下同样走首屏秒开 + 后台补全原位替换。保留 `ACTIVE_PANE` 会话：空格预览或主弹窗临时接管浮窗后，关闭时通过 `resume_pane_if_any` 恢复右侧窗格预览；处理器的 `HIDE`/卸载只清理匹配子窗口，避免误伤新窗格。
  - 处理器在桥不可用（主进程未运行、隐藏桥未就绪）时回退原 GDI 渲染兜底；新增 `pane_bridge` 负载单测，`clipx-preview-handler` 7 passed。`xdoc-gpui` 修复表格空行在已加载范围内仍显示「…（未加载行）」占位的问题，只对超出已加载行数且小于总行数的行显示占位。
  - 真机验证：资源管理器右侧预览 `.xlsx`（宽表/空白行正常/标题栏大小）、`.md`（富渲染）、`.docx`、`.pdf`（页码与页面渲染）、`.pptx`、`.csv` 均与空格预览画面一致；切换前台应用时窗格浮窗自动隐藏，切回资源管理器自动恢复。
- **预览加载层统一收敛到 `clipx-doc`（三端真正复用同一套）**：
  - 新增 `clipx_doc::load_file_preview(path, max_image_width)`：统一判图（`clipx_core::path_looks_like_image`，扩展名 + 文件头魔数）、图片解码（Windows WIC 从路径边解边缩，失败回退 `image` crate）与非图片 `preview_rich` 分派；`clipx_doc::SUPPORTED_EXTS` 成为插件注册、冲突检测、预览处理器与主面板的唯一格式矩阵，删除两份重复副本。
  - 主面板剪贴板预览（`load_files_preview_at`）、资源管理器空格预览（`load_space_file_preview`）、资源管理器预览窗格（`clipx_preview_handler`）全部改走 `load_file_preview`；WIC 模块从 `clipx-app/src/wic.rs` 迁到 `clipx-doc/src/wic.rs`。预览处理器不再自维护图片解码/大小上限/扩展名判断，只保留 `RichDoc → GDI FlowDoc` 渲染适配（`load_preview_content`），行为与主面板/空格预览一致。
  - 测试：`cargo test -p clipx-doc` 23 passed（含 WIC、图片限制与共享分派）；`cargo test -p clipx-preview-handler` 6 passed（新增图片经共享加载器的回归）；`cargo test -p clipx-app --bin clipx` 328 passed / 6 ignored（原 3 个 WIC 测试随模块迁入 `clipx-doc`）。
- **资源管理器预览窗格：修复 Office/WPS 类型无预览与 docx 解析失败**：
  - **ProgID 级预览器覆盖**：Explorer 对 `.docx/.xlsx/.xls/.csv/.pptx/.ppt/.rtf` 等 WPS/Office 关联类型会优先使用默认 ProgID（或 UserChoice）下 `ShellEx\{8895…}` 的预览处理器，仅注册扩展名映射会被绕过，表现为右侧空白或「没有预览。」。`register()` 现在解析每个支持扩展名的默认 ProgID 与 UserChoice，发现 ProgID 已有第三方预览处理器时写入 HKCU ProgID 覆盖，并把原 HKCU 值/是否存在备份到 `CLIPX\ClipxBackup`；`unregister()` 与 clipx-app 的纯 Rust 兜底同步恢复/删除，删除临时新建的空键。冲突摘要也支持在扩展名映射缺失时回落到 ProgID 探测。
  - **移除 `IInitializeWithStream`，改为仅 `IInitializeWithFile`**：`prevhost.exe` 低完整性进程无法写入临时目录，原流初始化路径把 Office Zip 写临时文件再解析会失败并显示「不支持的二进制格式」。处理器只暴露 `IInitializeWithFile` 后由 `prevhost` 传入真实文件路径，docx/xlsx/pptx 与主面板走同一套 `clipx-doc` 路径解析，也不再需要流缓冲与临时文件清理代码。
  - **预览窗格表格可读性**：表格预览按 56px 最小可读列宽限制显示列数，并按单元格内容长度（CJK 记双宽）分配剩余列宽，修复窄预览窗下几十列被等分挤压成竖排文字的问题。
  - **验证**：`cargo test -p clipx-preview-handler` 5 passed；`cargo test -p clipx-app --bin clipx` 331 passed / 6 ignored；真机 Explorer 新窗口逐格式验证 `.md/.docx/.xlsx/.csv/.pptx/.pdf/.png` 均正常渲染，反注册后 WPS ProgID 与各扩展名原处理器映射逐项恢复、临时覆盖键被清理。
- **资源管理器预览双插件：真机问题修复与空格预览体验打磨**：
  - **预览窗格改用代理宿主**：预览处理器 CLSID 注册补充 `AppID={6d2b5079-2f0b-48dd-ab7f-97cec514d30b}`（Windows 预览处理器代理宿主 `prevhost.exe`）与 `DisplayName`。此前缺少 AppID 会导致 `clipx_preview_handler.dll` 直接加载进 `explorer.exe`：预览窗格不显示，选中文档时同步解析/渲染还会卡住资源管理器 UI 线程（表现为热键、文件搜索间歇全部失灵）。真机验证选中 Markdown 后 `prevhost.exe` 已加载 `clipx_preview_handler.dll`，资源管理器右侧预览窗格正常绘制。
  - **空格预览窗口自适应尺寸并精简 UI**：移除固定 62%×78% 尺寸，改为按内容计算理想窗口大小——图片按长宽比（最长边约 720 逻辑像素）、文本按最长行与行数、docx/md 按正文估算、PDF/PPTX/XLSX 按类型给舒适尺寸；加载完成后再按最终内容收一次尺寸，围绕资源管理器居中并钳制在工作区与目标窗口内。空格模式标题栏压缩为 34px 单行（文件名 + 类型/大小 + `Esc 关闭`），不画底栏与复制/拖宽控件。
  - **空格预览后按键与文件搜索失灵修复**：`rung_hidden_space_preview` 不再在预览未打开时吞掉 Space 自动重复（此前只要插件开启，任何应用长按空格都会失效）；`SPACE_VK_DOWN_MS` 对超过 1.2s 未更新的陈旧按下位自动失效，避免钩子瞬时重装漏 keyup 后 Space 卡死。关闭预览或按其它键时，若前台误落在本进程窗口，先把前台还给原资源管理器窗口再发关闭事件，并用最近关闭的目标窗口为紧随其后的首颗字符兜底启动快速查找；`VaultHotkey` / `FileJumpHotkey` 处理前先收起空格预览，避免两层叠加或状态残留。新增 `held_space_repeat_without_preview_is_not_swallowed` 回归测试。
  - **验证**：`cargo test -p clipx-preview-handler` 4 passed；`cargo test -p clipx-app --bin clipx` 331 passed / 6 ignored。
- **资源管理器预览双插件（设置 → 插件）**：
  - **预览窗格（`IPreviewHandler`）**：新增 `clipx-preview-handler` crate（`clipx_preview_handler.dll`），实现 `IPreviewHandler` / `IInitializeWithFile` / `IInitializeWithStream` / `IObjectWithSite` / `IOleWindow` / `IPreviewHandlerVisuals` 与 `IClassFactory`，GDI 双缓冲子窗支持图片、PDF 按页懒渲染、富文档（docx/xlsx/pptx/md/文本）滚动与后台加载。设置里开启时写入 HKCU CLSID/`PreviewHandlers` 并按扩展名备份原处理器后接管，关闭时按备份恢复；检测并展示当前仍占用各扩展名的预览器（如 Microsoft PDF、Office、PowerToys、WPS）。
  - **空格预览**：资源管理器文件列表裸 Space 弹出居中 GPUI 浮窗（复用 `PreviewFloat` 渲染与 `clipx-doc` 解析），Space/Esc 或失焦/切换窗口/进入编辑框自动关闭；Space 自动重复吞掉，关闭后按键继续正常路由。设置中可启停，并检测 PowerToys Peek、QuickLook、Seer 等冲突软件提醒（只提醒不自动禁用对方）；打包脚本与 release workflow 纳入 `clipx_preview_handler.dll`。
  - 两者共用设置/插件框架、支持格式矩阵、文档解析与 PDF 光栅、元数据与主题；渲染承载层分别为 Explorer 内 GDI 子窗和 GPUI 独立浮窗。
- **修复：Win 系统快捷键失效与 Alt 呼出穿透失焦**：
  - **Win+E/Win+I 等系统组合恢复**：替换 Win+V 走钩子接管时真实 `Win↓` 被吞，遇到非 V 键原先走 `ReplayDownThenPass`（立即放行物理键、独立线程稍后补发 `Win↓`）；物理 E/I 常先于补发的 `Win↓` 到达系统，被当成孤立按键，导致全部 Win 组合失效。现改为 `WinTake::SwallowAsChord`：吞掉该非 V 物理键，由串行 `clipx-win-inject` 线程一次 `SendInput` 合成完整有序 `Win↓ + 按键↓ + 按键↑ + Win↑`；Shift/Ctrl/Alt 仍原样放行（`Win+Shift+S` / `Win+Ctrl+D` 成立），`WIN_CONSUMED_KEYS` 成对吞掉物理 keyup（含 Win 先松、按键后松及自动重复去重）；单按 Win 仍补 `Win↓+Win↑`，Win+V 呼出/连点轮选语义不变。
  - **Alt 呼出不再穿透**：隐藏态钩子实际匹配并吞掉呼出组合（吞键后 `RegisterHotKey` 的 `WM_HOTKEY` 不会再到达），而 `Alt↓` 作为普通前缀早已放行给宿主；旧逻辑 `chord_cleanup_should_fire` 却因 `CLIP_HOTKEY_REGISTERED` 为真跳过 `Alt↑` 断链，宿主收到孤立 `Alt↓/Alt↑` 触发菜单并丢焦点。现移除该跳过条件，并在 `rung_hidden_hotkey` 匹配主呼出热键时当场武装断链（不再赌逻辑线程先跑完 show），真实 `Alt↑` 一律吞掉并补发 `Ctrl↓ Ctrl↑ Alt↑`。
  - **验证**：`cargo test -p clipx-app --bin clipx` → 327 passed / 6 ignored，新增 `win_plus_other_key_swallows_as_full_chord` 与注册标记回归断言；隔离 debug 实例复现真实配置（`register ok Clip Alt+\``、`register FAIL WinV` 走钩子）：模拟物理键 `Win+E` 新开资源管理器、`Win+I` 打开设置、`Win+V` 正常呼出，`Alt+\`` 日志出现 `chord cleanup vk=0xA4 seq=ctrlD/ctrlU/up`，Notepad3 目标窗口 `GetGUIThreadInfo` 的 flags/menu/focus 及前台 HWND 前后完全一致。
- **大 PPTX 首屏秒开 + 虚拟滚动 + 多文件切换条样式修复**：
  - `xdoc-model::pptx` 新增 `FAST_PREVIEW_SLIDES = 3`、`parse_fast(path, max_slides)`（内部 `parse_with_limit`）与 `parse_deck_any_fast`；`Deck` 新增 `total_slides`（整份页数）与 `truncated`（是否仅快速首屏），快速模式只解析前几页并跳过全量 notesSlide 扫描（前几页备注仍经关系挂到卡片下）；新增 `pptx_visible_slide_indices` / `pptx_visible_slide_count` / `pptx_total_slide_count`。30 MB、93 页真实 PPTX 基准：debug 完整解析 893 ms → 首屏 68.8 ms（约 13×）。
  - `clipx-doc` 的 pptx 预览改走快速解析，信息栏显示「共 N 页（快速预览中…）」；新增 `pptx_full_preview` 后台补全完整 `Deck`。`clipx-app` 把 xlsx 后台补全队列泛化为 `FullPreviewReq` / `full_preview_worker`，新增独立 `clipx-pptx-full` 线程，完整 Deck 沿用同 gen/file_idx 回传，过期结果由现有 `PreviewReady` 校验丢弃。
  - `xdoc-gpui` 重构 `render_pptx_deck` 并新增单页入口 `render_pptx_slide`（按可见页计算 `para_idx`/`text_cursor`，文本 id 以页号高位移保证虚拟滚动回收后选区顺序稳定）；`PreviewFloat` 的 pptx 预览改为 `gpui_kit::list` 虚拟滚动，右侧沿用 10px 细滚动条，首屏未解析页显示等宽高比占位卡片「第 N 页 / 正在后台加载…」，完整 Deck 到达后原位替换并保持当前滚动位置。
  - 多文件切换条 `preview_file_strip` 文件名改为单行 `text_ellipsis` 省略（去掉按字符数硬截断），页码行单行固定行高不再被挤占；可见 chip 较少时按剩余横向空间动态加宽（上限 168px），三文件场景可显示更多文件名且无折行/叠字。新增 `file_strip_visible_chip_w` 断言与 `parse_fast_limits_slides_and_reports_truncation` 回归测试；验证：`xdoc-model` 77 passed、`xdoc-gpui` 8 passed、`clipx-app` 327 passed / 6 ignored；隔离 debug 实例真机截图确认多文件切换条与 93 页 PPTX 虚拟滚动（滚至第 5/6 页正常渲染）。
- **PPT 幻灯片版式预览（`.pptx` / ODP）**：`xdoc-gpui` 新增 `render_pptx_deck(deck, hits, theme, width, images)`，按预览宽度等比缩放幻灯片卡片，消费 `Slide.layout/objects` 绝对坐标模型：渲染 layout/master 背景装饰、矩形/圆角/椭圆/直线形状、图片（裁切/90°旋转/翻转，`ImageProvider::image_box` 默认回退 `image`）、表格（colspan/列宽权重/文字可选）、组合（子坐标递归缩放）、占位符与文本（锚点/inset/autofit/run 样式/段落对齐/段前距/行距，`SelectableStyledText` 可拖选复制）；每页上方标「第 N 页 / 共 M 页」，备注改为卡片下方独立浅底块（不再覆盖幻灯片），字号按幻灯片 pt × 同一缩放比例计算（修正多乘 4/3 导致标题换行叠字的问题）；无 layout 的传统 `.ppt` 保留文字流回退。`xdoc-model` 解析 notesSlide 时跳过 `hdr/dt/ftr/sldNum/sldImg` 等模板占位符，过滤「1.7.2013」「‹#›」类脏数据；新增 `notes_skip_date_footer_and_slide_number_placeholders` 回归测试。`PreviewFloat` 的 `DocImageCache` 接入 crop/rot/flip 解码缓存，EMF/WMF 暂显示占位提示。验证：`xdoc-model` 76 passed、`xdoc-gpui` 8 passed、`clipx-app` 327 passed / 6 ignored；隔离 debug 实例用真实 11 页 PPTX 截图确认封面/标题页/备注与图片渲染正常。
- **xlsx 单元格浮层正文可拖选**：单击单元格高亮的完整内容浮层正文由 `StyledText` 改为 `SelectableStyledText`（独立元素 id 与高段位 `document_order`，避免与底层网格同坐标单元格冲突，保留搜索命中黄色高亮）；在浮层内拖选/双击会实时高亮并同步顶栏「复制选区」；`PreviewFloat` 每帧缓存窗口选区文本并同步 `keyboard_hook` 预览选区缓存，`copy_doc_text` 在鼠标按下清空窗口选区后回退到上一帧快照，修复浮层带 `.occlude()` 时「复制选区」按钮与 `Ctrl+C` 均失效的问题（普通单元格与浮层正文均可正确复制选中文字）。

- **大 xlsx 预览补齐整表**：`parse_fast` 仍只解析首屏 1200 行保证秒开，首屏落地后 `clipx-xlsx-full` 后台线程调用 `clipx_doc::xlsx_full_preview`（`parse_full`）并推送同 gen 的 `PreviewReady`；`xdoc-gpui` 新增 `render_sheet_progressive`，滚动条按 `total_rows` 展开、首屏未加载行显示「…（未加载行）」占位，整表就绪后同一滚动位置直接替换为真实数据（`02_学生作答数据.xlsx` 可滚到第 45987 行）；CSV/TSV 因 `total_rows` 含表头仍保持原行数。
- **大 xlsx 首屏秒开 / 拖选实时刷新 / 文件大小徽标**：`parse_fast` 读满 1200 行即停并改用字节级尾扫统计总行数与尾部合并区（release 基准 1.24s → 0.175s）；`SelectableStyledText` 自持选区刷新订阅，拖选实时高亮；预览底栏新增 `大小 X` 徽标，多文件切换跟随当前文件。

## v0.10.47 — 2026-12-21

预览体验三合一：文件条目内图片逐文件自动 OCR、多文件条目逐文件切换与富预览、全套文档预览文字可选中复制。

- **文件图片自动 OCR（schema v13）**：
  - `clipx-store` 新增 `file_ocr(entry_id, path, state, text, boxes, updated_ms)` 表与索引（单条 Files 条目内多张图各自独立 OCR 状态/文本/行框），迁移 v12→v13 自动为历史文件条目的图片插入待处理行；OCR 结果按 `file_paths_json` 顺序聚合写入 `payloads.ocr_text` 并重建 `pinyin_blob`，文件条目因此可被图片内文字搜索命中（`get_ocr_text` 区分图片原图 OCR 与文件聚合 OCR）。
  - `clipx-ocr` 队列任务扩展为 `OcrJob::Entry` / `OcrJob::FileImage`，新增 `enqueue_file_image(s)`；worker 直接读磁盘图片（0 < size ≤ 96 MB），空结果存 `[]` 作为完成标记，队列满/缺失/失败降级不阻塞。
  - 新采集与启动回填的 Files 条目图片自动入队；`PreviewFloat` 文件图片预览读取该文件独立的 `file_ocr` 行，显示 OCR 文本与图上选词/框选复制，与单图条目体验一致。
- **多文件条目逐文件预览**：
  - `PreviewData` / `PopupFrame` / `UiBundle` 增加 `preview_file_paths`、`preview_gallery`、`preview_file_idx`；`dispatch_preview_load_at` / `preview_show_file_index` / `preview_step_image` 在条目内文件间切换，图像按需加载缩略图，文档/PDF/纯文本各自重新走对应富预览。
  - `PreviewFloat` 底部新增自适应缩略图切换条（`<` / `>` 与缩略图点击，`PreviewStepImage(-1/1)` / `PreviewSelectImage(i)`），`Left/Right`、`PgUp/PgDn` 在预览打开时逐文件切换；`content_width` 为多文件预留切换条高度，顶栏显示当前 `i / n`；切换时重置滚动、工作表选中/缓存、PDF 页码与文本选区。
  - 支持同一 Files 条目混合类型（图片 + 文档 + PDF 等）逐个预览；文档/图片/OCR/PDF 原有单文件路径保持不变。
- **文档预览文字可选中与复制**：
  - `xdoc-gpui` 新增 `SelectableStyledText`（`selectable.rs`，基于 `gpui_kit::base::TextSelection` 注册可跨块阅读序的文本片段），`lib.rs` 导出；docx 段落/表格/列表、Markdown 段落/标题/列表/引用/代码、pptx 段落、xlsx 单元格全部接入窗口选区。
  - xlsx 单元格修复两处选区缺陷：去掉 `overflow_hidden` 避免 `content_mask` 被缩成 22px 小格导致拖选自动纵向滚动；新增 `fit_sheet_cell_text`（`SHEET_FONT_PX=12.0`，ASCII ≈0.62em、非 ASCII =1em）在渲染前预截断并加 `…`，让选区分片与可见文本一致（不再出现截断后选区高亮丢失/复制错位）；格浮层加 `.occlude()` 防止点击/拖选穿透到单元格，关闭按钮可正常关闭，拖选后不弹格浮层。
  - PDF 文本层：`xdoc-model::pdf` 新增 `PdfTextWord` / `PdfTextLine` 与 `PdfDocument::extract_text_lines(page)`（基于 hayro 文本绘制回调收集字形框，按页宽高归一化、行内按阅读序合并），`xdoc-gpui`/clipx 复用 OCR 现有的图上文字交互；PDF 页支持拖选、双击选词、框选按阅读序高亮，顶栏「复制选区」与 `Ctrl+C` 走同一选区文本。
  - 统一顶栏按钮：任意文档/纯文本/代码在存在窗口选区时显示「复制选区」，PDF 选区同样显示「复制选区」；`copy_doc_text` 优先 PDF 选区、否则 `TextSelection::selected_text`，经 `PreviewDocCopied` → `copy_text_and_record` 写入剪贴板并记录历史；`keyboard_hook` 新增 `set_preview_text_selection` / `preview_text_selection` / `clear_preview_text_selection`，预览打开且有选区时全局钩子吞 `Ctrl+C` 复制选区并入库；预览关闭/切换文档/翻页/切表时清除选区。
- **验证**：新增 `fit_sheet_cell_text` 4 项单测、`file_image_ocr_roundtrip_and_aggregate_search`、`pdf_text_layer_reuses_ocr_selection`、`extracts_text_lines_with_normalized_boxes` 等；全量 `cargo test --workspace --locked` 通过（`clipx-app` 325 passed / 6 ignored、`xdoc-model` 73 passed、`xdoc-gpui` 8 passed、`clipx-store` 47 passed）。debug 真机验证：多图 Files 条目缩略条切换、图片文件 OCR 选词、docx/md/xlsx/pptx/PDF 选区高亮、xlsx B2 内拖选高亮且不自动滚动、格浮层 × 关闭不再穿透、选区后按钮变「复制选区」。
- **文档与版本同步**：版本号升至 0.10.47（Cargo.toml / Cargo.lock / scripts/clipx.iss / release.yml 默认值）；更新 README、CLAUDE、PRD、ARCHITECTURE（schema v13 / 文件图片 OCR / 选区架构）、INTERACTIONS（预览交互规格与验收用例）、VISUAL_SPEC、ROADMAP、CROSSPLATFORM 状态头与 `xdoc-model` / `xdoc-gpui` README（文本层与选区 API）。
- **FindX 同步**：`xdoc-model`（PDF 文本层）与 `xdoc-gpui`（`SelectableStyledText`、xlsx 预截断/选区、格浮层 occlude）同步到 FindX 仓库，FindX 预览壳接入新的 `render_sheet` 选区回调签名。

## v0.10.46 — 2026-12-21

跨平台 PDF 页面预览版：`xdoc-model` 的 `pdf` feature 从 pdfium 切换为纯 Rust `hayro`，`xdoc-gpui` 新增 PDF 单页组件，clipx 接通 PDF 原生页面预览与翻页，FindX 等其他调用方也可直接复用。

- **去 pdfium，改纯 Rust `hayro`**：`xdoc-model` 依赖由 `pdfium-render` 改为 `hayro = "=0.10.0"`（启用默认 `embed-fonts` / `embed-cmaps`），`pdf` feature = `["dep:hayro", "dep:image"]`；`xdoc-model` / `xdoc-gpui` 的 `rust-version` 由 1.75 升为 **1.92**（hayro MSRV）；`Cargo.lock` 移除 pdfium 相关依赖。Windows / macOS / Linux 共用同一份代码，不再需要随包分发原生 PDF 库。
- **`xdoc-model::pdf`（新增）**：`PdfDocument::load` / `from_bytes`（512 MB 上限、加密/结构损坏友好报错、`catch_unwind` 防第三方解析 panic）；`page_count` / `page_size_pt` / `render_page(idx, max_edge)` / `render_page_png`，输出非预乘 RGBA8 白底 `PdfPage`（含 `aspect_ratio` / `to_png`），限制单页像素防极端尺寸；顶层便捷函数 `render_page` / `render_first_page` / `page_count`；`PdfDocument` 为 `Send + Sync`，支持 worker 缓存后连续翻页。
- **PDF 字体回退**：内嵌字体直接解析；未嵌入的 CJK 标准字体（如 `STSong-Light`）按需加载系统字体（Windows 微软雅黑/黑体/宋体，macOS PingFang/华文黑体/宋体，Linux Noto CJK/WenQuanYi），结果 `OnceLock` 缓存，可用 `XDOC_PDF_FALLBACK_FONT=/path/font.ttc#0` 覆盖。
- **兼容旧接口**：`extract::pdf_page` / `pdf_first_page` 保留原签名并委托 `hayro`，解除 Windows 限定；新增 `xdoc-model` 示例 `examples/pdf_render.rs`（`cargo run -p xdoc-model --example pdf_render -- in.pdf out.png [page] [max_edge]`）供 FindX 等调用方验收。
- **`xdoc-gpui` PDF 组件**：默认 feature `pdf`（转发 `xdoc-model/pdf`）；新增 `pdf_page_image(&PdfPage)`（RGBA→BGRA 转 `RenderImage`）、`render_pdf_image(image, w, h, max_w, theme)`（白底纸张 + `border_soft` 细边 + 圆角 + 等比缩放）、`render_pdf_page` 便捷入口；坏数据返回占位而不 panic。
- **`clipx-doc` 原生 PDF 预览**：新增 `PdfPreview { doc, first_page }` 与 `RichDoc::Pdf`；`preview_pdf_rich` 在 worker 一次读入并解析、预热首页，同时保留 `pdf-extract` 文本摘录用于信息栏（`PDF · 名称 · N页 · 大小 · chars字` / `· 无文本层` / `· 无文本层，页面渲染仍可用`）；超过 64 MB 仍只显示信息卡，解析/光栅失败回退旧文本/元数据卡。
- **`clipx-app` `PreviewFloat` PDF UI**：解析出的 `Arc<PdfDocument>` 送到 UI，首页直接转图不占 UI 线程；其余页按需 `render_page` 并缓存单页 `RenderImage`（含错误缓存避免逐帧重试）；多页顶部显示 `‹ 上一页` / `第 N / M 页` / `下一页 ›`，内容区独立纵向滚动，支持长页浏览；渲染失败显示原因 + 重试按钮；切换文件或文档对象变化时重置页码/缓存/滚动。
- **验证**：`xdoc-model` 72 passed、`xdoc-gpui` 4 passed、`clipx-doc` 17 passed、`clipx-app` 323 passed / 6 ignored；新增真实中文两页 PDF（`testdocs/pdf_demo.pdf`）与未嵌入 CJK 字体样本（`testdocs/fallback_cjk.pdf`）验证 hayro 光栅、系统字体回退；debug 实机验证 PDF 预览页、翻页按钮与第 2 页渲染正常。
- **文档与版本同步**：版本号升至 0.10.46（Cargo.toml / Cargo.lock / scripts/clipx.iss / release.yml 默认值）；更新 README、CLAUDE、PRD、ARCHITECTURE、CROSSPLATFORM、ROADMAP、VISUAL_SPEC、各 docs 状态头与 `xdoc-model` / `xdoc-gpui` README（PDF 支持矩阵、feature 依赖、API 与字体回退说明）。

## v0.10.45 — 2026-12-21

富文档原生预览版：把 FindX 已抽出的文档预览库迁入 clipx，文件条目预览由纯文本摘录升级为 GPUI 原生渲染。

- **迁入 FindX 独立库**：新增 workspace crate `xdoc-model`（文档解析/版式模型，无 UI 依赖；启用 `docx/xlsx/pptx/markdown/csv/odf/msg/text/pinyin`，**不启用 `pdf`**，不打包 pdfium）、`xdoc-gpui`（GPUI 文档渲染组件，主题与图片解码由宿主注入）与 `findx2-pinyin`（`xdoc-model` 拼音依赖）。根 `Cargo.toml` 纳入 workspace，`clipx-doc` / `clipx-app` 接入。
- **`clipx-doc` 结构化预览**：新增 `RichDoc`（`Docx` / `Markdown` / `Pptx` / `Xlsx`）与 `preview_rich`：
  - docx/doc/odt/ott/msg → `xdoc_model::parse_docx_any`；xlsx/xlsm 走 `parse_fast`；xls/ods/ots/csv/tsv → `parse_sheet_any`；pptx/ppt/odp/otp → `parse_deck_any`；md/markdown/mdown → `text::decode_bytes` + `markdown::parse`；rtf → `extract::load_text`；pdf 保留 `pdf-extract` 文本摘录。
  - 解析上限 64 MB（Markdown 16 MB），超限/失败降级元数据卡，永不 panic；富文档的 `view.text` 仅保留头部 16,384 字符，避免超大文档在预览帧中重复拷贝整篇正文。
- **逻辑层接通**：`AppEvt::PreviewReady` / `PreviewData` / `PopupFrame` / `UiBundle` 增加 `doc` 与 `doc_path` 字段，worker 解析出的模型随帧送到 UI；新增 `ImageData::from_rgba` 供文档内嵌图片解码栅格化；图片/占位/纯文本预览分支补齐空字段。
- **`gpui_popup::PreviewFloat` 富文档渲染**：
  - 统一由 `render_rich_body` 按模型分派：docx/markdown 使用 `gpui_kit::list` **按块虚拟滚动**（`ListState` + 右侧 10px 细滚动条 + 首次布局后统一高度提示修复滚动条比例）；pptx 按页渲染标题/正文/备注流；xlsx 使用 `render_sheet` 虚拟网格（外层固定高度、横向滚动、格选中、弹层关闭回调；当前工作表按需建单表视图缓存，避免每次渲染克隆整个工作簿），多工作表渲染横向标签条并可点击切换（切换清选中、重置滚动与单表缓存）。
  - 新增 `DocImageCache`（`Rc<RefCell<HashMap<u64, Option<Arc<RenderImage>>>>>`，实现 `ImageProvider`）：按图片 key 按需解码、缓存成功/失败，最大边 1600px 降采样；`doc_theme` 把 `Pal` 映射到 `DocTheme` 10 个配色字段，跟随亮/暗主题。
  - 富文档预览默认宽 520（可手动调整，范围钳制在既有预览宽度内）；`doc_path` 变化时重置滚动、虚拟列表、工作表序号/选中/滚动句柄与图片缓存，并清除手动宽度让新文档自适应；富文档分支屏蔽图片缩放/链接/纯文本/代码预览叠加，滚动事件不拦截文档自身滚动。
  - 保留文本/图片/OCR/链接/纯文本/元数据卡等原有预览路径。
- **Markdown 嵌套列表修复（随迁入库同步）**：`xdoc-model::markdown::parse` 不再在嵌套列表开始时冲刷父项文本，而是把子列表项以压平缩进前缀并入父列表项序列，保持文档顺序与父列表编号连续；`xdoc-gpui` 列表渲染按缩进深度绘制子项且不占用父编号；新增 `nested_ordered_list_keeps_order` 单测（修复前嵌套列表会被拆成乱序块并导致编号错位）。
- **视觉自检入口**：`main.rs` 新增隐藏参数 `--preview-demo`（与 `--uitest --shell-demo --no-instance-lock` 联用）：首启自检线程呼出主面板后自动发 `PreviewToggle` 打开预览浮层，用于富文档渲染回归截图。
- **验证**：`clipx-doc` 16 passed；`xdoc-model` 70 passed；`clipx-app` 322 passed / 6 ignored；debug 实机验证 docx（标题/段落/表格/内嵌图片区/虚拟滚动滚动条）、xlsx（多表标签/列标/行号/网格）、pptx（多页标题/正文/备注）、markdown（标题/引用/列表/嵌套有序列表/表格/代码块）均正常渲染。
- **文档与版本同步**：版本号升至 0.10.45（Cargo.toml / Cargo.lock / scripts/clipx.iss / release.yml 默认值）；更新 README、CLAUDE、PRD、ARCHITECTURE、CROSSPLATFORM、ROADMAP 与各 docs 状态头，补充 `xdoc-model`/`xdoc-gpui`/`findx2-pinyin` 说明与富文档预览约束。

## v0.10.44 — 2026-12-21

macOS 核心支持 + 文档与工程同步版：

- **macOS 核心支持**：新增 AppKit/GPUI 无焦点浮层与菜单栏状态项（`mac_win.rs`）、会话级主动 `CGEventTap` 键盘与 listen-only 鼠标（`keyboard_hook_mac.rs` / `mouse_hook_mac.rs`，Cmd 未命中映射 Ctrl 重路由、修饰键只记账放行）、AX 公共层（`mac_ax.rs`：`AXBoundsForRange` 行内光标、`AXSecureTextField` 密码框、`AXValue` 直填、Finder 目录）、文件对话框跳转（`mac_filejump.rs`，`Cmd+Shift+G`）、Cmd+V 粘贴（`paste.rs`）、Touch ID/登录密码快速解锁与登录钥匙串会话（`hello.rs`）、Vision OCR（`clipx-ocr/src/vision.rs`，行/词框）、Spotlight 检索（`clipx-everything/src/spotlight.rs`）、登录项自启与 `clipx-monitor` macOS 后端；CI 新增 macOS 构建与 `scripts/build_macos.sh` ad-hoc 签名 dmg 发布。
- **重写项目文档**：README 全面重写为当前 **Rust + GPUI** 实现（12 crate、schema v12、分页/FTS、TSF 定位栈、队列 HUD、行内补全、OCR、密码库、macOS 核心支持等），老版 WPF ClipboardX 迁移仅保留一句历史导入说明。
- **同步 docs/**：重写 `PRD.md`、`ARCHITECTURE.md`（v2.1，含 macOS 架构）、`INTERACTIONS.md`、`VISUAL_SPEC.md`、`ROADMAP.md`、`CROSSPLATFORM.md`（v2.1，含 macOS 现状矩阵与对位实现）、`PAGINATION_FTS_PLAN.md`（标记完成）、`runtime-design.md`、`migration-research.md`（归档精简）；更新 `KEYMAP.md` 并补充鼠标路由与 macOS 键位差异；研究底稿统一加归档说明。
- **重写 CLAUDE.md**：改为当前 GPUI 架构、构建/发布/测试规约与输入定位/队列/剪贴板/密码库陷阱，新增 macOS 平台陷阱，移除过时的 Slint 软件渲染器开发指南与 WPF 规格书表述。
- **代码同步**：版本号升至 0.10.44（Cargo.toml / Cargo.lock / iss / release.yml）；设置「关于」页软件描述由 Slint 更新为 GPUI；清理部分过时注释。
- **Linux 构建修复**：`clipx-app` 的 `inline_fg/inline_ax/inline_ay/inline_resolved_at` 字段改为全平台可用（此前仅 Windows/macOS 编译，Linux 上 `queue_hud_sync` 引用失败）。

## v0.10.43 — 2026-12-18

- **浮窗跟随平滑动画（可配置，默认开）**：行内补全卡片与队列 HUD 在插入点/选区变化时不再瞬移，改为约 150ms 三次缓出（60fps）从当前位置平滑滑到新目标；中途目标连续变化从当前插值位置接续，避免回跳。设置新增 `follow_anim_enabled`（设置页「浮窗跟随平滑动画」/ `followanim` 开关），关闭后恢复直接跳位。HUD 与卡片落位增加目标去重，避免重复 `SetWindowPos`。
- **只读场景选区锚点**：在无法输入光标的应用/网页里用鼠标拖选文字或双击选词后 `Ctrl+C` 复制（文本类剪贴板），队列 HUD 以选区收笔点为锚点展示并跟随到下一次选区复制；之后点击别处、切换前台窗口、开始打字或闲置 2 分钟后自动失效。选区判断在全局鼠标钩子中记录拖选/双击手势（≥4px 拖动），剪贴板文本更新时确认，避免拖拽窗口/滚动条产生幽灵 HUD。

## v0.10.42 — 2026-12-18

全局队列切换热键（Alt+/）实时显示队列 HUD：

- `queue_hud::should_show` 不再要求队列非空：只要模式为 FIFO/LIFO、HUD 开启且主弹窗隐藏，按 Alt+/ 切到队列模式即刻显示 `F 0` / `L 0` 胶囊并随入队数量实时更新；切回 Off 或打开主弹窗时隐藏。
- 行内补全卡片继续贴在 HUD 右侧（HUD 原地固定），队列为空时也能与 F0/L0 胶囊并排显示。

## v0.10.41 — 2026-12-17

修复 v0.10.40 行内补全卡片错位/消失：

- **根因**：`inline_rect_beside_hud` 把 `queue_hud_rect` 返回的 `(x, y, w, h)` 当成 `(left, top, right, bottom)` 边坐标使用，宽高被当成右/下边界，卡片被钳到工作区左边缘并跳到错误高度。
- **修复**：先按 `(x, y, w, h)` 换算 `(hl, ht, hr, hb)` 再做 HUD 右侧贴靠与居中；HUD 位置与 v0.10.40 一致保持固定。

## v0.10.40 — 2026-12-17

队列 HUD 位置固定，行内补全卡片从 HUD 右侧出现，消除两者交界处的横跳闪烁：

- **根因**：v0.10.39 把队列 HUD 贴到行内卡片左侧；仅有 HUD 时 HUD 锚定在光标右侧，卡片一出现 HUD 被挤到卡片左侧（整体居中），卡片消失又回原位，形成明显左移/闪烁。
- **修复**：HUD 始终按独立锚点 `queue_hud_rect` 落位，不再读取行内卡片矩形；`InlineFrame` 携带 `beside_hud`（逻辑层用与 HUD 相同的锚点和 `queue_hud_rect` 算出的独立落位矩形，含输入法避让），`gpui_inline` 把补全卡片贴到 HUD **右侧、上下居中**（右侧放不下才翻左侧并钳进工作区）。卡片显示期间 HUD 锚点同步行内锚点；移除 HUD 对 `INLINE_RECT` 的反向依赖。
- **验证**：更新 `beside_hud_x_prefers_right_and_flips_left_when_no_room` 单测；全量 `cargo test -p clipx-app --bin clipx` 311 passed / 0 failed / 6 ignored。

## v0.10.39 — 2026-12-17

队列 HUD 与行内补全位置互换，并修复 Edge 等 Chromium 宿主里队列 HUD 出现慢/不跟手：

- **位置互换**：行内补全卡片可见时，队列 HUD 由贴卡片右侧改为贴**左侧**上下居中（左侧放不下才翻到右侧并钳进工作区）。
- **根因（Edge 慢）**：`queue_hud_sync` 每次按键都会重新走通用锚点探测链（Chromium 单次 UIA 约 60~450ms），而探测成功后若队列/坐标未变（sig 相同）不会刷新 `queue_hud_resolved_at`，导致后续每个按键再次探测；连续打字时逻辑线程被 TextActivity 事件积压，HUD 更新/出现慢好几秒。行内卡片消失后还可能复用卡片出现前的独立旧锚点。
- **修复**：独立锚点探测成功后无论 sig 是否变化都刷新复用时刻；复用窗口收紧为 250ms（`QUEUE_HUD_ANCHOR_TTL_MS`），连续打字期间不再每键探测 UIA；行内卡片显示期间清空独立锚点新鲜度，卡片消失后重新探测；周期跟随同样按 250ms 节流。
- **验证**：新增 `beside_x_prefers_left_and_flips_right_when_no_room` 单测；全量 `cargo test -p clipx-app --bin clipx` 311 passed / 0 failed / 6 ignored。

## v0.10.38 — 2026-12-17

队列 HUD 在输入法候选窗出现时与行内补全卡片走同一套避让规则：

- **根因**：没有行内补全卡片时单独显示的队列胶囊走 `queue_hud_rect` 基础落位，只有贴边翻转/工作区夹取，没有输入法候选窗避让；行内卡片可见时 HUD 贴着已避让的卡片所以正常。另外逻辑层在队列 sig / 锚点未变化时不再推帧，候选窗弹出或收起而光标未动时 HUD 不会重新计算落位。
- **修复**：抽出共享 `obstruction_avoid_step`，`inline_preview_rect` 与 `queue_hud_rect` 使用同一规则：优先抬到候选窗上方 6px，上方放不下则挪到右侧 8px（最多检查 2 层外来浮层）。`queue_hud_sync` / `queue_hud_follow` 在队列和锚点未变时补推帧触发重算；GPUI 侧 `QueueHudFloat` 缓存实际落位并去重，坐标未变不重复 `SetWindowPos`。
- **验证**：新增 `obstruction_avoid_lifts_hud_and_inline_same_rule` 单测；全量 `cargo test -p clipx-app --bin clipx` 310 passed / 0 failed / 6 ignored。

## v0.10.37 — 2026-12-17

修复企业微信「主屏正常、副屏完全跟不住」的 TSF 坐标口径问题：

- **根因**：企业微信（WXWork.exe）是 system-DPI-aware 进程（窗口/进程 awareness=1，`GetDpiForWindow` 返回系统 DPI 192），而 clipx 是 PerMonitorV2（物理像素）进程。主屏本身是 200% 时两者比例一致；窗口移到 100% 的副屏后，Windows 按系统 DPI 虚拟化企微坐标，TSF `GetTextExt` 返回的屏幕点变成物理像素的 2 倍（复查实测 `rect=(7196,1444)-(7233,1479)`，物理窗口仅 `(3170,107)-(4256,832)`），原 `normalize_tsf_point` 只在所在屏缩放 >1 时才除以缩放，副屏 scale=1 直接放弃换算，点被判到前台窗口外 → `miss(wework-tsf)`，主弹窗退回鼠标落点、行内补全/队列 HUD 隐藏。
- **修复**：`normalize_tsf_point` 改为按宿主窗口 DPI 与所在屏 DPI 的比值精确换算：物理坐标 = 宿主坐标 × (所在屏缩放 ÷ 宿主窗口 DPI 缩放)。per-monitor 宿主比值 1 不再做启发式缩放；system-aware / unaware 宿主自动换算（含 100%/150%/200% 混合副屏）；窗口跨多块不同缩放屏幕时按四边中点逐屏尝试并要求落进对应工作区。
- **验证**：副屏 100% 企业微信输入框聚焦 `popup -> (3617,739) branch=caret:tsf:inject`、`inline -> (3617,739) branch=inline:caret:tsf:inject`；主屏 200% 回归正常；新增 system-aware / per-monitor / unaware 多 DPI 组合单测。

## v0.10.36 — 2026-12-17

企业微信定位彻底改用 TSF 真光标，移除窗口几何/最近点击点估算方案：

- **企业微信主聊天窗**：删除 `wework_input_box`、`wework_text_anchor`、`wework_focused_text_anchor` 及 `wework:click-text` / `inline:caret:wework-geo` 等几何估算分支。主弹窗、行内补全与队列 HUD 统一读取注入的 32 位 TSF 信标（DLL 注入 + `ITfContextView::GetTextExt`）返回的真实插入点；输入框失焦/拿不到真光标时直接隐藏行内卡片与队列 HUD，不再出现无光标幽灵浮窗。
- **高 DPI 坐标归一化**：新增 `normalize_tsf_point`，TSF 物理像素坐标落在前台窗口逻辑框外时按所在屏 DPI 换算，避免 200% 缩放屏上浮窗偏移一倍。
- **后台预热**：新增 `foreground_beacon_warm` / `warm_foreground_beacon_async`，行内定位首帧异步预热 x86 信标（不阻塞逻辑线程、不触发 `GetTextExt`）。企业微信失焦/预热分支使用短退避，点进输入框或预热完成后下一拍即可恢复 HUD，不套用通用链的 2.5 秒退避。
- **诊断**：新增只读 `--anchor-probe`，一次打印主弹窗/行内最终锚点与落位分支。

## v0.10.35 — 2026-12-17

修复 v0.10.34 下微信/企业微信定位仍不可用的问题，恢复并加固原有专用路径：

- **微信**：恢复正常 UIA/TSF 真 caret 优先；恢复 `mmui::ChatInputField` 空输入框元素 BBox 兜底（`uia:field-box`）以及输入区几何兜底（框内点击跟 x、输入行 y 用标定值，框外点击不认）。行内补全与队列 HUD 不再在被 UIA 偶发 miss 时掉到点击 y。
- **企业微信主聊天窗**：恢复 `WeWorkWindow` 输入区几何快速路径（主弹窗直接即时定位，行内补全/队列 HUD 直接贴输入行，不再等 UIA 超时，也不会被 MSAA 假 caret 甩到窗口顶部）；以「最近左键落在估算输入框内」作为聚焦门控，点消息区/侧栏后打字不显示浮窗。
- 通用输入会话对微信/企业微信增加输入框点击校验，防止无光标位置出现幽灵 HUD。
- 恢复微信/企业微信输入区几何与空框 BBox 单元测试。

## v0.10.34 — 2026-12-17

修复 v0.10.33 的输入/浮窗回归：

- **主弹窗恢复同步 TSF 精确定位**：主弹窗链路重新调用 `caret_screen_point()`（宿主已热时数毫秒），不再因异步预热/冷缓存首次呼出丢失精确光标；DLL 注入 + TSF 查询方案继续保留。
- **打字期不再触发 TSF**：移除 `note_text_activity → warm_caret_for_text_input`，避免在微信、原生/Qt 宿主打字时后台注入并调用 `GetTextExt` 搅坏输入法或光标。
- **TextActivity 观察者只按虚拟键分类**：不在键盘钩子中调用 `ToUnicodeEx`，避免影响死键/输入法状态及增加钩子延迟。
- **队列 HUD/行内补全恢复真实插入点优先**：有真实 caret（UIA/IMM/GUI/MSAA 等通用链）时使用真实 caret 并跟随；拿不到时才退回最近左键落点 + 键盘文本输入会话。无 caret 宿主探测 miss 后 2.5s 退避，避免每 200ms 等满 UIA 超时。
- 桌面/任务栏（shell）不显示队列 HUD。

## v0.10.33 — 2026-12-17

- **重构：删除微信/企业微信按窗口百分比估算输入框的几何特判与 `WeWorkWindow` 白名单。** `wechat_input_box` / `wework_input_box` / `wework_text_anchor` / `wework_focused_text_anchor` / `wework_geometry_anchor_allowed` 以及 `wechat_field_caret_from_box`（微信 UIA 框估算首行）、`wework:box-text` / `inline:click-text` 等旧分支全部移除；`queue_hud::branch_is_caret` 的旧可信分支列表一并清理，不再靠窗口尺寸猜输入框、靠点击猜焦点，杜绝无光标位置的幽灵 HUD。

- **新增通用「文本输入会话」回退。** 键盘钩子上报可打印字符/退格/IME 组字键（`TextActivity`，不吞键、与行内补全开关无关）；逻辑层以「最近左键落点 + 同一前台窗口 + 正在输入」建立会话，行内补全与队列 HUD 在拿不到真实 caret 时统一用该落点，点别处、切窗或停止输入 120 秒即结束并收起 HUD。仍优先使用通用精确探测链（TSF/IMM/GUI/MSAA/UIA），Electron/微信等仍有真 caret 的应用不受影响。

- **性能：TSF 信标改为后台预热 + 热通道短查询。** 冷目标不再在逻辑线程同步等 600ms 注入/应答：先由后台线程按 pid 注入并查询共享内存，已有热通道时只做一次短测量（通常 5~10ms）；非 Chromium/Firefox 自绘宿主的 UIA 超时从 400ms 收到 60ms。实测企业微信原生窗口主弹窗回退从旧版 422ms 降到约 100ms（超时收紧后进一步降低），行内补全首帧不再等满 400ms；继续保留 DLL 注入宿主 + TSF `GetTextExt` 查询链路。

- **测试：** 新增文本输入会话有效性单测（同窗同点击/切窗/新点击/自家窗口/无点击/闲置超时）；`cargo test -p clipx-app --bin clipx` 304 passed / 0 failed / 6 ignored。

## v0.10.32 — 2026-12-17

- **修复：企业微信主聊天窗在没有输入焦点时仍在消息区显示队列 HUD。** v0.10.31 的 `WeWorkWindow` 快速路径只要窗口前台就无条件按几何锚点显示，焦点在消息列表/侧栏等无光标位置也会冒 HUD。现在只有鼠标钩子记录的最近左键落点确实位于输入框区域（同一窗口、30 分钟内、未再点别处）时才认可 `inline:click-text` 几何锚点；否则直接走不可信兜底，队列 HUD 立即隐藏，同时仍跳过 400ms UIA 探测链。

- **优化：企业微信主弹窗呼出不再等待 TSF 信标超时。** `WeWorkWindow` 主弹窗直接走几何锚点即时落位，避免输入框未聚焦时先等一轮 TSF 注入超时再回落。
## v0.10.31 — 2026-12-17

- **修复：企业微信主聊天窗里行内补全与队列浮窗出现慢、卡顿。** `WeWorkWindow` 是 Qt 自绘输入框，常规 imm/gui/msaa/uia 每次必 miss，旧链路每次锚点解析都要等满 400ms UIA 超时才落到几何兜底；队列 HUD 每 150ms 跟随又会重复跑这条链，逻辑线程被持续阻塞。现在主聊天窗的行内锚点直接走几何锚点；主弹窗先试 x86 TSF 信标，失败也直接几何兜底，不再陪跑整条超时链。

- **修复：企业微信聊天窗里队列 HUD 不单独显示，只能和行内补全卡片一起出现。** 输入框内点击产出的锚点分支是 `inline:click-text`，但 `queue_hud::branch_is_caret` 只认 `inline:box-text` / `inline:wechat-input-box`，把合法锚点当鼠标兜底隐藏；补全卡片出现后 `queue_hud_sync` 走 `right_of` 短路绕过了该检查，所以看起来只能跟补全一起出现。现将 `inline:click-text` 纳入可信分支，并补单测。
## v0.10.30 — 2026-12-17

- **修复：UIA 文本范围返回空/过短 SAFEARRAY 时读取越界导致 `clipx.exe` 0xc0000005 闪退。** `safe_array_first_rect()` 现在校验一维数组、元素大小与元素数量至少 4 个后再读取矩形；`text_range_first_rect_f64()` 统一释放 `SAFEARRAY`，三处调用全部走安全 helper，并补单测覆盖空数组与短数组。

- **修复：FIFO 队列自动复制入队后，首次粘贴出来的不是队首而是刚复制的最新项。** 根因是 Ctrl+C 后系统剪贴板已经是 latest，FIFO 尾入队不改变队首，旧逻辑误以为剪贴板仍是队首而跳过预写。现在入队后比对下一口队首，不一致就把队首重新写回剪贴板。

- **修复：FIFO 队列通过列表 Alt+点击行入队后，首次粘贴队首被换成最后入队项。** `RowQueueGesture` 记录入队前后队首，变化时统一调用 `stage_batch_head()` 预写新队首，并补回归测试。

- **修复：无输入光标的静态页面/微信消息列表仍显示队列 HUD 并跟随窗口（含企业微信开发者中心）。** 把 Chromium 可编辑性门控放到实际产出文本选区的元素上：`Edit` 直接接受，`Document/Custom` 需具备非只读 ValuePattern，ProseMirror/contenteditable 的 `Group`（50026）仅在具备键盘焦点且矩形为输入框规模时接受；`GetFocusedElement()` 是宿主容器时只遍历可编辑且 `HasKeyboardFocus` 的后代。企业微信/微信的几何兜底锚点同样要求当前焦点可编辑（企业微信主聊天窗 `WeWorkWindow` 例外：Qt 自绘输入框的 UIA 树只有标题栏/阴影，无可编辑元素，继续直接走几何锚点；开发者中心等独立 `WXworkWindow` 仍受可编辑焦点门控），MSAA/chrome-host 光标必须落在可编辑焦点矩形内。

- **修复：Cursor 高 DPI 单行输入框真实 caret 被当成假光标导致队列 HUD 不显示。** 竖条 caret 高度拒绝阈值由 36 放宽到 48，允许 `2×40` 这类高 DPI 真 caret；控件盒撑满判定改为 `height >= ch*0.95`，底部吸附容差收紧到 2px；新增对应单测断言。

## v0.10.29 — 2026-12-16

- **修复：zen/Firefox 中文输入到行内补全阈值后拼音串错乱，同时保留行内补全触发能力。** 日志确认问题窗口为 `zen.exe / MozillaWindowClass`，旧 caret 解析会在补全触发时跨线程访问 IMM。Gecko 宿主现在跳过外部 IMM caret/context 查询，使用不附加输入线程的 GUI caret 路径；不再按 CJK 布局或 IME 组字状态整体关闭补全卡片，Cursor/Electron 等宿主的既有触发行为也恢复。

- **修复：队列回车后尾随按键事件导致多贴/错贴最后一项，以及解析失败时误走单选兜底。** 队列指令解析为空时保留队列并提示，不再退回 `paste_selection` 贴最后高亮行；整队粘贴后的 Enter 自动重复/同键双路事件在短窗口内直接吞掉，避免清空队列后又把末行重新入队。Alt+点击入队统一走带去重的 `push_batch_queue`，并在 `batch_paste.log` / `mode_debug.log` 记录真实条目 ID、解析、粘贴与出队数量，便于继续定位真机时序。

- **修复：队列手动粘贴的出队与 `Ctrl+Shift+V` 失效。** 队列模式 `Enter`、`Ctrl+Enter`、`Ctrl+Shift+V` 和菜单“全部粘贴”成功后，会按本次实际粘贴的队列 ID 精确出队；写剪贴板/粘贴失败则保留队列。`Ctrl+Shift+V` 不再被单次 `Ctrl+V` 松键推进逻辑误判，避免整队粘贴后又额外推进/覆盖队首；面板隐藏但队列监听中也可直接触发，并使用当前前台窗口作为粘贴目标。

- **修复：FIFO/LIFO 队列排好后 `Ctrl+Enter` 不粘贴、顺序与队首不一致的问题。** 旧逻辑只识别普通列表的 `sel_set` 多选标记，Alt+点击排出的队列只有单行选中态，`Ctrl+Enter` 会掉回“重新入队当前行”分支。现在队列模式下无显式多选时，`Ctrl+Enter` 直接按 FIFO/LIFO 消费顺序粘贴整个队列，`Enter` 粘贴当前队首；存在 Ctrl/Shift 多选子集时只贴该子集并按队列序排列。`Ctrl+Shift+V` 与菜单“全部粘贴”复用同一解析和通用粘贴链路（支持文本/图片/文件分段），并修正菜单全贴在 LIFO 下未反向的问题。

- **完善：FIFO/LIFO 队列非空时主列表不再退回全量取数，并补齐分页边界测试。** 队列只是 ID 集合，普通浏览列表继续走总量占位分页；分页态刷新/入队后的失效清理不再把“尚未加载的深页槽位”误判为已删除。显式队列视图仍按入队顺序整取映射。Alt+`` 轮选跨页、到全库末尾回绕首页、End 直达末页均有真 Store 测试锁定。

- **优化：鼠标钩子短路范围收窄到点击消息。** 浮窗可见时只对左/右/中/X 键的 down/up/dblclk 跳过第三方钩子链以消除首击阻塞；鼠标移动、滚轮等事件继续 `CallNextHookEx`，减少对鼠标高亮、远程控制和宏工具的影响。

- **健壮性：全局热键被占用后自动重试。** 热键线程每 3 秒只重试仍可恢复的失败组合，不卸载/重注册已成功的热键；占用程序退出后无需重启或重新保存设置。不可注册的组合（如仅含 CapsLock）不做无效重试。

- **稳定性：panic 日志增加 1MB 轮转，并补滚轮补间非法帧内请求的源码守卫测试。**

- **视觉：顶栏模式分段（普通 / FIFO / LIFO）文字与滑块严格居中。** 实测原布局有两处偏差：轨道宽高把 1px 边框算进了内容区——24 高内区实际只有 22，21 高的滑块加 1.5px 顶偏移被裁掉半像素并整体偏右约 1px；文字墨迹重心又比 line box 中心高 1px（中文与全大写字母实测都偏上），视觉上像贴向左上。现三段 114 宽 + 两侧内缩 1px + 2px 边框 = 外宽 118，滑块改为 20 高、内缩 1px、圆角 5；段容器 `justify_center` 与滑块坐标严格重合，标签墨迹下移 1px 做光学居中。截图像素实测：轨道中心线、滑块中心线、三段文字墨迹中心线均在 y=23，水平方向每段文字中心与滑块中心偏差 ≤0.5px（字形抗锯齿误差）。

- **修复：Alt+` 呼出后保持 Alt 直接点击条目，第一下仍要卡约 300ms（全局鼠标钩子链被第三方钩子阻塞）。** 逐事件打点后确认：点击事件进入本进程鼠标钩子后，`CallNextHookEx` 被链中另一个全局鼠标钩子阻塞 312ms，窗口收到 `WM_LBUTTONDOWN` 时消息年龄已达 297ms；且切到微信前台同样复现，与前台程序或 GPUI 绘制无关。现在呼出浮窗时把本进程的 `WH_MOUSE_LL` 钩子卸掉重装到链头（后安装先回调，`mouse_hook::promote`），浮窗（主弹窗 / 预览 / FileJump）可见期间，点击类消息完成自身判定后直接返回 0、不再调用 `CallNextHookEx`——按 Win32 语义返回 0 仍会把鼠标消息送达目标窗口，只是跳过链中其余钩子；移动/滚轮等消息与浮窗隐藏后的全部消息仍恢复调用链。实测呼出后第一下点击丝滑、无卡顿。

- **修复：Alt+` 呼出后第一下 Alt+点击入队要卡一下（窗口可见即无限重绘吃满 UI 线程）。** `ClearRoot::prepare` 每帧调 `clear_window_fill` → `gpui-component::Theme::update`，而 `Theme::edit` 末尾无条件 `cx.refresh_windows()` 把所有窗口标脏，下一帧 Root 再跑 `prepare`，形成 65fps 空转重绘；弹窗可见时单个 UI 线程几乎被画帧吃满，第一次点击（尤其刚呼出后带鼠标移动时）要在消息队列里排 300ms+ 才被处理。现 `prepare` 不再更新主题，主题底色只在启动与 `Theme::change` 之后清一次（`Theme::update` 会重装不透明底）；实测弹窗可见静置 4s CPU 0.06s（修复前持续 ~65fps 重绘）。

- **视觉：去掉行队列角标的外圈白色缺口环。** `queue_badge` 只保留主色实心圆角块（15×15、圆角 5、9px 半粗白字，两位数 21×15），直接贴在图标左上角（向左上各探出 3px），不再套 2px 外圈底色。

- **视觉（二轮）：选中行左侧竖条上下居中；行队列角标改为圆角方块。** 选中行卡片实际高度是 `row_h - 4`（上下各 2px 内边距），竖条高 `row_h - 20` 却按 `top=10` 摆，造成上 10 下 6 偏下 2px，改为 `top=8` 真居中；列表行 / 平铺左上角队列序号角标由纯圆改为「内 15×15 圆角 5 + 外 19×19 圆角 7」的圆角方块（两位数 21×15），与顶栏队列 chip、按钮同档圆角语言。

- **视觉：顶栏模式分段 / 队列计数 / 行队列序号角标三处重做（去饱和、收小、统一主色语言）。** 模式分段选中由「整块饱和主色 + 白字」改为「主色淡底 + 同色细描边 + 主色压深字」的柔光选中，字号 10→10.5；钉住标识由白底上容易看成杂点的白点改为文字正下方 10×2 主色短横；FIFO/LIFO/普通三处取色统一回 Pal::new 的 0x2563EB / 0xCA8A04 / 主题色（去掉另一套 0x0F6CBD / 0xD97706）。顶栏队列计数由白底蓝圈（像单选按钮）改为与分段同款的主色淡底 chip（圆角 6、22×20、主色字，队列视图激活时主色实底白字）。行/平铺左上角队列序号角标收小为内 14 / 外 18 的圆点：内圈主色实心 + 9px 半粗白字，外圈缺口色随选中态切换（选中纯白、未选中行灰、深色深底），两位数拉宽成同高小胶囊；列表与平铺两处共用 queue_badge。

- **新增：双击顶栏「FIFO / LIFO」分段＝钉住该队列模式。** 钉住后模式常驻：队列被粘贴取空不再自动回「普通」（`batch_auto_off_when_empty` 在钉住时失效），每次复制按 FIFO 尾入队 / LIFO 头入队、每次 Ctrl+V 按规则出队；队列浮窗常显，0 条也显示 `F 0` / `L 0` 标示当前模式（主弹窗可见或设置里关掉队列浮窗时仍让位）。钉住段在文字下方多一个小白点作标识；再双击同一段取消钉住，单击切到别的模式或 Alt+`` 循环切换也会解除钉住。新增设置项 `batch_pinned`（默认 false，旧配置兼容）。

- **重构：浏览主列表改为「总量占位窗口」，滚动条按真实总量、拖到哪加载到哪。** 空查询列表的总高度 / 滚动条滑块改按库总行数计算（`state.items` 长度 = vault 建议行 + `min(库总行数, max_items)` + 快捷短语行），尚未取到的槽位先放占位行；滚动、PageDown、↓、End、点击或拖动滚动条落到未取区间时，用 `Store::list_page_at(offset)` 随机取该段（整页 200 条）把占位填成真实行。滚过头不回收旧页（上限仍 `max_items`），下标语义不变。`End` 键与 Alt+`` 轮选因此恢复为「整库最后一条 / 整库范围循环」；页头计数不再有 `+`，`固定 N 项` 改由 `Store::list_count` 同口径一次查回。键交互与粘贴路径对占位槽位均先取实再处理（取不回时双击不粘贴）。
- **重构：主列表改为 keyset 分页（浏览态按需加载）。** 空查询的默认列表不再一呼出就按 `max_items` 整取，而是先用 `Store::list_page` 取 200 条，滚动接近末尾、键盘 ↓/Shift+↓ 逼近末尾或 PageDown 贴尾时再取下一页，按 `entry_id` 去重后接在历史段末尾（短语行仍留在最后、vault 建议行仍在最前）。只追加不回收，`first_visible`、显示序号 1–9、点击换算、Alt 轮选与批量队列的既有下标语义完全不变。删除/置顶等非重置刷新会把分页补齐到刷新前的深度，不会跳回第一页；`max_items` 仍是「最多显示」上限，页头在还有未取行时显示 `共 N+ 项`。搜索、软过滤、队列视图与批量队列非空时保持原整取路径（融合排序与结果再筛不能套时间序游标）。

- **性能：列表 keyset 翻页深页提速（schema v12 + 行值游标）。** 新增 `idx_entries_time_id(pinned DESC, created_ms DESC, id DESC)`，并把游标谓词从等价的 `pinned < ? OR (pinned = ? AND (...))` 改写为行值比较 `(pinned, created_ms, id) < (?, ?, ?)`：前者 SQLite 无法转成索引 seek，只能从索引头 `SCAN` 过滤，代价随翻页深度线性上升；改写后计划变为 `SEARCH ... USING INDEX idx_entries_time_id`。10 万行实测深页（第 99 998 条起）6.32 ms → 0.02 ms。两种谓词的逐页结果由随机化等价测试比对，`EXPLAIN QUERY PLAN` 断言防止改回 OR 展开式。真实库（2481 条 / 110MB）建索引 4.2 ms，迁移无数据触碰。

- **视觉：主列表细滚动条对齐 OD 稿。** rows / tiles 共用的虚拟列表接入 gpui-base 滚动条（`ScrollbarHandle` 已为 `UniformListScrollHandle` 实现，拖拽、轨道翻页、滚轮唤起、idle 淡出均由组件处理）：9px 透明命中轨道、5px 圆角 thumb 留 3px 内边距，浅色 `#788492` / 深色 `#9FB0C0` 三态透明度，hover/active 几何一致不跳宽；内容不超长时自动隐藏，右缘轨道外不拦截行点击。

- **修复：鼠标滚轮「滚过一条又回弹一点」与半行点击闪烁。** Windows 滚轮按系统文本行高换算（本机 3 行/格 ≈ 78px），与列表真实槽高（56px）不成整数倍，旧版停手后最近邻吸附会产生 ±12~24px 的反向修正。现鼠标刻度滚轮改为按条目量化行走：保留系统速度的条目余数跨格累积、凑整才推进，目标沿滚动方向单调，并在同一事件帧覆盖 GPUI 内置像素位移（绘制前生效，不可见、不回拉）；到顶/到底清余数，消除边界越界振荡。精密触控板仍保留原生惯性与停后整行吸附。鼠标点选条目后的短时间内跳过键盘式 reveal 对齐，停在半行点击不再瞬间掰正闪烁；键盘改选、翻页、呼出会立即解除该抑制。

- **修复：`max_items` 调大后列表/搜索仍被截断在 2000 条。** 设置归一化、保存校验与 UI 文案均允许到 100000，但取数层 `list_limit()` 仍硬钳 `..=2000`，导致用户配置（如 20000）与库内更多历史不加载、搜不到。抽出共享常量 `MAX_ITEMS_HARD_CAP = 100_000`，三处口径统一；图片大 blob 仍由独立的条数/字节预算管控。

- **修复：图片预览颜色失真（青蓝显黄、红蓝反相）。** 根因不是压缩或 ICC，而是像素格式契约：定制 GPUI（gpui-pre/wgpu）的 `RenderImage` 要求 **BGRA** 字节（内置解码与 atlas 上传均按此处理），而 `raster()` 把全链路统一的直色 RGBA 直接塞入，Windows `Bgra8Unorm` 纹理按 BGRA 采样导致 R/B 互换。现于进入 GPUI 的唯一构造边界交换 R/B（alpha 不变），并加像素级回归测试；列表缩略图、主预览、放大查看、链接配图等同走该入口，一并修正。
- **重构：移除有损 JPEG 预览渲染缓存。** 预览不再读取/生成 `Data/previews/{id}.jpg`（q88 + 4:2:0 会让截图小字与平涂色块渗色发虚，且 1280 上限使放大无更多细节），统一由 WIC 从原图高质量缩放到目标宽度；列表小缩略图仍保留无损 PNG。删除 `preview_rendition` worker、`ClipEvent::Image.rendition_jpeg` 及 core 对应编码/衍生结构（Windows/macOS 采集端同步）。

- **视觉：搜索框聚焦态对齐设计稿。** 有查询且输入框持焦时，字段抬到卡片底色、加 accent 细边与外圈 2px 低饱和软环；`Ctrl+A` 全选仍以更强的模式色填充/描边优先。软环用恒定 2px padding 嵌套实现（不依赖阴影合成），聚焦切换不会让文字或框体位移。
- **优化：预览浮层宽度随选中条目平滑过渡。** 图片比例 / 链接卡 / 纯文本等类型的理想宽度不同，旧实现切换选中时 `SetWindowPos` 瞬间跳宽。现在已可见状态下的宽度变化走 190ms `easeOutQuint` 补间：后台帧任务逐帧落 `PlacePreview`，GPUI 内容按插值宽度实时 reflow；切换途中再次改选从当前宽接续，首次揭示、左缘拖拽调宽、隐藏不补间（避免「先窄后宽」和拖拽跟手延迟）。
- **视觉：选中行与控件圆角对齐 OpenDesign 定稿**（规格见 `docs/VISUAL_SPEC.md`）。选中态由整行灌模式色改为近白 / 深色微亮浮卡 + accent 细内描边，左强调条内缩到左 3、上下 10；解锁胶囊与顶部模式分段不再用「高度一半」的过大圆角，收敛到 7~8。

- **修复：呼出后完全松开，再按 `Alt+`` 误变成轮选并粘贴。** R2（按住功能键连点
  轮选）的唯一裁决本应是输入侧的 `gesture::hotkey_press`（功能键自上一次热键后
  松没松开），但 `AppEvt::Toggle` 里还留着一套「面板可见 + Alt 此刻按着就升级成
  轮选」的兜底。完全松开后的一次新按压里 Alt 同样按着，于是收起（Toggle）被翻案成
  选中下一条，松 Alt 又触发松手粘贴。现已删除该升级分支与 `arm_cycle_from_hotkey`：
  没松连点走 `CycleNext`，松开后的新按压走 Toggle 收起；可见时 WM_HOTKEY 本就被
  吞掉，不存在需要这套兜底的第二来源。加源码守卫防止分支复活。
- **重构：键路由收敛成一张表**（`keymap.rs`，规格见 `docs/KEYMAP.md`）。
  输入层是这个程序的「输入系统」而不是监听器——面板 `WS_EX_NOACTIVATE`
  永远拿不到焦点，所有键都由钩子代收。以前这套判断散在 `hook_proc` 的 9 个并列阶段
  和 `translate()` 的 174 行 if 链里，顺序即隐式优先级，加一条绑定只能靠
  「插在谁前面」推理。现在：绑定、顺序、吞/放全在 `keymap::route` 一张表里，
  **纯函数**（不读全局原子）+ 8 条顺序断言；`translate()` 退化成薄适配层
  （拼快照 → 路由 → 呼出热键落地副作用 → 导航键/字符翻译尾巴）。
- **修复：面板可见时系统组合被吞**（`Alt+Tab` / `Alt+Space` / `Alt+F4` / 任何 `Win+*`）。
  这些不在绑定表里，旧逻辑的兜底是「translate 拒收就吞」，于是面板一开系统热键全废——
  切窗口、关窗口都做不到。证据来自新加的 `unhandled-combo` 日志（`Alt+Tab`、`Alt+Space`
  各被吞过）。现在由 `keymap::pass_through_combo` 明确放行，边界刻意只收
  **窗口/系统级**组合：`Alt+←/→`、`Ctrl+Delete` 这类会作用在前台应用上的不放行
  （面板开着时把它们漏给前台，等于打字的副产品在别人窗口里执行动作）。
- **重构：钩子里的键路由收敛成「快照 → 优先级链 → 单一落地」。** 旧的
  `hook_proc` 是 370 行、九个阶段各读一次现场（`is_visible()` / `edit_mode()` /
  各通道开关）的 if 链，同一次按键里前后半段可能看到不同的世界——这类「读两次」
  本身就是一类顺序 bug（`vault` 开着就够不着快查/行内，就是它的产物）。
  现在拆成两段：`take_phases`（这个键**归谁**：自动重复/轮选记账/Win+V/断链/批量）
  与 `decide_down` + `handle_keyup`（归我们的键**做什么**）。路由的输入是
  `Snap`（一次按键只取一次现场），输出是 `Act`（`Pass`/`Swallow`/`Emit`/
  `EmitNoSwallow`/`Notify`），落地只有 `apply` 一处；两条优先级表
  （`VISIBLE_RUNGS` / `HIDDEN_RUNGS`）**顺序即规格**，配 12 条断言。
  顺手抽掉三处重复的 `ALT_COMBO` 标记与 25 行位拼装，`hook_proc` 从 370 行降到 90 行。
- **新功能：搜索框编辑键**（`edit.rs` + `keymap.rs` §3.5）。面板收不到焦点，
  所以编辑语义只能自己实现。第一批做**不依赖光标位置**的那部分：
  `Ctrl+A` 整串选中（随后的输入/退格替换整串）、`Ctrl+Z`/`Ctrl+Y` 撤销重做、
  `Ctrl+Backspace` 删尾部一个词（中文无空格 → 整串）、`Ctrl+X` 复制整串并清空、
  `Ctrl+V` 把剪贴板文本压成一行替换整串。只在 `Flags::input_active`
  （面板可见、非文件跳转/条目编辑浮层）时生效，`Ctrl+Shift+V` 队列合并粘贴优先。
  程序化改写查询（清空、`bw xxx` 预置、模式切换）统一走 `query_programmatic`，
  连撤销历史一起清——否则 `Ctrl+Z` 会跳回上一个模式的查询串。
- **诊断：`unhandled-combo`**。面板可见时「带修饰键但没有绑定」的键会被吞掉
  （不能漏给前台），以前日志里一片空白、用户只觉得「按了没反应」。
  现在每个组合记一行 `mode_debug.log`（去重，一生一行，不会拖钩子进磁盘 IO）。
- **文档**：新增 `docs/KEYMAP.md`——为什么键盘要自己实现、优先级表、
  未绑定键的处置、加一条绑定要改哪四处，以及**已知缺口：面板内的文本编辑**。

- **重构：「功能键是否按着」收敛成一条判定**（`modifier::held_in`，规格见
  `docs/INTERACTIONS.md` §4）：

  ```text
  held = 可见会话 && 本次会话没见过它真实抬起 && (记账按着 || 物理按着)
  ```

  三条输入缺一不可，正好对应三种现场：呼出时手指还按着（记账号已被 show 路径清空，
  只剩物理态）、钩子吞了 keydown（物理态读成 up，只剩记账）、真实 keyup 被吞掉
  或注入失败（物理态永远粘在 down，只能靠「见过真实抬起」否定）。
  删除 `ALT_CLICK_OK` / `SUMMON_DOWN_SINCE_UP` 两套半账本——它们是同一问题的
  另两套答案，互相打脸的直接来源。新增 `modifier::note_key` 作为唯一记账入口，
  注入事件不写账本（断链/自愈补的合成抬起不代表用户松手）。
- **修复：行点击「入队/出队」判定只剩一个入口**。`AppEvt::RowAltToggle(i)` 改为
  `RowQueueGesture { idx, held }`，`held` 在点击那一刻算好带过来；
  逻辑层不再自己拼「Alt 新按下 || 呼出键按着」，`gesture::click_action` 也终于
  拿到真实 `held`（此前写死 `true`，等于单测绿、生产走常量）。
  列表行与磁贴行两处点击处理同步收敛（判定同源，重复代码见 §8.1）。
- **修复：Alt 一直没松、隐藏后再 `Alt+`` 呼出时连点轮选失效**。
  `clip_mod_satisfied`（呼出瞬间取快照）此前只看记账位，而 show 路径刚把记账清空；
  改为「记账 ∪ 物理态」。
- **修复：`panel_down`（面板键路由）与打字门各拼一套物理/记账**，统一走
  `masked_mods`（`(phys|latch) & !ignore`），与手势判定的区别写进代码注释
  （手势不盖忽略窗口，打字要盖）。
- **修复：Win+V 第二次连点后松 Win 弹开始菜单**（`docs/INTERACTIONS.md` §8.2）。
  根因不是判定错，而是注入式收尾：老实现只吞 `V` 和 `Win↑`，再补
  `Ctrl↓/Ctrl↑ + F24↓/F24↑ + 合成 Win↑`，赌「Shell 会把 F24 算成组合里的别的键」——
  这个赌不稳定，第二次就漏成「Win 单击」。改为**从 Win↓ 就开始接管**：真实 `Win↓`
  也吞掉，`V` 到达才判热键，按过 V 的 `Win↑` 直接吞掉且**不注入任何键** →
  系统全程没收到这次 Win，菜单无从弹起，也不会留下卡住的 Win；
  单按 Win 补一对 `Win↓+Win↑`、Win+其它键先补 `Win↓` 再放行，其他 Win 组合照常。
  判定抽成纯函数 `keyboard_hook::win_take_action`（5 状态 + 5 条单测），
  删掉 `WIN_V_INTERCEPTED` 与 `inject_win_keyup_reset`（约 130 行注入代码）。
  配套：接管期间 `latch_mask` / `hotkey_modifiers` 并入 `win_taken()`、
  `heal_stuck_modifiers` 跳过 Win 家族、接管加 8s 时间戳兜底（钩子漏 `Win↑` 时自愈）。
- **修复：Win+V 呼出后按住 Win 连点 V 不切换选中项**（上面这次改造带出来的回归）。
  状态机里把「已经用过 V」写成了「只吞、不处理」，于是第二次 V 的按下被静默吞掉、
  `CycleNext` 压根没发。`used` 只能决定语义（首次=呼出/隐藏、重复=轮选），
  不能决定要不要处理；新增单测锁死「每次 V 按下都必须进热键处理」。
- **诊断**：`Data/hotkey_debug.log` / `mode_debug.log` 的判定现场新增
  `sess= / upseen= / held=` 三个字段，一眼看出是「会话没开」「见过抬起」
  还是「记账/物理都没按」导致的；`winv_debug.log` 每行记录接管动作
  （`take vk=0x5B down=true taken=false used=false -> Swallow`）。

- **重构：呼出/轮选/入队的决策收敛到单一纯逻辑层**（`gesture.rs` + `modifier.rs`，
  规格见 `docs/INTERACTIONS.md`）。钩子、逻辑层、GPUI 不再各自判断「功能键按没按着」；
  新增单测锁定：按住连点=轮选、只有轮选过才松手粘贴、无功能键的点击永远粘贴、
  功能键+点击=入队/出队、队列清空自动回普通模式、断链注入在用户重按时不补合成抬起、
  卡键自愈的双向判定。附带修复：功能键把队列取消到 0 时也自动切回 Off（此前只有粘贴贴空才切）。
- **新增：队列状态浮窗（FIFO/LIFO）**。批处理模式下、面板收起后，在**插入点右上**
  显示一枚**「F 8」样式的小胶囊**（2026-12-14 用户两轮改版：先砍掉「数量行 +
  下一条预览」，再砍掉独立角标圆圈）：模式色底、白字，模式字母 `F`/`L` + 剩余条数
  连着写（`99+` 封顶），22px 高、宽度随位数变（31.5 / 38 / 44.5）。入队、自动入队（新复制）、
  Ctrl+V 出队、模式切换都实时刷新；队列贴空立即消失；主弹窗可见或行内补全出卡时
  （同一插入点槽位、互斥）让位；左键点击打开面板并直达队列视图。
  窗口换成「素窗 + 胶囊 region」：不带亚克力材质、关掉 DWM 系统阴影，模式色 75% 半透明 ——
  修掉小窗尺寸下材质溢出的灰带和窗口下面那条长阴影。
  开关在「剪贴板」组（`queue_hud_enabled`，默认开）。
- **性能：Alt 点选入队第一下不再卡（逻辑线程全量查库 → 不查库）**。
  `RowAltToggle` 原先走 `refresh()`，每次都要 `merge_list_items` 重新查库
  （本机 7000 条 / 115MB 库实测 merge 40ms 上下，首次最冷），角标要等这笔
  查询做完才出现；第一下还要写 settings + 重建托盘图标，所以第一下最明显。
  **列表顺序保持原样（入队只加角标，不重排）**，改为 `push_after_queue_change`：
  只重算选中并重推一帧，点选不再触发任何 DB 查询。
  `Data/perf_click.log` 仅在整段 >16ms 时留痕。
- **修复：呼出键按住 + 单击 = 连点入队（Alt+` 不松 Alt / Win+V 不松 Win）**。
  2026-12-11 为治「双击变入队」把入队门闩收紧成「本次可见会话里新按下过 Alt」
  （`ALT_CLICK_OK`），副作用是呼出时按着的 Alt/Win 被排除在外 ——
  「呼出后不松 Alt、点几行直接进 FIFO 队列」这个手势消失。现在入队判定是
  `row_click_enqueues(新按下 Alt, 呼出键物理按住)`：按住呼出键连点几行就是
  连续入队（角标逐个加、Off 自动切 FIFO、选中跟随点击行），Win+V 同款；
  松开呼出键后仍是普通单击/双击粘贴。判定读物理键态而非 GPUI 的
  `event.modifiers.alt`（后者是宿主线程 GetKeyState，会粘住——那才是
  12-11 双击变入队的根因）。
- **修复：托盘没有图标（右键菜单却正常）**。原生 Win32 托盘上线后，`NIM_ADD`
  挂的是 `TrayState::default()` 的空图标：`Shell_NotifyIcon` 返回成功但托盘
  什么都不画，回调消息仍然通——所以右键能弹菜单。现在启动首帧就带上
  `assets/tray.png` 现算的图标（按 `batch_mode` 上色 + 叠 F/L 字母，与
  `refresh_tray` 同源），资产解码失败还有内置剪贴板兜底，绝不再挂空 HICON。
  `Data/tray.log` 的 `NIM_ADD ok` 行会带 `icon=64x64 src=asset|fallback`，
  `src=fallback` 说明资产路径出了问题。
- **修复：呼出热键的修饰键穿透，导致焦点丢失**。隐藏态按 Alt+`：Alt↓ 已放行
  给宿主（钩子不知道这是热键前缀），`↓ 被吞并呼出面板；随后把真实 Alt↑ 也
  放过去时，宿主只见过 **Alt↓+Alt↑** 这一对，与「用户单按 Alt」不可区分，
  DefWindowProc 发 `SC_KEYMENU` 进窗口菜单模式，焦点离开输入框。现在呼出带
  Alt/Win 时武装「断链」：吞掉那一下真实修饰键↑，合成 **Ctrl↓/Ctrl↑ + 修饰键↑**
  （对齐 WPF `InjectSyntheticHotkeyAltChordCleanup`），宿主看到组合、不触发单按，
  系统键态也复位。面板可见期间新按的 Alt（单击开菜单）不受影响；标志 5s 过期，
  注入事件带 `dwExtraInfo` 标记防自触发。
- **修复：替换 Win+V 后松 Win 弹开始菜单 / 焦点丢给 Shell**。旧收尾只注入一发
  合成的 **Win↑**，Shell 判成「单按 Win」→ 弹开始菜单。现在同样先夹一对
  Ctrl 再补 Win↑；Win 的扩展位按左右分（0x5C 才带 EXT，0x5B 不带），
  `heal_stuck_modifiers` 的 Win 补键也改成按左右分别注入（旧实现统一带 EXT，
  左 Win 会在系统里停在按下态，下次按 Win 要按两下）。
- **修复：点剪贴板外部不隐藏**。GPUI 的 FileJump/预览窗自启动就常驻（只是
  `SW_HIDE`），`GetWindowRect` 仍返回它们上次的大矩形（常覆盖大半屏）；鼠标钩子
  只按矩形判「内部」，于是点哪里都算点在 FileJump 上，`AppEvt::Hide` 从未投出。
  `cursor_inside` 现在先要求 `IsWindow` + `IsWindowVisible` 才看矩形，已销毁/
  不可见窗口一律不算内部。
- **诊断**：`CLIPX_DEBUG=1` 下新增 `Data/hwnd_ops.log`（每次显隐记录目标
  HWND 的 is/vis/rect/class）与看门狗里的 `mouse_hits/decision/hit` 快照；
  `CLIPX_WATCHDOG_MS` 可缩短看门狗周期（默认 30s，仅自检用）。

## v0.10.28 — 2026-12-11

- **Esc 先进行内窗，再给输入法**：行内补全（展开列表或收起卡片）显示时，
  Esc 只关我们的并吞键，不再重放给 IME；窗口隐藏后的下一次 Esc 才去关
  输入法候选窗/原程序。修中文输入法候选窗与行内卡片共存时一次 Esc 全关。
- **行内补全列表支持回车粘贴**：列表展开时回车 = 选中并粘贴，按键被吞掉、
  不再穿透到原程序；收起态回车仍放行（聊天框发送 / IME 确认候选不受影响），
  组字中回车重放给输入法。列表底栏提示同步改为「Tab/Enter 粘贴 · ↑↓ 选择」。
- **外观快捷菜单移除「强制自绘通知」**：它是通知行为开关，只保留在
  设置 → 常规；外观菜单只放主题 / 窗口材质 / 布局 / 密度 / 主题色。
- **修复：OpenCode 里误把 open.weixin 的 vault 条目顶到剪贴板列表**：
  vault 建议的 host 核心词用子串匹配，`open`（open.weixin.qq.com）命中
  前台进程 `opencode-desktop`，两条微信开放平台账号被当成弱相关置顶。
  改为**词元整段匹配**（非字母数字切分）：`open` 不再命中 `opencode`，
  `app` 不再命中路径里的 `AppData`。
- **修复：过滤结果把搜索词单独占一行、条目文字被裁切**：行内高亮把
  pre/hit/post 三段直接挂到块级 Div 上，三段各占一行（搜索词一行、正文一行），
  固定行高再把 sub 行裁掉。现在 `hit_line` 显式横向 flex：pre 收缩、hit 高亮
  不收缩、post 占剩余宽度并尾部省略。
- **修复：解锁报 Unable to fetch ServerConfig（连到了上次遗留的 bw serve）**：
  旧锁文件只记 app pid，Windows pid 复用让程序误认领上个会话的 daemon
  （serverUrl/账号已失效），unlock 报 ServerConfig 错误。现在锁文件记录
  daemon pid，只认领确认是 bw.exe 且 /status 通的 daemon；正常退出杀掉
  认领/自起的 daemon 并删锁文件；serve unlock 失败自动回落 CLI。
  本机清理了 13 个历史孤儿 daemon（占满 8087–8099）。
- **修复：密码库登录/解锁弹窗的键入被剪贴板搜索框吃掉**：解弹窗是独立顶层窗，
  主弹窗仍在背后可见，键盘钩子把字符翻译成 `KeyEvt::Char` 写进搜索框
  （2026-12-11 现场：输主密码，搜索框逐字变成密码前缀）。现在弹窗打开期间
  （`VAULT_DIALOG_OPEN`）主弹窗暂停键路由，键盘全部放行给 GPUI 输入框；
  弹窗内 Enter 提交、Esc 关闭（先取消输入法组字）。

- **修复：批量模式开着时双击变成入队**：`activate_item` 在 `batch_mode != "Off"`
  时一律走 `batch_enqueue`，双击也被当成“入队手势”；一旦模式被误切到 FIFO，
  双击就再也贴不出来（2026-12-11 现场）。现在**双击/单击粘贴手势始终直接粘贴**
  （入队只认 Alt+点击），并给 Alt+点击加“本次可见会话里新按下过 Alt”的门闩，
  呼出热键的 Alt 不再能污染点击；切换来源记入 `Data/mode_debug.log`。

- **修复：Alt+` 呼出后单击/双击被误判为 Alt+点击入队**：GPUI 鼠标事件的
  `modifiers.alt` 来自宿主线程 `GetKeyState`，不激活弹窗收不到键盘消息，
  呼出热键按着的 Alt 会粘在后续鼠标事件里——双击粘贴变成入队，`batch_mode`
  还被自动切成 FIFO（2026-12-11 现场）。Alt+点击判定改为只信键盘钩子记账位
  （全局 LL 钩子每键记账），并加 `row-alt ev_alt=... hook_alt=...` 诊断日志。

- **行内补全：前缀匹配不到时 Tab 展开列表**：收起态卡片只有「↓N 项」
  （拼音/子串命中，没有可补全的前缀）时，Tab 与 ↓ 一致——展开完整列表并吞键；
  列表展开后 Tab 仍补全选中项。已提交文本前缀命中仍然只补后缀。

- **行内补全：回滚 TSF 锚点与 TSF 组字结束（Electron 乱粘/输入法消失）**：
  行内锚点不再走 TSF 信标（每键/700ms 的 edit session 会搅坏 composition），
  改用 IMM/gui/UIA/MSAA 快速链路；组字 Tab 不再调 TSF cancel，退回合成 Esc
  取消组字后再粘贴完整命中。TSF cancel 协议保留为 `--beacon-cancel` 诊断。

- **行内补全：Tab 组字时用 TSF 结束 composition**：共享内存新增
  `cancel_seq/cancel_ack`；信标在宿主 UI 线程的 edit session 里清空
  composition range 文本、收拢 selection，结束 IME 组字后再粘贴完整命中。
  修 Tab 后正文正确但候选窗不消失、再按键又继续出拼音数据的问题。
  `cancel_result` 区分已清空/本来无组字/失败；失败时退回合成 Esc 再粘贴。
- **TSF 信标：组字期间跳过 GetTextExt**：`ITfEditSession` 先查
  `GUID_PROP_COMPOSING`，命中直接返回，不再对 composition 范围做文本→屏幕
  映射。此前拼音输入中卡片一出现就可能把输入法组字搅失效（Cursor 现场）。
- **行内补全：已提交只补后缀，输入法组字才整段替换**：回滚“候选窗压制/
  Tab 让路”方案（组字期间反复 hide/InlineReset 会取消输入法）。前缀命中的
  已提交文本恢复只补后缀；组字态（候选窗 Z 序 + UIA）**不发合成退格**，直接
  粘贴完整命中，由剪贴板替换未上屏组字串（现场 `hel` → `lo world` 的修复）。

- **阻断级修复：信标不再碰输入法状态（IME 被永久锁成纯字母）**：
  旧信标 DLL 在 TSF `Activate` 里写 keyboard openclose=0（英文直通），
  依赖 `Deactivate` 恢复 1；DLL 缺失 / 宿主被强杀 / Deactivate 没跑到时，
  该应用的输入法会永久停在关闭态——打不出中文，切换输入法也无效。
  现在信标全程不写该 compartment；同时清理历史遗留的用户级 TIP 注册，
  并把 `register_beacon_hklm.bat` 标记退役（正常路径只用 DLL 注入）。

- **行内补全：收起态只给前缀命中画补全**：拼音/子串命中（如 `xiao` 命中
  「呼出…」的「呼」次读音）只显示「↓N 项」计数入口，不再把不相干长文本
  当成补全建议；Tab 在收起态只对前缀命中直接补全，其余展开列表（见上一条）。
  收起态点击卡片 = 展开列表，不再直接补全第一条。

## v0.10.27 — 2026-11-24

- **融合排序作用域收敛（listary #1 追补）**：默认列表（空查询）回到纯时间序
  （pinned/created，对齐 WPF；频率不进默认列表）。
  融合排序只用在"有明确意图"处：非空搜索、短语组内排序（`QuickPaste.use_count`，
  选用即+1落盘）、filejump 全盘补充组（`confirm_counts` 降序）。
  空查询 SQL 预排同步回退（`use_count` 只留给非空/行内候选集）。

- **特权目标显式降级（listary #8，第 9 步）**：高 IL 窗口（管理员运行）会吞掉
  `SendInput` 合成键——此前是"写完剪贴板 + 发空键"，用户只看到没反应。
  现在粘贴前查目标 IL，高于本进程则跳过合成键 + 明确提示手动 Ctrl+V
  （内容已在剪贴板）；主弹窗/行内补全双通道同口径，批量推进是真按键不受影响。
  SYSTEM 服务句柄中介 + UIAccess 因需代码签名证书，明确延期（ADR-017）。

- **热路径零拷贝（listary #5/#6，第 8 步）**：会话行缓存 `lower` + `blob`
  （`text_matches_query_cached`，与原函数逐条互锁），扩展键只做子串扫描，
  200 行约省 2–4ms；复用分支只收窄缓存、不重算（此前重写 session 会白做功，
  已修）。Top-K：实测逐键纯逻辑 <0.2ms、排序 2000 行约 10ms，均非瓶颈，
  明确不做（profiling 结论）。

- **findx 下推（listary #10，第 7 步）**：拼音形/中文查询改走 findx 优先通道
  （`pinyin:true`；缺席/失败 0 延迟回 Everything IPC），中文跳转召回率看齐 findx；
  路径/glob/`folder:` 表达式串保持原引擎。`Current/Recent/Favorite` 不动；
  内置递归仍是"都没装"时的唯一兜底。

- **事件驱动 + UIA 直驱 WPS（listary §5.2 / 表#7，第 6 步）**：
  对话框前台感知改事件主链（`SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` 常驻线程，
  延时复核 + `fj_on_auto` 幂等去重；400ms 轮询降级为兜底）。
  WPS 自定义框加 UIA 直驱（`clipx-filejump/src/uia.rs`：Qt 类名链
  FilterWidget→ComboBox→QLineEdit 定位路径框，ValuePattern 写 + 150ms 读回校验；
  失败回退既有键盘链）。真机 WPS 待点验（ROADMAP 遗留 #29）。

- **会话增量搜索（listary #2，第 5 步）**：query 扩展（打字加字/加词）时复用上轮
  完备结果集做内存过滤，不再每键全扫 DB；收缩/换词/换过滤条件/深搜回 DB。
  复用判定是纯函数（`session_reusable`，变体覆盖检查锁死正确性，
  等价性由 perf harness 逐键对照断言）。
  取消：复用消灭了 worker 前的排队（逐键只剩首查走 DB），单次最坏即一次全扫；
  真中断（sqlite3_interrupt）不做——中断只能丢部分结果，语义是错的。
  虚拟化：列表本就懒实例化（ROW_OVERSCAN），无需再做。

- **拼音多音/模糊（listary #3/#4，第 4 步）**：blob 存主读音+次读音（crate 异读表，
  四段式 + 音节级归一 z/zh、c/ch、s/sh、an/ang、en/eng、in/ing、ü/v）；
  查询侧原文走原 token、拼音走归一变体（分歧点分支封顶 4 个，同 token 内 OR）。
  schema v11（只重算 pinyin_blob，FTS 不动）。已知边界：次读音跨节多字组合
  查不到（单字次读音永远可召回）。ADR-016。

- **隐私 Ignore 规则（listary §5.5，第 3 步）**：采集侧新增"不记录名单"——
  前台标题关键词（`ignore_title_keywords`）命中整条丢弃，
  文本内容关键词（`ignore_content_keywords`，仅文本/富文本）命中丢弃，
  均为大小写不敏感子串（与 vault-matchwords 同切分，丢单字节噪音）。
  图片/文件不检查内容；内置密码管理器门与排除名单保持不变。
  另加历史保留期限（`retention_days`，0=不限；>0 则启动时清掉超期条目及伴生行）。
  三项全进统一窗"记录与检索"组（文本行即时生效），`MarkUsed`/排序不受影响。
  正则语法有意不支持（免 ReDoS + 零新依赖；关键词覆盖银行/支付/验证码场景）。

- **融合排序（listary #1 / §5.3，第 2 步）**：主搜索/空查询统一走 u64 分段分
  `ext‖pinned‖match‖affinity‖freq‖recency`（`logic::rank_score`，位布局见
  `docs/search-scoring.md`；match 相对顺序沿用旧 f64：拼音起始 > 字面包含）。
  schema v10 加 `last_used_ms`（老行回填 = created_ms）；`Touch` 维持三写，
  新增 `MarkUsed`（置顶开关关闭时只计使用不重排）；`source_app == 当前前台`
  加权（§5.3 app 亲和，与 source_filter 硬过滤正交）。ADR-015。

- **性能基线 harness**（listary 计划 §5.6 第 1 步）：`clipx-store/examples/perf_suite.rs`（搜索矩阵/逐键/启动/RSS 九轮中位数，`scripts/perf.ps1` 一键跑），基线见 `docs/perf-baseline.md`（v0.10.26 实测：命中类 0.2–0.5ms 与规模无关，零命中全表扫 20k 下 15–25ms，逐键 <0.05ms）。

## v0.10.26 — 2026-11-24

- **密码库交互重设计（A/B/C/D/F/G 六件套）**：
  - **A · 统一解锁入口**：主弹窗的解锁/登录入口（左下按钮、`bw unlock`/`bw login` 行）全部改开独立登录/解锁弹窗，弹窗内「搜索框里打主密码」的隐藏流整体退役（`vault_pw_mode`/圆点遮罩/KeyEvt 缓冲全删）——全应用只剩一种解锁交互，且弹窗带 Hello 按钮与 2FA 支持。
  - **C · Enter 语义显式化**：新增 **Alt+回车 = 永远全填**（`KeyEvt::VaultAuto`，钩子裸 Alt 分支与 Alt+1/2/3 同款），底栏在 `bw ` 态常显当前口径（快捷呼出=Enter 全填；普通呼出=Enter 填密码+验证码）——「回车行为取决于怎么打开的」从靠猜变成写在脸上。
  - **B · 浏览器关联记忆防错位**：exe 级记忆对浏览器全站共用必错位（GitHub 存过=任意网站都预填 GitHub，还把列表收窄成错条目）——`vault_show_preset`：浏览器前台留空 `bw ` 让 M0 按窗口标题匹配置顶该站条目，非浏览器照旧用记忆（`clipx-host` 新增 `is_browser_stem` 纯函数 + 单测）。
  - **D · 无前缀融合**：空查询 + 前台有匹配信号（match_score≥2）时，主弹窗在历史之上置顶最多 2 条「🔑 填充 …」建议行（`vault-suggest`）；空 `bw `（快捷呼出的浏览器形态）同样置顶建议。拉取只走 daemon 热路径（46ms，冷链路绝不 spawn 卡呼出）、30s TTL + 前台一致性门（换窗即弃，绝不给错建议）；建议行回车 = 全填序列。快捷呼出 → 建议已选中 → 回车，两键完成填充。
  - **F · Chromium 直填假阴性修复（spike 实证）**：新增 `--setvalue-spike` 诊断 + 本地测试页验证 Edge：UIA SetValue 对 Chromium 的用户名/密码框**全部可写**（U:SpikeUser P10 实证），但真密码框读回恒空（安全语义）——旧验证把「Ok(空)」当失败 → **回落盲打序列把已填表单叠成双份**。修复：真 `IsPassword` 框信任写入，伪密码框（字体掩码类）保留读回比对。浏览器直填从此走通：密码不过剪贴板、不打错窗口。
  - **G · TOTP 顺位键入**：直填成功后按名关键词（验证码/动态码/code/otp/2fa）找邻近验证码框（排除刚用过的账号/密码框 + 非 IsPassword），SetValue + 读回验证直接键入（spike 实证 O6）；找不到回落老口径「续拷剪贴板」，已键入则不再拷（双份暴露面）。
  - 顺带：`--nointeraction` 登录链路、工具链升级（rustc 1.100.0）暴露的 `clipx-vault` 未用依赖 `clipx-core` 摘除；ort-sys 占位 DLL 的**正确位置实证为 `target\debug\build\{,examples\,deps\}`**（CLAUDE.md 文档已修正；CI step 六落点此前已覆盖）。
  - **H · 独立填充下拉窗（对标 Bitwarden 浏览器插件）**：新建 `VaultFillWindow` + `vault_fill.rs`——贴输入框下沿展开（宽跟输入框 280~400 clamp，底边溢出翻上沿，左右钳进工作区；上沿直角无缝衔接输入框），首字母色块 + 名 + 用户名副行 + 选中左色条（选中态去整块青底，改 hover 底，浅色页不跳），锁态/空态为图标块 + 文案 + 右侧动作 pill（解锁/去搜索），底栏一句话提示。触发三路：钥匙点击/热键字段上下文（探针 3s 内密码上下文 + 前台未换）/焦点自动出现（默认开，「贴框自动弹出」开关可关，≥2 分才弹，不够分只留钥匙按钮）。打字过滤：字符只观察不吞（键照常进输入框，逻辑层镜像一份过滤串；回车吞防表单提前提交、Esc/Tab/点外/焦点离开关窗）。确认走全填通道（UIA 直填优先 + TOTP 顺位键入，回落剪贴板序列）；锁态行回车/点击开解锁弹窗，解锁成功回来继续填（空态回车回落大窗搜索并带过滤词）。`bw ` 前缀大窗原样保留（查/拷走大窗，填走小窗）。钥匙点击改走填充窗（无锚点/daemon 不热回落大窗）。
  - 修了几处丑/坏：① Slint 布局宽≠原生宽导致的"右侧被切断"（单源 `win-w`）；② 🔒 emoji 无字形变 tofu 方框 → 改"锁"字块（顺带把 ↑↓ 换成"上下"，小字号箭头糊成"1"）；③ 锁态行顶到上边框 → 内容区顶部加 8px 留白；④ 行内图标/按钮顶对齐（布局子项默认顶对齐，显式 y 居中）；⑤ 下拉与输入框等宽（钳制放宽到 600，宽输入框不再左右对不齐）；⑥ 窗口总高公式与内容严格一致（多余透明区会露成"白边"）。选中态去整块青底，改 hover 底 + 左青条（浅色页不跳）。
  - **I · 焦点感知填充（哪个框聚焦就认哪对框，从密码框触发不再错位）**：根因是回落链路（盲打"用户名→Tab→密码"）与 Tab 收养全不认焦点——从密码框触发时用户名被粘进密码框、Tab 乱跳、密码落进未知框。修复：① 新增 `resolve_login_fields`（一次 UIA 会话认出账号框 + 密码框 + 焦点角色；账号框按名找不到时按"密码框上方最近文本框"结构兜底，placeholder 无关键词的页面也能认）；② SetValue 按角色写（焦点在哪只决定认哪对框，秘密永远写进对角色的框；QQ 变形节点走专有 morph 协议，resolve 直接让路）；③ 回落改 SetFocus 路由（只重填 Failed 的字段；两个框都没认出来就拒填指引，不乱贴）；④ 单字段入口（Alt+1/Alt+2/回车单填）同样先找对角色的框（找不到就地用焦点+显式意图消解，仍不行就指引）；Tab 盲走（`tab_until_password`）与 Tab 收养整体删除。实测：阿里云式 label 分离页从密码框触发，`tree_acct_found=false` 照样 user+pw 双 Done（`U:SpikeUser P10`），TOTP 找不到验证码框时回落续拷。
  - 验证：workspace 全绿（clipx-app 206 单测，新增 `pick_username_rect` 结构定位单测）；Edge 双测试页 spike（关键词页 + 无关键词 label 分离页，账号框/密码框双焦点位）。

- **密码库入口重排（阶段门控向导）**：统一窗密码库组从「14 行平铺」改为按就绪阶段只显示该阶段有意义的东西——没装 CLI 时只有下载入口（其余行全隐藏，包括旧「解锁」区与拓展包卡防双按钮）；未登录只有「登录」；已登录未解锁是「解锁/同步/登出」；已解锁是「锁定/同步/登出」。服务器/账号/CLI 路径/热键/记住设备/逐字收进「高级配置」折叠区（会话态不落盘）。阶段由结构化探活驱动（`ux_status::VaultStage`，Missing 单列），`Unknown` 首帧按 CLI 可用性回退，秒级修正。旧「主密码放页面最底 + 登录按钮隔着 4 行喊话」的断裂反馈路径随之消失。
- **登录/解锁独立弹窗（2FA 应用内闭环）**：新 `VaultDialogWindow`——登录两步式（邮箱 + 主密码 → 遇二次验证进步骤 2：验证器 App / 邮箱两方式 + 验证码，邮箱方式可触发发送），解锁单步（主密码 + 记住设备时的 Windows Hello 按钮），自建服务器（Vaultwarden）地址在登录弹窗内展开填写、随提交落 bw 配置，不再单列「应用服务器地址」按钮。`bw login` 走官方 `--method <0|1> --code` 口径（clipx-vault `Vault::login` 四参签名 + `Needs2fa`/`EmailSent` 错误分类 + stub 端到端）；YubiKey/FIDO2/Duo 是 CLI 自身不支持，保持指路提示。主密码改存弹窗会话态（`VaultDialogState`，克隆提交失败重试不重输，关窗/成功即清，接替旧 `WinState.vault_pw` 纪律并有对应单测）；`PluginVaultPw`/`VaultUnlock`/`VaultLock` 旧事件与统一窗解锁区整体删除。
- **bw 内建下载进度条**：下载改 `curl -fL --progress-bar`（与更新通道同栈），stderr `\r` 切段解析百分比（`update::parse_percent` 收 `pub(crate)` 两处共用），经独立事件 `AppEvt::PackProgress`（不蹭 UpdateProgress）→ toast 进度条 + 密码库组阶段 A 的进度行 + 百分比文案；终态照旧 `BwReady`/`PackNotice`（后者加 `id` 区分 bw/OCR，bw 失败顺带清进度行）。本地已有校验通过的包时补发一次 100% tick 让进度条收尾。
- **TOTP daemon 模式断链修复**：serve 解锁路径此前 `session=None`——本进程无 CLI 会话，而 serve 没有 TOTP 端点（404）、CLI 回落必 Locked，导致常态下 Enter 填充与 Auto-Type 的 TOTP 续拷**静默失效**、Alt+3 报误导性的「vault 已锁定」。修复：serve 解锁成功后再跑一次 CLI unlock 把会话 key 拿回本进程（`cli_unlock_opt`，失败不回滚主流程，后台多花一次 spawn 不冻 UI），登录链路同口径；「记住设备」复用同一份会话存 DPAPI，不再单独再 spawn 一次。
- **`bw serve` 未登录态启动即退的快速失败**：OSS 构建 2026.10.1 在未登录时 `bw serve` 报 `You are not logged in.` 即退——首版探活链路不知道这一点，傻等 30 秒超时才回落 CLI，「登录」按钮被拖没。修复：`wait_ready` 盯子进程存活快速失败 + `SPAWN_DEAD` 记账（失败后跳过重复尝试，登录/解锁成功清账再试）；登录链路改 CLI 优先（未登录态 daemon 本来就没用），成功后才拉 daemon 供后续毫秒级操作；应用启动预探活一次（开窗即见准确阶段，不闪「解锁」）；开窗不再重置已探活结论。
- **2FA 登录挂起修复**：账号开了二次验证时 `bw login` 默认进**交互式提示**等 stdin 输入——stdin 已关的子进程不会 EOF 反而挂死，15 秒超时全貌即「bw 超时（15秒）」误导（2026-11-21 用户实测）。修复：login 全程带全局开关 `--nointeraction`（实测该版本接受；bw 将其翻译为 `BW_NOINTERACTION` 环境变量，提示路径变直接报错），并按 CLI 源码口径把真实文案 **「Code is required.」**（2FA 被拦）与「No provider selected.」（多方式账号）分类进 `Needs2fa` → 弹窗切步骤 2 补码重试；另加超时兜底网（万一仍挂起，超时也按「大概率二次验证」进步骤 2）。邮箱发码尝试（method=1 无码）**发码在报错前已执行**（源码顺序 `postTwoFactorEmail` → badRequest）——失败口径改「验证码已触发发送，查收后填入」，不再当登录失败吓人。
- **key id backfill 404 容忍（自建 Vaultwarden）**：bw 2026.10.1 登录收尾的加密迁移（`bitwarden_user_crypto_management::key_id_backfill`）会 POST 新版服务端才有的用户 key id 登记端点——Vaultwarden 未实现 → 404 → CLI 把这个「尽力而为」步骤当致命错非零退出，登录被误判为失败。实测**登录与同步其实都已完成**（报错后 `bw status` = locked、lastSync 已更新）。修复：该错误判定为可忽略警告（`backfill_unsupported`），登录流程继续走完（解锁/守护/同步），成功文案带「自建服务未实现新版端点，已忽略——不影响使用」说明。
- **设置窗/登录弹窗的窗口收编（三宗罪一锅端）**：v0.10.23 给浮窗治「任务栏一闪」的 message-only owner 被 `with_window_attributes_hook` 挂到了**所有** Slint 窗口上，文档型窗口被误伤——不进任务栏、`CW_USEDEFAULT` 对被拥窗口非法而退化为 (0,0)（主屏左上角）、不抢前台（弹出垫底）。修复：出生后 `unown_hwnd` 摘 owner（`GWL_HWNDPARENT=0`，建窗属性没人回头重写、摘一次永久）+ 显式 `WS_EX_APPWINDOW`（winit 出生风暴后延迟补三枪幂等重试，`unown_debug.log` 留痕可核对）；定位改**光标所在显示器工作区居中**（副屏呼出落副屏，只设位置不钉尺寸——CLAUDE.md 陷阱 #8）；前台激活改后台延迟一拍找窗——Win32 可见性同帧没落定，**此前 find 永远扑空、activate_window 从未真正执行过**（垫底的另一半根因）。句柄拿取改走 `find_window_by_title`（raw_window_handle 对事件循环内新建的窗口返回 None，实测 `hwnd_of=none`），并给该函数补了并发互斥（设置窗 + 登录弹窗同帧收编不串台）。诊断脚本顺带确认浮窗 owner 机制本身工作正常（`owner_before` 实测非零）。
- 验证：workspace 22 个 target 全绿（clipx-vault 新增 2FA 三形态 stub 用例；section 阶段门控四态断言 + `VAULT_SECTION_INDEX` 常量锁定）；`--vault-dialog-demo <login|2fa|unlock>` 弹窗三形态与 `--plugin-demo 7` 阶段 A 快照已过亮/暗双主题像素自检（accent 在场、暗色无隐形死黑块）；`CLIPX_DEBUG=1` 下设置窗/弹窗的 `unown_debug.log` 实证 owner 摘除与 APPWINDOW 存活（`final appwindow=true`）。真机全链（真 2FA 账号登录、邮箱验证码发送形态）留待解锁环境复验（ROADMAP #28）。

- **填充下拉窗键盘失效修复（2026-11-22 用户实测：窗可见，上下/回车全无反应）**：钩子侧按键本来就送到了（`fill: key` 有日志），丢在**逻辑层路由**——`AppEvt::Key` 的「主弹窗隐藏」分支只转发 `is_inline()` 键，`FillNav/FillPick/FillEsc/FillChar` 全被当「其余键」忽略。修复：该分支加 `is_fill()` 直通 `handle_key`（填充窗本就按 `fill_visible` 自守），并加单测锁死全部 `Fill*` 变体（将来新增变体漏进 `is_fill` 直接挂测试）。
- **钩子 else-if 链互斥修复**：为让填充优先于快查而写成 `else-if`，结果 vault 开着时 `QF_ENABLED`/`INLINE_ENABLED` 分支整个够不着——开密码库即废快查与行内补全。改为 `!is_visible()` 下三通道**顺序独立判定**（填充 → 快查 → 行内），命中即吞、未命中继续往下。
- **自定义匹配词（URI/页面匹配规则可配）**：设置 → 密码库 → 高级新增「自定义匹配词」（空格/逗号分隔，如 `mockplus 阿里云 RAM`）。`VaultItem::match_score_with` 命中前台标题/进程名/条目名/用户名/URI-host 任一即强匹配（3 分）；`split_match_words` 切分（丢单字，误伤面太大）。建议置顶、填充窗排序、自动弹出门控三处同口径，纯函数单测锁定。解决「中文条目名遇英文页面标题永远匹配不上」。
- **主窗检索独立开关**：`vault_search`（默认开）只门控 `bw ` 前缀通道与非输入框热键的大窗快选；关掉后 `bw ` 走普通文本检索、热键在非输入框只提示不改开空窗。与「贴框自动弹出」（填充窗）、行内联想三者互不影响，可单独开关。
- **行内补全列表滚动**：候选上限 1~8 放宽到 1~20（默认仍 5），超过 8 条按开窗切片渲染（选中行永远可见，底栏显示 `(3/14)` 进度），鼠标点击按切片偏移换算回绝对下标——避开 `ScrollView` 在本渲染器下的行为差与选中滚出可视区。
- **填充窗 Esc 抑制自动重弹**：探针 show/hide 翻转会在 ~500ms 内重发 show，Esc 刚关的窗立刻弹回来（等于 Esc 白按）。现在 Esc/关窗记时刻，5s 内不再自动弹出。

## v0.10.25 — 2026-11-20

- **连打轮选松手粘贴修复**（issue #5）：v0.10.24 的松手判定赌的是钩子回调里的物理键态，修饰键抬起瞬间 `GetAsyncKeyState` 仍报「按着」，导致松开修饰键没有反应。改为「被抬起的键本身就是呼出组合的修饰键 → 组合必破」（`cycle_release_should_fire`），不赌键态。
- **Win+V 同款连打轮选**（issue #5）：替换系统 Win+V 模式下，按住 Win 连按 V 轮选、松开 Win 粘贴当前选中（与呼出热键同款交互）。轮选会话自带组合记账（`CYCLE_COMBO_MOD`）：松手只认本会话的组合成员，V 的抬起不会被误判成松手。

## v0.10.24 — 2026-11-20

- **Windows 便携包**（issue #1）：解压即用，`clipx-<ver>-win-x64-portable.zip` 随 Release 发布（exe + 随包 DLL + onnx 运行库）。
- **不透明度 100% 纯色修复**（issue #3）：不透明度拉满时走实色路径，不再残留半透明混合。
- **清理非固定项**（issue #4）：一键清理非置顶历史（置顶保留；快捷短语不受影响）。
- **连打热键轮选、松手粘贴**（issue #5）：按住修饰键连续按呼出热键可轮选条目，松开即粘贴当前选中。
- **资源管理器/桌面粘贴落文件**：无输入框的文件管理器目标（桌面 / 资源管理器文件视图）+ 文本/图片内容 → 按 `clipx-YYYYMMDD-HHMMSS` 落到 `%TEMP%\clipx-paste` 再走 CF_HDROP，让 Explorer 原生复制（冲突框/Ctrl+Z 撤销走系统）。开关默认开（剪贴板组「粘贴到文件」）；密码库行永不落盘；框内有文本框聚焦（重命名/地址栏/搜索框）时保持普通粘贴；暂存保留最近 50 个/7 天内。
- **呼出弹窗优先吃键**：修从桌面/Explorer 呼出后键盘全被漏给前台的问题（`explorer_fg_passthrough` 分支加门：仅 QF 会话已激活或呼出后又点回外部时才让路）。

- **无输入焦点呼出加速（桌面 700ms→30ms，资源管理器 200ms→70ms）**：三刀全是实测数据驱动的：①`request_caret` 的 400ms 空等（钩子没装上时根本没人应答）→ 按钩子状态选 400/80/0ms 三档等待；②`pick_latest` 把宿主的退化应答（高为 0）静默吞掉致 600ms TIMEOUT → 不过滤 sane + ack 收工，退化即回落；③宿主已应答后不再调 `request_caret` 问第二遍；④UIA 深搜（FindFirst Descendants）在 ListItem/TreeItem 焦点下跳过（大树上各 ~80ms，只做 `try_el` 本体，hit 语义不变）。落点语义零改动。
- **定位链分段计时**：`pos_debug.log` 的 show 行追加 `total=..ms beacon=.. uia400=..` 各段耗时（`MeasureTimer`，Drop 记账，零语义改动）。先拿数据再动手，不猜。

- **密码库默认关闭**：新增 `vault_enabled` 总开关（默认关），与行内补全同口径。关则全局热键不注册（Ctrl+Alt+L 留给别的程序）、行内钥匙探针不碰 COM、`bw ` 走普通检索、设置窗/弹窗的解锁与后台探活入口全部拒收；旧 `settings.json` 缺字段即视为关，开后所有能力即时恢复。设置页密码库组首行即开关，圆点关时恒 `off`。
- **安装包附带 onnx 运行库**：精度 OCR 开箱即用（DirectML.dll 随包；模型仍按需下到 `Data/ocr-models`）。已知限制：macOS/Linux 安装包暂不含 onnx 运行时（其 CI 构建正常但未打包），这两平台精度引擎会报不可用、回退系统 OCR；后续单开打包装配。

- **设置与填充收敛**：`vaultkey_watch` 诊断日志改走 `CLIPX_DEBUG` 门控（默认不写盘），并修正「不记日志」注释；QQ/特殊窗填充失败时停止剪贴板回落，给出可操作的手动恢复提示（Alt+1/2），避免半填后把密码发到错误焦点；`bw` 缺失 / 未解锁 / 二次验证的提示改到设置页路径，并写明应用内不能代劳 2FA。老版迁移卡片只在统一窗「关于」组显示。OCR 精度引擎为默认 feature：设置页展示模型未就绪 / 下载失败 / 待重启状态，下载完成后必须重启才会切换引擎。

- **全局密码客户端 M0-M3**：`bw ` 搜索按前台应用匹配置顶（`VaultItem::match_score` 3/2/0 纯函数 + `foreground_title` + 缓存行稳定置顶，无信号零行为变化）；`Ctrl+Alt+L` 全局热键呼出 vault 快选（关联记忆 `vault_assoc` 预填 `bw <名>`，回车跑用户名→Tab→密码→TOTP续拷序列，结尾不自动提交，`paste_simulate` 关时退回单填，武装位 State 会话语义）；行内钥匙按钮（500ms UIA 轮询探针，密码优先定位，CompareElements 快路+变化回投，零文本读取零日志；30px 无焦点窗点即快选）；弹窗内 Alt+1/2/3 分字段（用户名单填/密码单填/TOTP 复制+15s 清除）；SetValue 直填快路（全程免剪贴板，失败回落序列）；逐字模式开关（RDP/禁粘贴框走 SendInput Unicode，TOTP 续拷仍走剪贴板）；密码库组新增热键录制行（槽 5）+ 逐字开关；`bw ` 态底栏提示分字段键。验证：vault 17 + app 181 单测，check 零警告；序列/SetValue/钥匙按钮交互走真机（需解锁 vault）。

- **密码库支持自建服务**：密码库组新增服务器地址/账号邮箱/CLI 路径三文本行（`vault_server`/`vault_email`/`vault_exe`，即时落盘）+ 应用服务器/登录/登出/同步四动作；状态行升级为「状态 · 服务器 · 账号」（`bw status` 三段），圆点按前缀匹配；主密码仍只进内存（登录/解锁共用框，用完即清）；`bw login <email> --passwordenv`（与 unlock 同纪律）→ `unlock` 建会话 → 自动 `sync`；换服清旧登录；二次验证走不通指去终端跑 `bw login`。附带修：开窗 vault 探活改异步（内建 bw 冷启动 1~3s 曾堵死逻辑线程致 `--plugin-demo 7` 拍成 0，代际号防旧覆盖）；`apply_live` 按解析后路径比（内建跟随不丢）。验证：vault stub 新增 login/logout/config 分支 + 4 单测，真 bw 活体（config round-trip、登录失败秒回可读、状态不动；`--passwordenv` 有 help 为证）；统一窗快照行 7。

- **旧设置窗删除**：`ui/settings.slint` 整扇删除（编译入口只剩统一窗）；排除名单+进程拾取、穿透规则列表（含规则录制槽 100）、自定义对话框列表、老版迁移卡片全部搬进统一窗对应组（`DEFERRED` 清零锁死）；托盘回到 6 项（「插件」项删除，「设置」进统一窗，「关于」直达统一窗关于组）；旧草稿事件/臂全删（`SettingBool/Cycle/Record/Key/Text/Save/Cancel/Page/Clear`、`CustomImport/Export`、`HistoryExport/Import`、`CheckUpdates/UpdateInstall`、`ProbeDialog` 走 `CfgAction`、`LegacyDemo`、`OpenSettings`、`TrayAbout`、`SettingsWindowReady`、`deps.settings_win`、`center_on_cursor_monitor`）；主密码回归单存储（`WinState.vault_pw`，`vault_pw_is_ephemeral` 单测）；通知走 toast（旧窗红字盒删除）。验证：双 check 零警告 + 工作区全绿 + 统一窗快照（0/3/4/9）。

- **插件窗口左右结构**：左侧插件导航（6 行一次看全，旧单列滚不动的坑连根拔起）、右侧详情/配置（状态区 + 配置区 + 指引行 + 关联拓展包区）。选中是统一序号（即插件下标），存 State 不落盘，重开保持；`AppEvt::PluginSelect`；`--plugin-demo <n>` 预选中再拍，快照回归覆盖左右两格。后续新插件只加行（`pack` 认领拓展包），新配置行挂右侧「配置」区（`PluginInfo/PackInfo.config_note` 先行，指引必须指到真实存在的设置页）。

- **OCR 精度引擎常开**：`ocr-rapid` 进默认 feature（标准构建即含 RapidOCR/ort，约 +25MB；模型约 32MB 首启/按需后台下到 `Data/ocr-models`，原 `ensure_async` 通道）。完整包 flavor 路线已废——下载就该在各自插件详情里，不该重装整个应用（`update.rs` 的 flavor 分流 + `build-windows-ocr` job 整套删除）。测试：新增 `live_download_models` 活体（4 文件齐 + `models_ready`，本机 35s 跑通）+ 首启自动下载在真实例上复现（`Data/ocr-models` 四文件落盘）。

- **拓展包住进插件详情**：左侧不再单列拓展包（6 行一次看全）；`PluginInfo.pack` 认领（OCR→`ocr-models`，密码库→`bw`），右侧「关联拓展包」区带状态 + 下载按钮 + 指引；`PackInfo.id` 显式对应（认领/回查双单测，不抠字符串）；认领不存在的键只隐藏不崩。`--plugin-demo <n>` 快照覆盖 OCR/密码库两格。

- **统一配置领航：密码库解锁搬进插件详情**：密码库行新增「解锁」区（主密码掩码框 + 解锁/锁定按钮）；`State.plugin_vault_pw` 镜像 `WinState` 纪律；`VaultUnlock/Lock` 双入口；设置页解锁区暂时双轨。验证：in-app 失败分支 + 快照；真密码走真机（ROADMAP #28）。

- **统一设置窗三组导航**：左栏按"设置 4（常规/剪贴板/记录与检索/高级）+ 插件 5（文件夹跳转/快速查找/行内补全/密码库/OCR 拓展）+ 其他 1（关于）"排，插件/设置二元对立取消（单详情模型，`select_detail` 双轨删除）；重复行合并（QF/FJ/inline/OCR/采集插件行删除，开关变各行首行，采集变剪贴板组 capture 开关）；`ocr-models` 改 OCR 行认领；右上「关闭」按钮删除（原生 X 经 `on_close_requested` 走 PluginClose 清密码）；`PluginToggle` 死通道删除。验证：三组快照（0/4/9）+ 177 单测。

- **统一配置窗（全即时）**：插件窗改名「设置」，左侧加 6 设置组（1:1 对应旧设置页），右侧组详情走通用 `CfgRow` 行（toggle/text/choice/action/info/record/slider/progress + 短语编辑器专用块）；`section.rs` 注册表（键白名单+去重+双形态单测）；`CfgBool/Text/Choice` 纯函数可单测（与 UI 键双向锁死）；`apply_settings` 拆出 `apply_live_settings`（旧保存语义原样保留）；录制后端复用 `WinState` 无头调用（附带修好 `recording` 默认 0 的潜伏 bug）；更新状态读同一份回投。验证：6 组快照 + 179 单测 + in-app 熏蒸（翻转净零、主题三轮）。暂留旧窗的 4 项（`DEFERRED` 单测锁死）：排除名单、穿透规则列表、自定义对话框列表、迁移卡片——托盘「设置」仍进旧窗，「插件」进新窗，删窗时再收。

- **`bw` 内建下载**：插件管理页一键下载官方 OSS 包（pin 2026.10.1，三平台资产 + digest，SHA256 校验，`Data/bin/` + 版本标记；下载手法与更新通道一致）；完成后 `vault_exe` 自动落盘并重建会话（落盘抽 `apply_bw_ready_exe` 可单测）；默认配置遇内建包自动跟随路径（`resolve_vault_exe` 三分支单测：显式配置优先/内建跟随/无内建留 `bw`）。测试：11 新增用例（校验拒收空/错 hash、自举真 hash、缺 exe 报错、旧标记判未就绪、落盘重载一致）+ 真下载活体两次复现（`--version` 2026.10.1）。

- **统一设置窗**：旧插件窗改名（草稿+保存语义已废，全即时）。左侧导航 = 密码库行 + 6 设置组（qf/fj/inline/ocr 开关已并入各组，采集行并入剪贴板组，重复行全删；`AppEvt::PluginToggle` 通道已删）；右侧组详情走通用 `CfgRow`；`--plugin-demo[ <n>]` 快照自检（顺序必须先开窗再选中；关闭重开序列已验无毒化）。视觉：左侧状态圆点 + 面板描边 + 配置/拓展包内嵌卡片；左栏单行紧凑免滚（Flickable 量高 quirks 见 slint 注释，右栏长内容仍用 UiScroll），`plugin-count` 漏下发导致设置行点错已修。右上「关闭」按钮删除（原生 X 接管关闭+清密码）。入口：托盘右键「插件」直达（设置高级页按钮保留）。

- **M2 密码库解锁 UI + TOTP 续拷**：设置高级页「密码库（实验性）」区（状态行 + 主密码掩码输入 + 解锁/锁定按钮；主密码只进 `WinState` 暂存，解锁/保存/打开/关闭即清，永不进 draft/磁盘/日志）；`AppEvt::VaultUnlock/Lock`；填充后 TOTP 自动续拷（Bitwarden 官方行为，Gate 窗口内不进历史）。

- **M2 密码库只读填充（MVP）**：新 crate `clipx-vault`（`bw` 只读四件套，会话内存化，`VaultItem` 无密码字段，输出上限+超时kill+读线程，Debug/错误脱敏；fixture + stub 端到端 + 活体 ignored）；UI 侧 `bw ` 前缀专属通道（`Ext("vault")` 行 + 提示行，密码永不进 preview）；Enter ephemeral 填充（现取→备份→写→粘贴→恢复→清零）；菜单 Copy 15 秒自动清除；解锁 UI（见上条）；`vault_exe` 藏设置默认 `"bw"`。PRD §6 范围修正 + ADR-014。

- **M1 密码拷贝不落库双门**：monitor 快照同周期保密格式门（`Kind::Secret`，直丢不发送）；processor 密码管理器前台门（内置表+单测）；活体测试串行锁。

- **预览双击不粘贴修复**：双击判定阈值从写死的 400ms 改为跟系统双击时间（`GetDoubleClickTime`，默认 500ms；0.59 未绑定，直连 user32 FFI）。根因：正常手速双击（450~550ms）永远判成两次单击；预览开着时第一下同步刷预览 + 全量重建行再添几十毫秒处理延迟。`win_popup::double_click_interval_ms` + 单测锁定值域。

## v0.10.22 — 输入增强 runtime 重构 + 行内击键日志脱敏（2026-10-28）

行为零变化的一版：全部是内部结构重组（给后续插件化铺路）与一处隐私修复。验证：`cargo check` 零警告、全工作区单测绿、CI 三平台矩阵绿、主弹窗/设置/QF 快照回归通过。

**隐私 P0**：行内补全三处诊断日志不再记录击键原文（`inline_focus.log` 只留 `buflen` + 前台窗口元数据）；升级用户请手动删除旧 `inline_focus.log` 一次。全仓库日志审计第一遍闭环（其余全是元数据类；`qf_desk.log` 路径为导航诊断保留）。

**runtime 重构**（详见 `docs/runtime-design.md` 与 ADR-013）：

- Step 0：新叶 crate `clipx-host`（仅依赖 `clipx-core`，零新增常驻依赖）——`quirks` 收编按应用特判（微信主进程/企业微信/Shell 宿主/终端表/Electron 60ms 常量化）；`model` 窄腰类型 + `platform` 四 trait 骨架；CI 跨平台检查加 `-p clipx-host`。
- Step 2（QF）：`QfPlugin` 薄壳 + `AppEvt::Qf*` 收成 `PluginEvt` 包络 + `AppPlugin` trait 落地；代际丢弃/会话语义单测 8 例。
- Step 3（FJ）：worker/watcher/follow/触发/行动作回投全收成 `PluginEvt` 包络（`AppEvt::Fj*`/`FileJumpToggle` 等 14 变体删除）；arm 函数体逐字节验货后搬成 `fj_on_*` helper；热键表透传包络。
- Step 4（主弹窗）：`State.items → Vec<ListItem>`，路由看 `ItemId::Db/Ext`，负 id hack 删除；store/thumb/rendition/Preview 管道保持 `meta.id`；Slint 行 id 逐字节兼容；batch 队列改 `ItemId`。
- Step 1（行内）：事件收敛包络（状态机/钩子/UI 不动，壳以后立）；行内 id 约定搬进 `inline.rs`。
- 验证打点：`PluginEvt` 每次路由记 `plugin_evt.log`（只记类型名，内容永不落盘）。

已知遗留：预览打开时双击条目不粘贴（用户报障，待复现单开修复，不 block 本版）。

## v0.10.21 — 定位分级回退 + 企业微信副屏锚点（2026-10-28）

真光标拿不到时，全应用统一分级回退（主窗行内同一套）：
点击（同窗 60s 窗内）→ 窗内鼠标（窗外不认）→ 前台窗几何 →
同屏 60s 记忆点（行内不用）→ 本屏工作区中心（不再写死主屏点）。
删掉 stale 鼠标记忆、无门槛鼠标、无门槛记忆点三个坑。

企业微信（32 位 Qt，副屏无 TSF 文档，只能回退）：
点击落点顺序提到几何之前，框外点击不再把弹窗钉走；
回退锚点钉首行文本（x 跟框内点击、无则行首），与主屏真 caret 贴行一致。
微信同理加框内点击优先。注入端加无焦点文档枚举（副屏实测只剩空壳，
此路不通，仅作诊断与它用）。

## v0.10.20 — 行内补全位置跟随光标（2026-10-27）

修「触发过一次后，很长一段后面的输出都是上次的位置」：行内走专用的新鲜
定位链路，跳过 30 秒插入点缓存（cached_caret_fast / cached_caret）与上次锚点
回退，拿不到真 caret 就回退鼠标；打字过程中 700ms 节流跟随一次。

## v0.10.19 — 行内补全只保留 Tab 确认（2026-10-27）

回车确认在聊天框（回车=发送）与输入法选词（回车=确认候选）里会搅烂输入，
改回 Tab 唯一补全，回车永远原生放行并顺手关窗。

## v0.10.18 — 修复静默安装包拉起后无声退出（2026-10-27）

应用内「下载并安装」走到「下载完成，正在安装」后程序退出、安装包却没动静。
根因：拉起安装器后 sleep 300ms 才退，这 300ms 里单实例互斥体还占着，正好撞上
安装器的 AppMutex 检查，Restart Manager 关不掉“还在跑的自己”便静默中止
（/SUPPRESSMSGBOXES）。修法：拉起后立刻退出，把干净的互斥体留给安装器；
安装加 `/LOG` 落盘（`%TEMP%\clipx-update\setup-<ver>.log`），以后静默失败直接看日志。

## v0.10.17 — 更新下载改走 curl（2026-10-27）

Windows 更新下载从 PowerShell `HttpClient` 改走系统自带 `curl.exe`
（Win10 1803+ 内置，和其它软件的更新器同一起跑线：HTTP/2、Happy Eyeballs、
`--retry 2` 自动重试、失败原因直接取 curl stderr 尾部上报）。

背景：0.10.15 及之前报的「下载失败：网络中断或磁盘写入被拒」是句笼统话，
实测同机同目录同 URL 用更新器原脚本能一次下完——旧栈（强制 TLS 1.2、无
v4/v6 快速回退、无重试）在部分网络下会被 reset，而浏览器/curl 不受影响。
换栈之后，失败会直接显示 curl 的真实原因，不再猜。

## v0.10.16 — 行内补全 Inline Suggest（实验性，默认关）（2026-10-27）

任意应用打字时光标旁跟随小窗，收藏优先、其次常用，`Tab`/回车补全选中。
截图里的 `chaoji` → 邮箱就是这个功能。

- 触发：连续 `[a-zA-Z0-9@._/-]` 达触发长度（默认 3）；空格/标点/切窗口/修饰组合重置
- 排序：收藏置顶，其次 `use_count` 加权 + 最近（粘贴触顶时 `use_count + 1`）
- 不打扰：密码框、控制台/终端（TUI）、输入法组字中、自家窗口永不触发
- 执行：删 N 个已键入字符 → 原子写剪贴板 → 模拟粘贴（Electron 宿主多等 60ms，防异步 IPC 撞车）
- 不抢焦点：小窗 `NOACTIVATE` 常驻；show → position → apply_style 与主窗同序；
  存量更新只换内容跟位置，不再跑全量光标探测（注入冷启动 600ms + UIA 250ms 跑在 UI 线程上
  会把 Electron 宿主卡死——切窗口后无法输入的根因）
- 配置：设置 → 高级页 → 「行内补全（实验性）」开关 + 触发长度 + 候选条数
- 存储：schema v8→v9（`entries.use_count`；`search_inline` 前缀优先）

同版另含：Win+V 替换不再动 `EnableClipboardHistory` 注册表（只钩子吞键，两边共存；
退出即清空旧记录、cbdhsvc 重载体感差、与启动回补互斥）；系统剪贴板历史启动回补
（Win+V 里有、库里没有的文本条目补回）；快速查找本地命中就地导航（含桌面 DefView
选中）；更新下载失败回显具体原因。

## v0.10.15 — 安装包不再被占用的 DLL 卡住（2026-10-27）

实测报障：装 0.10.14 时 `ClipboardXShellNavigate.dll` 报
"DeleteFile failed; code 5"，只能取消。根因：该 DLL 被注入到资源管理器与各类
「打开/保存」对话框进程里，Restart Manager 关不掉这些宿主（关了等于杀用户应用），
而脚本里没有任何 `restartreplace`，只能硬报错。

三处修法（`scripts/clipx.iss`）：

| 项 | 改法 | 理由 |
|---|---|---|
| 四个二进制条目加 `restartreplace`（DLL 兼 `uninsrestartdelete`） | 占着就转重启后替换 | 不再有 code 5 硬错；pending 期间新 clipx 注入的仍是旧 DLL，功能不断 |
| `AppMutex=clipx-single-instance` | 与 `main.rs` 单实例互斥体同名 | 安装前自动处理正在跑的 clipx，不用手动退托盘 |
| `[Code] PrepareToInstall` 预杀 | `taskkill` 自家两个进程名 | 补 AppMutex/RM 看不到的提权实例与 WPF 遗留进程；不碰宿主应用 |

## v0.10.14 — 快速查找默认跟随鼠标（2026-10-27）

### 一、资源管理器键入呼出的弹窗默认跟鼠标

此前快速查找浮层恒贴资源管理器窗口右侧（`position_near_explorer`），大屏/宽窗口下
视线要横跨整个窗口。现默认跟鼠标（`position_near_cursor`，与 FileJump 的 Mouse
模式同语义），可在设置 → 高级页 → 「弹窗跟随」切回「跟随资源管理器」（旧行为）。

实现：新增 `explorer_quickfind_follow_mode`（`Mouse` 默认 / `Explorer` 可配，
非法值归一回 Mouse），`QfState.follow_mouse` 经 `push_ui` 在两次定位调用处二选一；
桌面键入（frame=0）原先就回退到鼠标，行为不变。

### 二、FileJump 搜索行字符重叠

搜 `de` 这类命中父目录的查询时，次行（父目录+来源）与主行（名称）压在同一基线
上（用户截图实证）。根因：无命中分支用的 `visible: false` 在 Slint 布局里仍占位，
有命中时一行占了三行高度（主行 + 隐藏次行 + 高亮次行），在 36px 行高里被
`alignment: center` 挤叠。修法：`visible:` 改 `if` 条件创建（与主行/popup 一致）。
修复前后 `--snapshot` 对比验证。

## v0.10.13 — 落点跟随修正（2026-10-23）

v0.10.12 上线后实测两条反馈：「只有第一下是对的，后面位置都不会变了」、「偶尔极少
的情况会出现首次位置不对」。两条都是**落点**问题，与速度无关。

### 一、「只有第一下对」= 30 秒光标缓存抢在信标前面

v0.10.12 为绕开企业微信 1.9s 的慢链，把「30s 内复用上次插入点」放在信标之前。
32 位信标打通后这条成了反效果：TTL 内光标一移动，窗口就钉在老位置不动。

修法：**信标提到缓存之前**。信标 warm 路径只发一次请求/应答（几毫秒），没有理由
让陈旧缓存抢先；缓存降级为「信标拿不到的宿主」专用快速路径。

实测同一窗口依次点三处：`anchor=1064 → 1144 → 1240`，逐次跟随。

### 二、「偶尔首次不对」= 黑名单把「退化」错当失败

现场日志：`caret-miss(...uia:hwnd-focus-miss cls='Chrome_RenderWidgetHostHWND')>cursor`，
落点直接退到鼠标位置。

真因：信标在宿主里活着、也按时应答，但 `GetTextExt` 返回**高度 0 的退化矩形**
（焦点停在会话列表、图片预览时必然如此）。这段路径原先也记一次 fail，连续两次
就把该 pid 拉黑 **60 秒**——期间用户点回输入框，`measure` 直接
`skip (blacklisted)`，只吃 gui 假点；而企业微信这类 Qt 自绘宿主的 `rcCaret`
恒在输入框左侧、不随光标移动，于是「位置整段错」。

三处修法：

| 项 | 改前 | 改后 | 理由 |
|---|---|---|---|
| 退化矩形是否记账 | 记 fail | 记「通信正常」 | 能应答就证明注入成功、钩子活着；退化是宿主当前没有 TSF 文档，不是信道问题 |
| 冷却窗口 / 阈值 | 60s / 2 次 | **6s / 3 次** | 只对「连应答都没有」的真超时计数；信标是唯一像素级真值，长时间放弃等于落点不可信 |
| 首次装钩超时 | 400ms | **600ms** | 宿主 UI 线程被渲染/模态循环占住时 `PostThreadMessageW` 唤醒会晚到；正常路径注入+测量仅 110~130ms，此上界只在极端情况吃满 |

单测 `beacon_fail_policy_only_counts_real_timeouts` 锁死这条语义（退化任意多次不拉黑、
真超时到阈值才拉黑、成功一次立即解禁）。

### 三、诊断入口

新增 `clipx --caret-probe`：把 gui / imm / msaa / uia / cursor 每条分支的原始候选点与
可用性一次并列打印（含 `GUIThreadInfo` 原始 `rcCaret`、焦点窗口类名与矩形），用于现场
判定「哪条链短路了」。只读、不弹窗、不改状态。

## v0.10.12 — 秒搜 + 32 位宿主光标信标（2026-10-23）

用户诉求三条，前两条指向「慢」，第三条指向「不支持」：

1. 直接触发的搜索响应很慢、经常卡顿，而且**全盘结果不见了**（以前是「当前目录命中在前、
   全盘结果在后」）；
2. 引擎应可配置（默认 Everything，可切 FindX）；**两个都没装时也要能简单搜索**；
3. 企业微信呼出剪贴板延迟约 2 秒（位置是对的）；企业微信上传文件无法原生跳转。

### 一、搜索：每键固定白等 150ms → 跟手

| 症状 | 真因 | 修法 |
|---|---|---|
| 敲字一顿一顿 | 每个字符都新建线程 + `sleep(150ms)` 防抖；日志里 `dir_read` 恒为 150.0x ms，而真实读目录只需 0.2ms | 常驻单 worker + 覆盖式投递（`EV_SLOT` + `Condvar`），连击自动合并中间态，无固定延迟 |
| 全盘结果冲掉本地命中 | `FjEvResults` 的 retain 把 `Current` 来源除当前目录外全删，而当前目录的命中子项**也是** `Current` | 只清 `Everything｜Local`，本地保留 → 本地在前、全盘在后 |
| 第一屏慢半拍 | 读目录（`CreateRemoteThread` 注入）跑在按键路径上，会挂起宿主线程 | 移出按键路径，poll tick 每 700ms 后台回读缓存（`spawn_folder_read` + `AppEvt::FjFolder`） |
| 一次失败后长时间没结果 | 熔断 30s | 熔断 5s；查询超时 900ms → 400ms |

### 二、文件跳转交互

- **auto_sync 矫枉过正**：快速切换窗口后点「跳转窗口」，仍跳到最后一个路径。三处缺陷：
  本进程窗口被当成「离开」（新增 `window_is_own_process`）、`left_to` 只在首次离开时
  记录（改每次刷新）、无手动优先权（`last_manual_at` 1.5s 让位）。
- **列表有焦点时打字不触发搜索**：`FJ_TYPE_PASSTHROUGH` 只在命中编辑框时置 true、
  别处不复位 → 改双向显式赋值。
- **对话框意图分流**：新增 `DialogIntent::{Folders, Files}` —— 选文件夹时只搜文件夹；
  打开 / 保存 / 另存为时连文件一起搜，选中后定位到该文件（`locate_file`：跳父目录 +
  文件名框选中列表项）。
- 命中项的显示名拆「父目录 / 文件名」两段，超长用省略号保留命中片段而非截头。

### 三、Everything 链路：release 构建下 100% 超时

本版最贵的 bug。**debug 全通、release 全超时**（单查 2.16s Timeout）。诊断日志里
`wndproc: WM_COPYDATA dwData=1 cbData=324` 总出现在 `send TIMEOUT` **之后** —— 回执被
自己的消息泵饿死了：

- Everything 的同步回执经 `SendMessage` 投回**本窗口**，而原实现整段卡在
  `SendMessageTimeoutW` 里不泵消息；
- `is_filled()` 是普通内存读，被 LLVM 当成循环不变量外提，等待循环变成死等（release 才发作）。

修法：发送预算 120ms → 之后用 `MsgWaitForMultipleObjectsEx` 主动泵消息到 deadline；
填充标志改 `AtomicBool`；每次查询递增 token 区分迟到回执；`black_box` 防栈槽复用。

另一处冷启动 1.2 秒：布局探测用**空串**，而空串 = 全库 max=1，Everything 根本不回包，
每次都在等满 `PROBE_TIMEOUT` → 改关键词探测，并把探测超时提到 1200ms（只在启动跑一次并缓存）。

实测（`clipx --everything-query`，与打字走同一条路径）：

| 查询 | 改前 | 冷启动 | 热路径 |
|---|---|---|---|
| `ai-edu` | 1263ms | 78ms | **33.2ms** |
| `新建文件夹` | 1263ms | 41ms | **12.4ms** |
| `skills`（全库 1610） | 1263ms | 53ms | **24.5ms** |

### 四、引擎可选 + 无索引兜底

- 新增设置 `filejump_search_engine`（`Everything` 默认 / `FindX`），设置页「全盘搜索索引」
  循环切换并显示服务状态；非法值经 `normalize()` 回默认。
- `clipx-everything` 增 `Engine` 枚举与 `query_engine` / `warmup_engine` / `engine_available`；
  `Engine::Everything` 走 `query_official`（不碰同名兼容壳），`Engine::FindX` 走
  `\\.\pipe\findx2` JSON 行协议、失败回退官方布局。
- FindX 端点双层冷却：失败 10s、端点缺失 300s，避免每键试管道名；设置 JSON 用 `OnceLock` 缓存。
- **两个服务都没跑** → `deep_local_items` 内置递归兜底（深度 3 / 4000 节点 / 300ms 预算，
  跳过 `.git .svn .hg node_modules target $Recycle.Bin "System Volume Information"`，
  不追符号链接），命中标为新来源 `Local`（界面标签「本地」）。
- `Engine` 解析与设置回环有单测。

### 五、32 位宿主：光标信标与上传框跳转

企业微信这两条问题的根因都是「跨位数」，且都不是企业微信特例 —— WPS / 腾讯会议 / WeMail /
新东方浏览器等国产桌面软件大批是 32 位，同一批坑。

- **呼出延迟**：x64 clipx 无法给 32 位宿主装 `SetWindowsHookEx`（位数必须一致），
  过去这些进程直接跳过信标、每次呼出要走完整条启发式链。现在新增 x86 信标 DLL，
  由 clipx 远程注入 + 远程调用 `ClipxBeaconStart`，让 DLL 在宿主进程内自装钩子。
  顺带把黑名单检查提到注入之前（不再白花 130ms 重注入）。
- **上传框跳转**：`GetProcAddress(GetModuleHandleW("kernel32.dll"), "LoadLibraryW")`
  在 64 位进程里拿到的是 64 位地址，投进 32 位进程后线程跳到无效地址、退出码 0
  （`browse_object_inject: LoadLibraryW 远端失败 ret=0`）。改为按目标架构取
  `SysWOW64\kernel32.dll` 的导出 RVA + 目标进程 32 位 kernel32 基址。

### 实现要点（32 位信标踩坑记录）

- **钩子「装成功但永不回调」**：`CreateRemoteThread` 的线程没有窗口/desktop 关联，
  在它上面装钩子会返回合法句柄但钩子链挂不上。正解是 DLL 里另起钩子线程：
  先 `CreateWindowExW(HWND_MESSAGE)` 拿 desktop 关联，再装钩子，最后跑消息循环。
  `hMod` 传 DLL 的 `HINSTANCE`（传 NULL 反而静默失效，与文档表述不一致）。
- 32 位宿主首次注入约 110–130ms，10 分钟内复用；测量失败自动作废缓存并回落
  `caret:gui`，不拖慢热路径。

### 构建与分发

- 新增 `scripts/build_beacon.ps1`（双位数构建；DLL 被占用时改名回退）。
- `release.yml` 增加 i686 target 构建、改名归集与产物校验。
- `clipx.iss` 打包 `clipx_caret_beacon32.dll`。
- `register_beacon_hklm.bat` 同步注册 `WOW6432Node\Classes\CLSID`（路线甲备用）。
- 新增诊断入口：`crates/clipx-everything/examples/probe.rs`（Everything 计时/布局）、
  `crates/clipx-filejump/examples/inject_probe.rs`（跨位数 DLL 注入）、
  `crates/clipx-tsf/examples/{host32,hooktest32}.rs`（可控 32 位 TSF 宿主，回归用）。

### 遗留

- **真实 32 位宿主端到端待复测**：链路已在本机验证到 `inject hook: request_seq=… ->
  measuring`，最后一步 `GetFocus` 需要真宿主在前台且有 TSF 焦点。需重启一次
  企业微信（旧 DLL 被已加载进程锁定）。

## v0.10.11 — TSF 光标信标：像素级呼出定位（2026-10-22）

用户诉求：**剪贴板面板呼出位置精确跟随输入光标**，尤其 Electron 类应用（WorkBuddy / Edge / Cursor 等）。此前定位链靠 UIA / IMM / MSAA 启发式，在 Electron 上一直不准。

### 架构：路线乙（DLL 注入），路线甲（TSF profile）废弃

调研了微信输入法悬浮框的实现（TSF TIP，`wetype_tip.dll` 注入宿主进程）。两条路线：

- **路线甲**（注册成 TSF TIP profile）：实测**不可行** —— ① profile 切换会销毁/重建 TIP 实例，微信输入法的中/英态（存在自己实例内存里）被重置回出厂默认英文，各输入法快捷键不同无法还原；② FORSESSION 只覆盖已有线程，新起进程不加载信标，`measure: thread mgr has no focus` 反复出现，测量从未成功过一次。
- **路线乙**（DLL 注入 + 宿主线程内自主测量）：**已定案** —— 全程不碰 profile / keyboard openclose，输入法零干扰；`SetWindowsHookExW(WH_GETMESSAGE)` 挂目标 UI 线程（非 `CreateRemoteThread`——TSF 的 `ITfThreadMgr` 线程绑定，远程新线程上拿不到焦点），钩子回调内 `GetFocus → GetBase → RequestEditSession → GetTextExt` 拿真 caret。

### 实现

- 新 crate `clipx-tsf`：信标 DLL（cdylib），导出 `ClipxCaretHookProc`（WH_GETMESSAGE 回调）；只在共享内存有 pending 请求时测一次，其余纯 `CallNextHookEx` 透传。**不碰 profile、不动 keyboard openclose、不注册 HKLM。**
- `clipx-core/src/tsf_caret.rs`：共享内存协议 v2 纯 Rust 解析器（64 槽环形结果 + 控制块 request/ack），9 个单测。
- `clipx-app/src/tsf_inject.rs`：注入器 —— 找焦点线程 → `LoadLibraryW` + `GetProcAddress` → `SetWindowsHookExW` → `PostThreadMessageW(WM_NULL)` 唤醒 → 等结果。**钩子驻留 5 秒**（同应用连续呼出不重复装钩，解决"首次慢"）+ **自适应超时**（冷 400ms / 热 80ms，解决"偶发失效"）。
- `win_popup.rs::caret_screen_point_dbg()`：信标分支优先（最前），拿不到回落老链路。**WorkBuddy 特判改为先试注入**（9/22 老策略"输入框居中"降为兜底）。
- 自检命令：`clipx.exe --beacon-inject [pid]`、`--beacon-status`、`--beacon-activate`、`--beacon-probe-cycle`。
- 测试脚本：`scripts/inject_selftest.py` / `inject_accuracy.py` / `inject_electron_test.py` / `ime_state_test.py`。

### 实测数据（本机 2026-10-22）

| 目标 | 结果 | 耗时 |
|---|---|---|
| 记事本 | `rect=(3655,203,3656,223)`，与 `GetGUIThreadInfo.rcCaret` **四边偏差全 0** | 5.7ms |
| WorkBuddy（Electron） | `workbuddy:tsf:inject`，`MEASURED rect=(1326,1524)-(1326,1564)` | ~2ms |
| Edge（Chromium） | `caret:tsf:inject` 命中 | ~1ms |
| 微信 Weixin.exe | `MEASURED rect=(3572,830)-(3589,847)` | 9.2ms |
| WeChatAppEx（Chromium 容器） | 非 TSF 宿主，优雅降级 | — |
| **注入前后 profile** | **均为微信输入法 `86598FB9…` / `0x0804`，完全一致** | — |

### 修掉的两个真 bug

1. **零宽 caret 被 `sane()` 误拒**：折叠选区 `GetTextExt` 常给 `left == right`（光标是竖线），原 `w > 0` 一律拒。改 `w >= 0`，高度当硬指标。单测 `accepts_zero_width_caret`。
2. **`request_seq` 跨进程撞车**：clipx 进程内静态变量每次重启从 1 开始，上次残留 `ack=1` 会吞掉本次请求。改为以共享内存已有值为基准取大者，跨进程单调递增。

## v0.10.10 — 修弹窗「所有按键监听失效」（2026-10-13）

用户报障（2026-10-09）：**弹窗 Shift+方向键多选后，回车/其他按键全部失效，没法粘贴、检索，
似乎所有按键监听都失效了**。`pos_debug.log` 留下一串 2~10 秒间隔的反复 show 记录——热键
（Alt+\`）一切照旧、死的只是普通键，说明逻辑线程活着、死的是键盘钩子的翻译链路。

### 根因：Alt armed 位跨会话残留，吞掉了「系统见过 keydown」的 Alt↑

用户呼出热键是 **Alt+\`**，完整的自循环（每次「Alt+\` 隐藏 → Alt+\` 呼出」必然触发）：

1. **隐藏时**：弹窗还可见，Alt↓ 先到 → `handle_alt_down` 吞掉并置 `ALT_ARMED`；`\``↓ →
   Toggle → 隐藏；Alt↑ 到达时弹窗已隐藏 → `handle_alt_up` 有可见性门不消费 →
   **`ALT_ARMED` 跨会话残留为 true**。
2. **下次呼出时**：Alt↓ 在隐藏态正常放行（**系统记下了 Alt 按下**）；`\``↓ → 弹窗显示；
   Alt↑ 到达时弹窗已可见 → `handle_alt_up` 读到残留的 armed → **把 Alt↑ 吞掉** →
   **系统永远收不到 Alt 的 keyup，`GetAsyncKeyState(VK_MENU)` 卡在按下**。
3. 从此 `translate()` 里 `ctrl_or_alt_or_win_down()` 恒真 → 所有普通键（字符/回车/Esc/方向键）
   返回 None **放行给前台应用**——打字不检索、回车不粘贴、Esc 关不掉弹窗；唯独精确热键组合
   （Alt+\` 等）在放行判定**之前**匹配，一切照旧——所以用户能反复呼出/隐藏自救，且每次隐藏
   又武装一次、下次呼出再次卡死，**自循环**。多选细节：卡死态下 Shift+↓ 同样被放行，
   在 Cursor 里变成编辑器选文本，用户感知为「多选后失效」。

教训：**吞键的不变量是「吞了 keydown 就必须吞对应的 keyup」**；「单击修饰键」类 armed/combo
状态是**会话态**，必须随弹窗显隐切换清零，否则下一次会话会拿旧状态吞一个系统见过的 keyup，
打破不变量、让系统键位状态单边残缺。

### 修复与保险网

- **根因**：`set_visible()` 显隐切换时 `clear_alt_tap_state()`——armed/combo 不跨会话存活
  （`keyboard_hook.rs`）。回归测试 `alt_armed_does_not_survive_visibility_transition`
  固化旧复现路径。
- **保险网**：新增 `heal_stuck_modifiers()`（`show_popup` + 30s 看门狗调用，**绝不在钩子
  回调里跑**——SendInput 会顶 LL 钩子 300ms 硬超时）：双向核对「系统物理态 vs 钩子记账位」，
  不一致就注入 keyup / 清记账位。`reinstall()` 的毫秒级无钩间隙同样会丢修饰键 keyup
  （记账位或系统态单边卡住，症状同上），靠这个自愈兜底；Win 家族在 Shell 前台时跳过注入
  （会切换开始菜单，对齐 `inject_win_keyup_reset` 的取舍）。
- 完整根因链与「多选后失效」的表象解释登记在 CLAUDE.md「输入与检索陷阱」#15。

## v0.10.9 — 检索提速与批量粘贴可靠性（2026-09-24）

两处用户报障：**批量粘贴在 Cursor 的输入框里时好时坏**、**剪贴板搜索卡顿（首次尤甚）**。
五处根因都不在「用法」，而在移植时丢掉的细节、以及移植后顺手扩大的判定。

### 检索提速：拼音列从图片表里搬出来（本机 47ms → 3~5ms）

`payloads` 与 `image_blob` 同居（本机 111MB 库 / 7228 条，其中 image_blob 53MB）。检索里的
`p.pinyin_blob LIKE '%词%'` 是前导通配、用不上索引，必然全表扫 —— 每行还要跨溢出页取记录。
分段实测（同库同词）：

| 片段 | 耗时 |
|------|------|
| `entries.preview LIKE` | 3~10ms |
| `payloads.pinyin_blob LIKE`（JOIN payloads） | **73~95ms** |
| `entries_fts MATCH` | 0.5~3ms |
| 同一份数据放进只含两列的窄表 | **2~3ms** |

于是 `SCHEMA_VERSION` 7 → 8，新增窄表 `payload_search(entry_id, pinyin_blob)`，检索改走它；
`payloads` 上挂三个触发器（INSERT / `UPDATE OF pinyin_blob` / DELETE）自动同步，
**9 处写入点一行都没改**。深搜（`full_text` / `ocr_text`）仍回 `payloads`，只有 `deep = true` 才 JOIN。

- 真实库端到端（`migration_on_real_db` 自检）：迁移 + 打开 **63.8ms**、首次搜索 **7.3ms**、二次 **5.4ms**。
- 语义未变：同一组关键词优化前后的命中行数逐条一致（46/12/200/192/200）。
- 「首次特别卡」= 冷缓存下首次要读那 63MB 的 payloads；不再走它之后这段代价直接消失。

### 迁移不再重建 FTS（升级不再卡启动）

原迁移每次升级都 `DROP` + 重建 `entries_fts` 并逐行重算拼音 —— 那只有 v1/v2 → v3（加
`pinyin_blob` 列）那次需要。现改为按需执行：111MB 生产库上这是「秒级同步阻塞」与「63.8ms」的
差别，而它跑在 `Store::open` 的同步路径里 = 用户看到的是启动卡住。

### 修：批量粘贴在 Cursor 等 Electron 应用里「有概率粘不出内容」

文本写剪贴板改为**单次 `OpenClipboard` 周期内清空 + 写入**，失败做**真实等待**的重试
（20 × 15ms ≈ 300ms）。旧实现两处问题：

1. clipboard-rs 的 `clear()` + `set_text()` 是两次独立 `OpenClipboard` —— clear 成功而 set 失败时，
   剪贴板被留成**空的**；
2. 它的重试（clipboard-win `new_attempts(10)`）每次失败只 `Sleep(0)`：让出时间片、不等待，
   争抢下 10 次重试在微秒内跑完，**等于没有重试**。WPF 老版用的 WinForms `Clipboard.SetText`
   是 10 次 × 100ms 的真实等待 —— 同一个目标应用在老版贴得上、在 clipx 时好时坏，差异就在这。

Electron（Cursor / VS Code）的粘贴走异步 IPC，读剪贴板的时刻会落在我们「松开粘贴键即写回」
之后，两个进程 OpenClipboard 重叠的概率远高于原生应用。富文本（CF_HTML）保留 clipboard-rs
的头部生成，补上同样的真实重试。

### 修：批量推进的触发判定（「时好时坏」的另一半根因）

批量队列的推进靠监听目标应用里的 Ctrl+V / Shift+Insert **松键**。旧实现在**松键那一刻
现读物理键态**（`GetAsyncKeyState`）判断修饰键，两个问题：

1. **松键顺序**：用户把 Ctrl 比 V 先松开（连着快按时很常见，先后由硬件顺序决定）→ 那一次
   判定为「不是 Ctrl+V」→ **丢一次推进**：队列不动、剪贴板还是上一条。
2. **违反本文件既定策略**：`keyboard_hook.rs` 文件头写着「不信 `GetAsyncKeyState`，只信
   自记账位」—— 因为被钩子吞掉的键不进系统输入队列，物理键态会停在过期值（同一机制造成过
   「Alt 呼出热键匹配失败」的实测 bug）。而面板可见时 Alt 的按下/抬起正好会被吞。

改为**按下时武装、松开时只看武装位**：修饰键一律取自记账位（`CTRL_HELD`/`ALT_HELD`/`SHIFT_HELD`），
松键顺序不再影响结果。裸 `v`、`Shift+V`、`Ctrl+Shift+Insert` 都不武装 —— 在目标输入框里打字
不会误推进队列。新增纯函数单测 `paste_advance_arms_only_for_bare_paste_combos`。

### 修：Cursor / VS Code 不再被当成终端（收回 `9ae9c09` 的顺手扩大）

`is_terminal_process_name` 里有 `cursor` / `code` / `code - insiders`（`9ae9c09` 与一批 SSH
客户端一起加的，WPF 老版的 `PasteTargetHeuristics` **没有**）。判定只看「顶层窗口所属进程名」，
而 Electron 编辑器的集成终端是画在**主窗口**里的（没有独立 HWND）—— 于是整个编辑器 / 对话输入框
都被判成终端：用户配置的 Ctrl+V 被换成 Shift+Insert，文本还被去掉 CR。

而 VS Code 官方文档写明：**Windows 下集成终端的复制粘贴就是 Ctrl+C / Ctrl+V**（只有 Linux 是
Ctrl+Shift+V）。也就是说这三项既没必要也有害，属相对 WPF 的回归，本版收回（真实终端类
`ConsoleWindowClass`/`CASCADIA_*` 与 `cmd`/`pwsh`/`conhost`/`mintty`/`wezterm-gui` 等一律保留）。

> 取舍：收回后，在 Cursor 内嵌 WSL/Linux PTY 里贴多行文本不再自动去 CR（可能显示 `^M`）。
> 这是「无法从 HWND 区分编辑器与集成终端」的必然代价；真遇到再加按应用的强制终端规则。

### 可观测性：粘贴失败不再静默

单条粘贴失败 → 可见提示；批量推进失败 → `Data/batch_paste.log`。此前批量失败只回滚队列、
不留任何痕，用户只能凭体感描述「时好时坏」。

### 自检

- `CLIPX_MIGRATE_PROBE=<库副本> cargo test -p clipx-store migration_on_real_db -- --ignored`：
  真实库上的迁移 + 检索计时。
- `cargo test -p clipx-app write_text_survives_contention -- --ignored`：剪贴板被占用时写入仍成功。
  ⚠️ 必须在**能访问剪贴板的宿主机**上跑 —— 工具宿主沙箱内 `OpenClipboard` 直接 `ERROR_ACCESS_DENIED(5)`。
- 新增 `v7_to_v8_migration_builds_search_table_and_keeps_triggers` 迁移测试（含触发器同步）。
- 新增 `paste_advance_arms_only_for_bare_paste_combos`（批量推进的触发判定纯函数单测）与
  `terminal_class_and_process` 更新（Cursor / VS Code 不属于终端）。

### 修：非 Windows 的测试目标编译不过（CI 自 09-22 起红了三轮）

`legacy_wpf::log()` 是跨平台 `pub fn`，却无条件调用 Windows 专有的 `win_popup::write_data_log`
→ ubuntu / macOS 的 test job 报 `E0425: cannot find function write_data_log`。本机 `cargo check`
是 Windows target，看不见。同目录的 `append_debug_log` / `resolve_popup_anchor` / `fg_debug` 早有
`#[cfg(not(windows))]` 存根，这个当初漏了 —— 补上即可（`write_data_log` 落 `Data/` 只对
Windows 有意义，非 Windows 空实现符合语义）。

## v0.10.9 — 呼出定位三修 + Win+V 副作用（2026-09-22，同版本一并发布）

三处用户报障，一句话概括：**WorkBuddy 弹窗被今天新加的 caret2 带偏、Win+V 注入的
Escape 打到目标应用、开始菜单盖住弹窗**。

### 修：WorkBuddy 弹窗回退到「输入框上方居中」

`b94d7dc` 把 caret2 的插入框改成以光标为对称心的 ±380 假框，用户实测「更不好用了，
不如恢复输入框上方居中」。两处问题：

- **横向随光标抖**：假框中心 = 光标位置，再 `x = bl + (bw-pw)/2` 居中 → 弹窗整体
  跟着光标横移，视觉上「飘」。
- **跨屏错屏**（根因）：`bx0 = (pt.0-380).max(fg.0+8)` 用**前台窗左边界**（跨屏物理
  坐标）做 clamp，而 `popup_rect_on_box` 的 work 是按**锚点**取的屏。两者坐标系不
  一致时弹窗被甩到错误屏——`pos_debug.log` 实锤 `anchor=(2875,884)` 却算出
  `rect=(1976,0,904x1184)`（主屏右端，而 WorkBuddy 在副屏）。

改法：WorkBuddy 分支**不再走 caret2**（`uia_composer_box` 新增 `prefer_caret` 参数，
WorkBuddy 传 `false`），始终锚定 UIA 拿到的输入框 BBox（拿不到则几何估），弹窗水平
居中于输入框、垂直放其上/下——与 WPF `popup_rect_on_box` 语义一致。**跟光标走只保留
给未特判的应用**（微信仍走 caret/gui 路径）。

同时修通用跨屏 bug：`popup_rect` 的 `PLACE_ON_BOX` 分支改为**按输入框中心重新取
屏与 DPI**，不再沿用锚点屏。

### 修：Win+V 注入的 Escape 打到目标应用 + 开始菜单被收起

`intercept_win_v` 在拦截 Win+V 后、吞掉 Win KeyUp 时，会注入 `Escape + Escape抬 +
合成 Win抬`。两层问题：

1. Escape 本是「关掉可能闪出的开始菜单」，但**无条件发出**时会打到当前前台应用
   （WorkBuddy/微信等 Electron/Chromium 宿主）：裸 Escape 可能让输入框失焦、
   触发取消/关闭——用户报的「触发其他奇怪的快捷键」与「唤醒后可能丢焦点」。
   第一版改为**只在 Shell 前台时才补发 Escape**。
2. 用户复测又发现新问题：**开始菜单开着时按 Win+V 呼出剪贴板，松 Win 就把菜单收起来**。
   复盘定位到根因：**任何** Win keyup 到达系统（放行真实事件、或注入合成事件）都会被
   Shell 判为「Win 单按」→ **切换开始菜单**；而此前注入的 Escape 更是直接关菜单的键。

**最终方案**：Shell 前台（开始菜单/搜索正开着）时，**吞掉 Win KeyUp 且不注入任何键**
—— 系统收不到 Win up，菜单纹丝不动。非 Shell 前台才注入合成 Win KeyUp 重置「Win
卡住」状态。

**已知代价（登记 ROADMAP 遗留 #20）**：Shell 前台这条路吞了 Win up，系统会认为 Win
仍按着，**下次按 Win 可能需要按两下**。这是「保住菜单」与「Win 状态干净」的取舍；
若实测难以接受，改上「Win keydown 补配对」方案（复杂、需实测）。

注入动作**移到独立线程**：`SendInput` 前的 30ms 等待若留在低级键盘钩子回调里，
会卡住整个系统键盘（钩子 ~300ms 硬超时），对齐 `18924c5` 把钩子搬专用线程的教训。

日志 `Data/winv_debug.log` 每行带 `shell_open` 与最终动作（`swallow-no-inject` /
`swallow+inject`），便于真机对照。

### 加：开始菜单/搜索前台时固定定位 + 尽量插到 Shell 之上

开始菜单是无边框居中全屏浮层，Win11 还把它放在更高 Z 带，弹窗跟光标放必被盖。
移植 WPF 两条对策：

- `is_shell_foreground()`：认 `StartMenuExperienceHost` / `SearchHost` /
  `ShellExperienceHost` / `ShellHost`；`explorer.exe` 需再看类名（只认 WinUI
  `Windows.UI.Core.CoreWindow`，**不把 CabinetWClass 文件窗口误判成 Shell**）。
- Shell 前台 → `resolve_popup_anchor` 走 `shell-workarea` 分支：固定到当前显示器
  工作区左上 + 16px（WPF `PositionPopupFixedShellWorkArea`），重叠面积最小。
- `commit_hwnd_placement`：Shell 前台时先置 TOPMOST，再把本窗插到 Shell 根窗口之上
  （`SetWindowPos(insertAfter=GetAncestor(fg, GA_ROOT))`，对齐 WPF
  `ApplyShellForegroundZOrderFix`）——Win11 更高 Z 带下用户态压不过，属尽力而为。

### 加：自检注入口

- `--shell-demo`：强制「Shell 前台」形态（`set_shell_demo(true)`），呼出后
  `pos_debug.log` 应记 `branch=shell-workarea`，配 `--snapshot` 拍渲染。
- Win+V 拦截/注入全程写 `Data/winv_debug.log`（一次性低频动作恒留痕）。

## 未发版 — 老版 WPF 用户迁移收尾（2026-09-22）

### 加：检测老版 ClipboardX（安装 / 数据 / 运行 / 自启）

clipx 首启会自动导入老版历史（`wpf_import.rs`），但**老版程序本身还在跑**：
两套剪贴板监听并行、热键相撞、历史双写分叉。此前没有任何提示，用户不知道
「老版可以退休了」。

新模块 `legacy_wpf.rs` 做四路探测：

- **装过没**：按用户安装目录 `%LocalAppData%\Programs\ClipboardX` 探主程序
- **有数据没**：数据根 `%LocalAppData%\ClipboardX\clipboard_history.db`
- **在跑没**：`OpenMutexW` 探三个 flavor 的互斥体（`ClipboardX_F7A2E9B0` 等）
- **还自启没**：HKCU Run 值 `ClipboardX`/`ClipboardManager` + 登录计划任务
  `ClipboardX_AutoStart`（含 Dev 变体 `ClipboardX_AutoStart_Dev`）

探测放后台线程（读注册表 + 查计划任务 + 探互斥体，别卡启动），结论无条件写入
`Data/wpf_import.log`。**迁移是一次性动作，事后必须能查到「检测跑没跑、结论是什么」**。

### 加：「设置 → 关于」老版迁移卡片 + 一键停用自启

检测到「仍在自启」或「正在运行」时，关于页出现「老版 ClipboardX 迁移收尾」卡片，
提供「停用老版开机自启」按钮，并写明停用范围与卸载注意事项。

**停用只删自启项，绝不动程序目录与数据目录**——历史库要留着让用户确认迁移无误后
自行卸载。卡片里给全了关键警告：老版卸载向导选「是」会**递归删掉历史库**，
必须先确认导入、再卸载、且选「否」。

结果如实分项报告（不再只报「已完成」）：成功删掉的 Run 值与任务名逐条列出，
失败项带原文。老版管理员模式注册的任务是 `RunLevel=HighestAvailable`，
**普通权限删不掉**（`schtasks` 返回「拒绝访问」），此时给出可操作指引
（以管理员身份重启 clipx 后重试，或运行老版卸载程序）并**保留按钮**供重试，
不假装已解决。

### 修：`schtasks` 的中文错误信息变成一串 `?`

控制台程序输出的是 OEM 代码页（简中 Windows 上是 GBK）字节，此前用
`from_utf8_lossy` 直解，错误信息全废成 `??????`。新增 `decode_oem()`
（`MultiByteToWideChar` + `CP_OEMCP`）按系统代码页解码，并把「拒绝访问」
归一成「需管理员权限」。配套在 `clipx-app` 打开 `Win32_Globalization` feature。

### 加：迁移动作无条件落盘（不受 `CLIPX_DEBUG` 门控）

`append_debug_log` 未设环境变量时静默不写——迁移这类**一次性低频动作**必须恒留痕。
新增 `win_popup::write_data_log`（pub、无条件），`legacy_wpf::log` 走它。

## 未发版 — FIFO/LIFO 批量模式收尾（2026-09-22）

### 修：托盘图标丢掉了 F/L 字母，批量模式在托盘上分不出来

盘点批量模式现状时发现：clipx 从 WPF 移植 `TrayIconSvg` 时**只搬了配色、丢了字母**。

- WPF 原版（`clipboard/Media/TrayIconSvg.cs:45 CreateIcon`）在 FIFO 图标上叠一个 **"F"**、
  LIFO 叠 **"L"**，普通模式不叠 —— 而 clipx 的 `tray_glyph_for_mode` 只按亮度把
  `assets/tray.png` 重上色。青/蓝/琥珀三色在 16px 托盘尺寸下，**浅色任务栏上蓝与青几乎分不开**，
  字母才是最有效的那一档区分。
- 现按 WPF 规格补上：`tray_mode_palette` 给出「主色 + 浅条 + 字母」三元组，
  `draw_icon_letter` 用 5×7 点阵叠字（小尺寸下比矢量字体锐利），落点对齐 WPF 的
  `DrawString` 归一化坐标 **(0.583, 0.577)**。

### 修：批量胶囊不跟批次模式变色，与托盘不同步

底栏/表头的批量胶囊（`UiPill filled:true`）背景恒为 `Theme.accent`（青绿 `#139493`），
模式切到 FIFO/LIFO 时**托盘已变色、胶囊还是青绿**。现补 `Theme.batch-accent` /
`batch-accent-hover` 两个色位（由 `paint_theme` 按当前模式下发），`UiPill` 新增
`mode-tinted` 开关，批量胶囊置 true。其余胶囊保持青绿——它们跟的是品牌色，不是模式色。

### 加：`--batch-demo <off|fifo|lifo>` 自检开关

批次模式的可见差异分散在三处（托盘图标 F/L、批量胶囊配色、列表选中行配色），且都要求
「模式已切 + 队列非空」。不注入就只能连按热键手操，拍不稳也无法回归。
新开关一次把模式与队列（3 条）摆好，供 `--snapshot` 覆盖三种形态。

### 加：批次模式单测（此前为 0 覆盖）

`logic.rs` 测试模块原有 33 个用例，**batch 相关一个都没有**。现补 9 个纯逻辑用例
（三态循环、FIFO 尾插/LIFO 头插、去重移位、队首不变式、队首校验三重条件、
队列置顶排序及其跳过条件、胶囊文案、demo 注入），另加固有序/乱序队列的边界。
配套把入队/校验/排序抽成纯函数（`push_batch_queue` / `batch_head_ok` /
`reorder_queue_first_by` / `batch_label_for`），不必为测一个顺序去搭整个 `State`。

### 加：`dump_tray_icons` 手动自检（`#[ignore]`）

`cargo test -p clipx-app dump_tray_icons -- --ignored --nocapture` 把三种模式的托盘图标
落盘到 `target/tray-icon-{off,fifo,lifo}.png`。GUI 快照需要真实窗口站（工具宿主里跑不了），
这条走纯计算路径，无 GUI 依赖。生产与自检共用 `colorize_tray`，免得自检图与实际托盘图分叉。

### 更正：上一轮盘点里「Lifo 浅色 selected 饱和度偏弱」是错的

实测三模式浅色 selected 饱和度为 Off 0.26 / Fifo 0.34 / **Lifo 0.34**（与 Fifo 相同），
并非 Lifo 独弱；两两对比度 1.09–1.21 偏低是**三色共有的**、源于 WPF 规格的 10:15 混色
（本就大量向浅底色靠）。这属于规格如此，**不改** —— 改了就是无理由偏离 WPF。

## v0.10.8 — 更新中心重做（2026-09-21）

### 修：更新功能整体重做 —— 「能检测到新版本，但整个更新流程不可用」

用户报告的七条症状，逐条对应到真因（更新引擎 `update.rs` 的检查 / 下载 / 安装本身是完整的，
缺的是 **UI 状态机**）：

| 症状 | 真因 | 修法 |
|---|---|---|
| 提示「托盘右键 → 下载并安装更新」，但托盘根本没这一项 | 文案没跟 v0.10.6 托盘瘦身同步 | `UpdateAvailable` 文案改为指向「设置 → 关于」 |
| 「下载并安装」按钮恒存在，点了没反应 | 按钮静态无条件渲染，没有状态门控 | 加 `update-available` 状态，**仅在有新版时出现** |
| 提示是红框「错误」样式 | `set_notice` 把普通消息写进了 `error` 字段 | 拆成 `error`（红，校验失败）与 `notice`（中性，状态播报）两条独立展示位 |
| 找不到「自动检测更新 / 自动更新」开关 | 开关原在「常规」页，关于页没有 | 两个开关**集中到关于页「更新」区** |
| 看不到任何检查 / 下载进度 | 进度只走 2 秒自动收起的右下角提示条，不落设置窗 | 状态行 + 进度条落进关于页，`progress < 0` 走不确定态 |
| 无通知、无提醒 | 部分终态（已是最新 / 检查失败）静默返回 | 一律经 `push_update_state()` 回投状态区与提示条 |
| 改「启动时检查更新」开关不生效 | 检查只在 `main.rs` 启动时读一次 | 保存时记住改动前的值，「关→开」时立刻补跑一次 |

- **关于页（page 5）重做为「更新中心」**：状态行（一句话说清当前处于什么状态）+ 进度条 +
  「检查更新」（进行中变「更新中…」并禁用，避免并发重入）+「下载并安装」（仅新版时出现）+
  「下载页」/「项目主页」+ 两个开关 + 说明文字
- `UiBtn` 新增 `enabled` 属性（禁用态压暗为 0.45 透明度、不响应点击、不显示 hover）
- **事件通道分离**：`AppEvt::UpdateProgress` 增加 `done: bool` 显式标记终态（终态时按钮恢复
  可点、进度条收起）。OCR 拓展包下载原先蹭这条通道发，会被显示成「正在更新」并顺带禁用更新
  按钮 —— 改为独立的 `AppEvt::PackNotice { text, warn }`
- **`--settings-update-demo <state>` 自检开关**：注入关于页「更新」区形态
  （`idle` / `checking` / `downloading` / `downloading-nolen` / `available` / `failed`）。
  更新 UI 有 5 种形态，不注入就只能拍到 `idle` 那一种，其余分支要靠真实 GitHub 往返、
  拍不稳也无法回归
- 验证：`cargo check --workspace --all-targets` 0 警告；`--features ocr-rapid` 0 警告；
  `cargo test --workspace` 213 passed / 0 failed / 5 ignored；Light + Dark 双主题共 9 张
  快照覆盖全部形态

### 默认行为（用户确认）

- 「启动时自动检查更新」默认**开**，「发现新版本时自动下载并安装」默认**关**
  —— 即默认只在启动时查一次、发现新版后提示用户手动确认，**不静默下载安装**

## v0.10.7 — 快速查找 / 文件跳转浮层首帧残缺修复（2026-09-21）

### 修：常驻浮窗呼出瞬间「表头与底栏整块消失，过一会又自己好了」

- 症状（用户报告 + 截图）：Explorer 内打字呼出 Everything 快速查找时，**只有输入框渲染出来**，
  表头（`everything` / `N 项`）、1px 分隔线、底栏快捷键提示整块不见；等搜索结果回来把内容
  撑大后「自愈」。文件跳转（Ctrl+G）浮层同一路径，同样受影响
- 根因**不在 UI 代码**，在 Slint 软件渲染器的**增量重绘策略**：
  - `i-slint-backend-winit/renderer/sw.rs:111` 按 softbuffer 的 `buffer.age()` 选重绘策略，
    `age==1` → `RepaintBufferType::ReusedBuffer`，此时**只重绘脏区**
  - 常驻浮窗 `hide()`→`show()` 复用同一个 surface，而 softbuffer 的 Win32 后端
    （`softbuffer-0.4.8/src/backends/win32.rs`）`age()` 只看 `buffer.presented`、
    **不知道窗口被隐藏过**，且 `resize()` 遇相同尺寸直接 `return Ok(())` 不重建缓冲
  - 于是 `age()` 恒为 1，脏区外的元素永远不重绘；而表头标题、分隔线、底栏都是
    **无属性变化的静态元素**，一个都不在脏区里 → 整块留白
- 修法：**显示前把高度抖小 1px、显示后下一帧再恢复**，借两次尺寸变化强制 softbuffer
  重建缓冲（`age()`→0→`NewBuffer`，脏区=整窗）。顺序关键且**必须跨帧**——
  同帧抖动又改回则首帧看到的仍是原尺寸，等于没做
- 官方入口全部不可达（已源码级验证）：`force_screen_refresh()` / `mark_dirty_region()` 都够不到 ——
  `Window` 无 renderer 访问器，`WindowAdapter::renderer()` 返回**封印 trait** 无法向下转型，
  `i-slint-core` 又是 `slint` 的私有依赖。当前实现见 `win_popup.rs` 的
  `force_full_repaint_before_show` / `restore_size_after_show`
- 覆盖面：快速查找（`explorer_quickfind.rs`）与文件跳转（`filejump.rs`）两处常驻浮窗调用点

### 增：`--qf-demo <关键词>` 自检开关

- 跑**两轮**同一布局的会话（第二轮与第一轮窗口尺寸相同，正是复现路径），逐字输入后拍快照，
  产出 `out.png` / `out-r2.png` 与各一张 `-late.png`（结果到达、窗口长高那一帧）
- 验证记录：无命中（`shen`，440×240）、单命中（`深度`，440×240）、多命中（`x`，440×321）
  三种场景 + Light/Dark 双主题，表头、输入框、结果行、底栏全部首帧完整

### 文档

- `CLAUDE.md`「UI 开发陷阱」新增第 9 条：完整登记现象、根因（含 softbuffer 源码行号）、
  修法与「必须跨帧」的约束，并写明 **`--snapshot` 证明不了本 bug**（它绕过 softbuffer 的
  present 路径），须用 `PrintWindow(PW_RENDERFULLCONTENT)` 抓真实 HWND 像素验证
- `docs/ROADMAP.md`「遗留手动验证登记」新增 #13：真机点验快速查找 / 文件跳转呼出无残缺

## v0.10.6 — 反馈通道 + 托盘与设置重组（2026-09-21）

### 新：右下角提示条 —— 后台动作不再是「点了没反应」

- 症状：托盘右键里很多东西点了像没反应
- 根因**不是回调断线**。逐路径核过 Slint 1.17.1 的托盘实现（`WM_RBUTTONUP` → `TrackPopupMenu(TPM_RETURNCMD)`
  → `activate(cmd - 0x100)`），14 项回调全部正确接线。真问题在**反馈通道**：原来的 `notify()` 只写
  `state.notice` + 改托盘 tooltip + 刷新设置窗文本 —— 用户不开设置窗、不把鼠标悬到托盘图标上，
  就一个字都看不到。另有三处是裸 `return` 静默收场（自启/暂停无提示、跳转未启用直接返回、
  探针取不到前台窗口直接返回）
- 改法：新增 `ui/toast.slint` 常驻提示条（右下角，2 秒自动收起，可点击关闭），
  `notify()` / `notify_error()` 统一落到屏幕；上述三处静默 return 全部补反馈
- 提示条走 `win_popup::show_toast()`：定位只钉窗口位置（`SWP_NOSIZE`），**尺寸留给 Slint** ——
  首次实现把位置和尺寸一起按「逻辑 × scale」钉死，200% 缩放下窗口被砍半（400×108 → 200×54）

### 新：检查更新 / 自动安装有真进度条

- 原先下载阶段用 PowerShell `Invoke-WebRequest`，**整个文件下完前一个字节都不吐**，做不出进度
- 改为 `HttpClient` + `ResponseHeadersRead` 手工分块读，每块回报「已读/总量」，Rust 侧逐行解析；
  非 Windows 走 `curl --progress-bar` 解析百分比。下载 → 校验 → 安装三段都有文案与确定百分比
- 手动「检查更新」现在也回投结果（有新版 / 已是最新 / 失败），不再静默

### 新：设置窗口「关于」页

- 版本号、构建标识、数据目录路径，以及「检查更新 / 下载并安装 / 下载页 / 项目主页 / 打开数据目录」
- 托盘「关于 clipx」直接开在这一页

### 改：托盘菜单瘦身 14 项 → 6 项，腾出来的进设置「常规」页

- 托盘只留运行期高频入口：**显示 / 隐藏 · 暂停采集 · 清空历史 · 设置 · 关于 clipx · 退出**
- 其余 8 项按语义归位，一个都不少：
  - 开机自启 / 自动更新 → 新增的「常规」页「启动」区（开机自启本就在设置里有同一开关；
    **自动更新原先只有托盘这一个入口**，设置里根本没暴露，搬迁时必须补上，否则功能丢失）
  - 导出历史 / 导入历史 → 「常规」页「历史数据」区
  - 探测文件对话框 → 「常规」页「诊断」区
  - 检查更新 / 下载并安装更新 → 「关于」页（检查更新原本就在那儿）
  - 文件夹跳转 → 移除（低频功能，设置里有完整 tab，快捷键 `Ctrl+G` 照旧）
- 「剪贴板」页原先的「系统」区里，开机自启 / 管理员启动 / 启动检查更新 / 退出时清空历史
  四项搬去「常规」，剩下的改名「粘贴与识别」（替换 Win+V、合并粘贴、队列贴回、OCR 等）
- 设置 tab 顺序变为：剪贴板 0 · 常规 1 · 文件夹跳转 2 · 实验性 3 · 自定义对话框 4 · 关于 5
- 搬迁不丢反馈：开机自启原先由托盘路径 `notify_error` 报告注册失败，改走设置开关后会静默，
  现补在 `apply_settings` 里按「调用后 `is_enabled()` 是否等于期望」判定并回投设置窗红字
  （不取 `autostart::set` 返回值 —— 取消自启时 `schtasks /Delete` 对未注册任务也会返回失败，
  且 Linux 侧该方法恒定返回 false，拿它当判据会让保存设置永远失败）

### 改：设置六页按语义重排（「剪贴板」杂物间拆分）

- 原状：「剪贴板」一页塞 26 项混 8 类语义 ——「单图体积上限」（容量项）挂在「粘贴与识别」、
  「全文深搜」（检索项）也在粘贴区、「清空所有历史记录」埋在「快捷短语」末尾；
  「实验性」页装着早已稳定的「资源管理器快速查找」+「按键穿透」两个互不相干的功能；
  「自定义对话框」独立成页却只是跳转的补充配置，与它引用的探测按钮分居两页
- 新顺序：**剪贴板 0 · 记录与检索 1 · 常规 2 · 文件夹跳转 3 · 高级 4 · 关于 5**
  - 剪贴板 = 呼出与快捷键（**快捷键速查从「关于」页迁来**，与设置项对照）/ 面板外观 / 选择与粘贴
  - 记录与检索 = 容量（记录数、图片条数、**单图体积上限归位**）/ 检索（全文深搜）/ 图片文字识别 / 快捷短语
  - 常规 = 启动 / 更新 / 数据维护（导出、导入、**打开数据目录从「关于」页迁来**、退出清空）/ 危险操作（清空全部历史，两段确认，不再埋在短语区）
  - 文件夹跳转 = 跳转设置 + **「自定义对话框」整页并入** + 探测按钮（回调 `general-probe` → `fj-probe`）
  - 高级 = 原「实验性」改名，内容不动（两块功能早已稳定，旧名让人不敢碰、也搜不到）
  - 关于 = 版本 / 构建 / 更新与链接 / 数据目录（速查与打开目录按钮已迁走，不再与别页重复）
- 修一个**存量 bug**：`settings_win::request_procs_if_needed` 写死 `page != 2`，而调用点传
  `PAGE_EXPERIMENTAL = 3` —— 条件恒真，「排除应用」的「最近进程」列表自「常规」页插入后
  就从不加载。页码常量改 `pub(crate)` 单一真源（`crate::logic::PAGE_ADVANCED`），杜绝再错位
- 回调改名随迁：`about-open-data` → `general-open-data`（按钮搬去常规页）

### 验证

- `cargo check --workspace --all-targets` 与 `cargo check -p clipx-app --features ocr-rapid` 均 0 warning
- `cargo test --workspace`：**213 passed / 0 failed / 5 ignored**（ignored 为依赖本机状态的活体测试）
- 双主题快照过目：常规页（浅/深）、关于页（浅/深）、剪贴板页（浅）；6 个 tab 在 640px 宽下不挤
- 重排后逐页双主题快照 12 张过目（剪贴板 / 记录与检索 / 常规 / 文件夹跳转 / 高级 / 关于 × 浅 / 深）；
  关键项唯一性 grep 核对（清空历史、探测、导出导入等均只剩一处实体，其余为文字引用）

## v0.10.5 — 热键改键即时生效 + WPF 历史首启自动导入（2026-09-20）

### 修：改完快捷键不生效，必须重启程序

- 症状：默认 `` Ctrl+` `` 被别的程序占用时，在设置里换成任何快捷键都触发不了，只能重启 clipx
- 根因：热键线程**阻塞在 `GetMessageW`**。该线程只注册了 global-hotkey 的隐藏窗口，没有热键按下时一个消息都不来，于是循环体里的 `update_rx.try_recv()` 永不执行 —— 设置保存后的 `HotkeySet` 收不到、不重注册；而旧键本已注册失败、不会有 WM_HOTKEY 来唤醒，于是彻底锁死
- 改法：`MsgWaitForMultipleObjects(None, false, 50, QS_ALLINPUT)` 等「有消息或 50ms 超时」+ `PeekMessageW(PM_REMOVE)` 派发；有消息立即醒，无消息最多等 50ms（肉眼不可感）
- 配套：注册结果**回投 UI**（`AppEvt::HotkeyReport`）——设置窗口开着显示红字「快捷键 X 没能注册：多半已被其他程序占用，换一个再试」，未开窗走托盘提示；注册成功清空。原先失败只写 `eprintln` 与调试日志（还要 `CLIPX_DEBUG` 才落盘），用户完全看不到

### 新：WPF 版历史首启自动导入（装了就能看到老数据）

- 原先只有 `clipx --import-wpf <db>` 一条命令行，全新安装起来是空库
- 现在首次启动自动检测并导入，候选源库按优先级：`%LocalAppData%\ClipboardX\clipboard_history.db`（WPF 安装模式）→ clipx 同级 `Data/`（便携对便携）→ `../clipboard/Data/`（开发机）
- 后台线程分批进行，跑完写标记 `Data/.wpf-import.json`，此后不再自动触发；幂等（`content_hash` 去重），手动重跑仍是 `--import-wpf`
- 导入完成后托盘提示「已从 WPF 版导入 N 条历史」
- 读取改走新增的 `clipx_store::wpf::BatchReader`：rowid 游标分批，行数与图片 blob 字节双限（每批 ≤200 行且 ≤24MB），批间 20ms 让位给 UI 查询。源库实测 197MB / 7002 条（图片 blob 47MB），整读会顶穿 30MB 内存线，连批占满则会让 store 单线程通道排队、界面卡顿
- 容量跟随 WPF：源库同级 `settings.json` 的 `MaxItems`/`MaxImageItems` 更大则抬高（否则迁移完第一批新采集就按 clipx 默认容量把历史裁掉）；抬高后逻辑线程重载设置，保持 state 与磁盘一致

### 修：迁移丢了 WPF 已做过的 OCR

- WPF 的 `clipboard_history` 有 `ocr_text` 列（源库实测 146/150 张图有值），旧实现只读 7 列、没读它 —— 等于让用户把 OCR 重做一遍，且结果不一定能复现。ARCHITECTURE §4 的字段映射本来就写了要迁 `ocr_text`，是代码漏了
- 现补上，一并写 `payloads.pinyin_blob`、`entries_fts`、`entries.ocr_state = 2`（图片里的文字迁移后即可被全文/拼音搜到）

### 验证

- 真库端到端：**6962 条新增 / 40 条重复跳过 / 0 坏行**，26 秒（debug 版）；`ocr_text` 146 条一条不丢，FTS 与拼音索引均已生成，原时间戳保留；容量自动抬到 `max_items=20000 / max_image_items=150`
- `cargo test --workspace` 211 passed / 0 failed（新增 5 例：分批游标与坏行、字节预算不丢行、`ocr_text` 传递、`read_rows` 与分批读取一致、候选路径）
- 热键热更新与首启导入需真机点验，已登记 ROADMAP「遗留手动验证登记」#8 / #9

## v0.10.4 — 弹窗质感 + 检索体验 + 键盘翻译修正（2026-09-20）

### 弹窗质感（对齐并超越 WPF）

- 卡片底色改 `card-bg`（比 `popup-bg` 多约 5% 透明，对齐 WPF `PopupBgBrush`）
- 修三窗口卡片四角为直角：根因不是 `border-radius` 失效，而是软件渲染器 `combine_clip` 忽略 radius，贴边的不透明子元素以矩形填平四角。按 WPF 写法改（表头/空态铺满层透明，底栏与预览面板自带分角圆角）
- 5 处 emoji 补 `color`：软渲无彩色字形，不设即默认黑，暗色主题下整块隐形；空态新增 `UiEmptyIcon`（64px 圆底衬，📭 原先连 color 都没设）
- 列表 hover/selected 跟随批次模式主色（对齐 WPF `ApplyBatchModeChromeResources`）
- 新增 `UiScrollBar`（三窗口共用）：本渲染器下 ListView 不画滚动条，长列表只能盲滚。细滑块常态 4px / hover 撑到 6px，可点击跳转、可拖动，拖动中转 accent
- 新增 `UiCardSheen`：卡片上沿 1px 内高光（渐变与圆角在本渲染器下不可共存，只能用纯色实现）
- 过渡动画：列表行 110ms、按钮/胶囊/图标按钮 120ms（含 border-color）、开关 140ms；菜单浮层手工投影（`drop-shadow-*` 在软渲下是空实现）
- 三窗口表头内缩 12 → 16（对齐 WPF Margin 水平 16）；弹窗搜索栏补占位文案、放大镜转 accent；底栏 more 按钮补 hover 反馈

### 检索体验

- **空格 = 分词交集**（有意超越 WPF——WPF 版 Space 只切预览、搜不了空格）：空查询时仍是「切换预览」，一旦进入检索态就变成分词符，前后 token 取交集，底栏提示跟着状态改写「Space 预览 / Space 分词」。DB 侧同步改：原先整个 query（含空格）塞进一个 `LIKE '%a b%'`，带空格的查询**必然 0 结果**；现按空白分词，每 token 生成 `(preview LIKE ?n OR pinyin_blob LIKE ?n [OR full_text/OCR])` 再用 AND 连起来，FTS 分支保持整串 AND 前缀语义作为并集里另一条召回通道。旧的四分支 `match (fts, src)` 撑不住可变参数，改用 `Vec<rusqlite::types::Value>` + `params_from_iter` 动态编号占位符
- **拼音命中高亮**：此前只按字面找高亮、DB 却按 `pinyin_blob` 命中，于是「输入 pingjie 搜到『萍姐』却是白的」——检索与高亮两套判定不对齐。`split_hit` 加拼音回退，与检索侧 `text_matches_query` 的 AND 分词同构（逐 token 先字面、再拼音/首字母，各段区间取包络）；`clipx-core::pinyin` 新增 `pinyin_hit_spans`（全部命中区间，相邻合并），`consume_pinyin` 不再对汉字 token 提前 bail
- **不完全拼音也能高亮**：`pinyin_blob` 是全拼连写 + 首字母连写，`pin`/`pingj`/`ingj` 这类不完全音节本就能检索到；高亮侧原先逐字消费拼音（只认完整音节或音节前缀，碰到「，」这类无拼音字符就断），实测这三条旧实现全返回 None，于是「搜到了、一个字也不亮」。现改为按 blob 建「blob 字节区间 → 源字符下标」映射，直接在 blob 上找子串再映射回字符区间（`indexed_blob` / `map_byte_range`），与检索判定完全同构。部分音节 → 整字高亮；跨过中间非汉字（`jiew` = 姐+我）→ 连标点一起包进包络
- 命中色新增 `highlight` / `highlight-on-fill`（Nord aurora 黄）：选中与悬停行的底是主色混出的青，原 accent(#139493) 青字压青底会整段融进去。透明底 12.2:1(暗)/5.3:1(浅)、有色底 6.7:1/5.7:1
- `rank_score` 补拼音分档（起始命中 18 > 中间命中 8），否则拼音命中的整批结果全停在 0 分，只剩时间衰减撑着——高亮对了、位置却是乱的
- 有查询却一行都高亮不出来 ⇒ sub 追加「正文命中」：说明命中的是全文/OCR 而非 preview，不然这行看着就是误报
- QuickFind 同步按行状态切高亮色

### 输入修正

- **Shift+数字行整体错位**（Shift+1 出 `@`、Shift+2 出 `#`……每个键都拿到右邻键的上档字符）：根因是 `char_from_vk` 手写的 US 布局表，数字行写成 `"!@#$%^&*()".as_bytes()[(vk - 0x30)]`，而上档表按 vk 顺序应是 `)!@#$%^&*(`——整表右移一位。改为对齐 WPF `LowLevelKeyboardText.VkToChar` 的做法，直接用 `ToUnicodeEx(vk, scanCode, keyState, …, GetKeyboardLayout(0))`：左右 Shift 的 `0x10`/`0xA0` 都要置位、返回负数的死键必须再调一次冲掉、`translate`/`char_for_qf` 一并透传 scanCode；数字仍走 `KeyEvt::Digit`（快贴/筛选取值依赖它），只有上档符号走翻译。非 US 布局下手写表更是整片错乱，这层自造表本就不该有

### 自检设施

- 新增 `--query <text>`：与 `--uitest`/`--snapshot` 叠加，逐字走真实 `KeyEvt::Char` 通道输入（遇空格发 `KeyEvt::Space`），让快照能拍到搜索态与高亮（此前只能拍空搜索框，高亮改完无从验证）
- CLAUDE.md：「UI 开发陷阱」新增第 5、6 条（渐变不读 radius / 组件根元素不能用 parent）+ `--query` 用法 + `highlight_check.py` 像素判读法（抗锯齿会把字缘混向底色，但字身必有一批精确等于下发色值的像素，扫 d==0 即可）
- ROADMAP 新增「收尾检查清单（每次发版前逐条过）」：把 v0.10.3 收尾踩到的坑固化（警告看全量、测试确定性、版本三处同步、CHANGELOG 先补旧段再开新段、文档状态头、release 三产物校验、tag 后双层 CI 确认）
- 新增 `.workbuddy/skills/win32-key-to-char` 技能：把 `ToUnicodeEx` 翻译法（含死键、CapsLock、左右 Shift）与 `vk_probe.py` 对照脚本留作复用

### 测试

- 205 passed / 0 failed / 5 ignored（新增 4 例：多 token 区间、`indexed_blob`/`to_pinyin_blob` 逐字节一致的不变量、`split_hit` 拼音回退、空格交集 `search_spaces_are_and_tokens`）
- 注：`clipx-monitor::snapshot_classifies_text_plus_html_as_rich` 在本机因**系统剪贴板被外部程序独占**而失败（`OpenClipboard` 报 err=5，Python 独立调用同样失败，与本次改动无关）

## v0.10.3 — 图上 OCR 选词 + 高精度拓展包 + 文档预览（2026-09-20）

### 预览 OCR：微信/PixPin 式图上选词 + 高精度拓展包

- 图上选词：原图干净展示，拖选/已选命中的词直接在原字上变蓝；字上按下=选词，空白处按下=框选（1x）/平移（放大时）；松开定选区（单击取框/点空清选区），选区留存，右键/复制条/Ctrl+C 复制（弹窗选区保留）；无橡皮筋；双击全文；`Ctrl+C` 钩子上报不吞（TextInput 原生复制继续）
- 预览正文真拖选：只读 TextInput（原生拖选/Ctrl+C/选区高亮）；聚焦时钩子只留 Esc/Enter
- OCR 拓展包（`--features ocr-rapid`，默认不集成）：RapidOCR ONNX PP-OCRv6 small，`AutoOcrEngine` 按任务调度（session 用完即弃），失败回退 Media；`Data/ocr-models/` 首启自动下载（SHA256 校验）；设置 `ocr_engine` 自动/系统/拓展包（切换需重启）；macOS Vision / Linux Tesseract 原计划不变
- 文档型文件预览（新 crate `clipx-doc`，ADR-010）：文本摘录（UTF-8/BOM/UTF-16LE/GBK 回退）/文件夹清单/元数据卡；表格首表转文本（`calamine`）；docx/pptx 手解文本；PDF 提文本；右键打开/定位（复用 `clipx-jump`）
- schema v7：`payloads.ocr_boxes`（OCR 行/词框 JSON，旧行回填收敛）
- 文本预览修：纯文本不再占位空图盒；底部提示按类型区分；`char-wrap`；"剪贴板"错别字

### 收尾

- 清掉 6 条 dead_code 警告：`win_popup.rs` 三个早被 `resolve_popup_anchor`/`position_at` 取代的定位函数（含一条只断言死函数的僵尸测试）删除；`update.rs::InstallOutcome::ManualOpen` 加平台说明与 `allow`
- `clipx-everything` 两条活体测试（`live_roundtrip_if_everything_running` / `live_parent_scoped_query`）改为 `#[ignore]` + 文档注明手动命令：它们依赖本用户会话内 Everything 在跑，否则会真的拉起 `Everything.exe -startup` 并回包超时，使 `cargo test` 非确定。默认测试集自此确定性全绿

## v0.10.2 — 自动更新（检查 → 下载 → 安装 → 重启）（2026-09-10）

- Windows 一键自动更新：GitHub Releases 检查（**修正仓库地址** `chaojimct/clipx`，此前写错导致从未查到更新）→ 下载 `clipx-<v>-setup.exe` → Inno 静默安装（免 UAC，装到 `%LocalAppData%\clipx`）→ **自动重启新版本**
- macOS：下载 dmg 并打开（拖入 Applications）；Linux：deb 交软件中心 / 便携 tar.gz
- 托盘菜单新增「下载并安装更新」与「自动更新：开/关」（默认关；开启后启动检查发现新版即自动装）
- 便携模式（Data/ 与 exe 同级）不自动更新（避免数据目录分裂），提示手动下载
- 无 HTTP 依赖：复用系统工具（Windows PowerShell / macOS+Linux curl），与既有静默检查一致

## v0.10.1 — 对齐 WPF 1.9.8 + 跨平台地基（2026-09-10）

首个公开发版：Windows 全功能日用（对齐并超越 WPF 1.9.8），macOS/Linux 完成编译地基与平台代码（M6b 预置）。

对齐并超越 WPF 1.9.8：面板高级交互、批量补完、短语/设置接线、FileJump/QF 收尾、来源/深搜/导出。本机可关 `ClipboardX-filejump.exe`。

- 编辑文本（保留 id）、钉住弹窗、标题栏齿轮、Shift 多选连贴、Del 二次确认、OCR 粘贴、作为文件/JSON 粘贴、搜索命中高亮、Win+V 钩子注入 Win KeyUp
- 批量：相邻文本/图/文件合并、FIFO/LIFO 新复制入队、Alt 一次贴完、终端启发式 Shift+Insert；托盘图标随 FIFO/LIFO 变色
- 设置：短语 CRUD（触发词+正文）、`max_image_bytes`、模拟粘贴/FileJump/深搜开关；常用路径确认 N 次进收藏
- FileJump：`auto_sync` 切回刷新并跳外部目录、Tab 仅收藏、延时内二次 Ctrl+G 直跳、文件名框按键穿透、托盘探测自定义对话框；QF DirectOpen；Explorer 前台不吞键
- 超越：采集记来源应用、全文深搜、JSON 导出导入、图片另存/复制路径、相关度排序
- 托盘关于/检查更新（启动约 45s 静默查 GitHub Releases）；安装脚本 `scripts/clipx.iss`
- schema v6：`entries.source_app`

### 跨平台地基（2026-09-10，方案见 docs/CROSSPLATFORM.md）

- **M6b mac 平台实现**（macos runner 原生编译+测试全绿，真机行为待 dmg 验证）：`clipx-monitor::platform_macos`（clipboard-rs changeCount 轮询，采集次序对齐 Windows：文件/富文本/纯文本/图片）；paste CGEvent 合成 Cmd+V（core-graphics，需辅助功能权限）；autostart LaunchAgents plist 写入/卸载（未签名 bundle 适用；后续可升级 SMAppService）；OCR mac 为 M6c 独立步骤（Vision/objc2 接 OcrEngine trait）
- CI：三平台 `cargo test` 矩阵 + 纯 Rust 跨平台 check 防火墙 + **mac dmg 打包 job**（未签名 artifact，每次构建可下载，供真机 M6a 验证循环）
- 新 crate `clipx-jump`：跨平台「结果跳转」执行层——reveal（文件管理器中定位：Windows SHOpenFolderAndSelectItems / mac `open -R` / Linux `nautilus --select`→`dolphin --select`→`xdg-open` 回退链）与 open_path（ShellExecuteW / `open` / `xdg-open`）；Windows 真实弹窗冒烟通过
- `clipx-app` 的 `windows` 依赖移入 `[target.'cfg(windows)'.dependencies]`（跨平台编译第一道坎）
- `clipx-core` blake3 改 `pure` 纯 Rust 实现（默认 C SIMD 走 cc，交叉编译不可用；输出一致）
- `clipx-everything` 的 findx 客户端三平台化：Windows 命名管道 / macOS+Linux UDS（路径规则与 findx2-ipc 一致），`query`/`warmup` 统一走 findx 端点，Everything IPC 降级为 Windows 无 findx 回退
- 审计确认 app 层平台防护已就绪（`explorer_shell` `#![cfg(windows)]`、`keyboard_hook`/`mouse_hook` 主体在 `platform` mod、`win_popup` cfg use）
- 新增 `.github/workflows/ci.yml`：三平台 `cargo test` 矩阵 + 纯 Rust crate 跨平台 `cargo check` 防火墙

### 预览性能与检索拼音（2026-09-09/10）

- 预览三级渐进：64px 缩略图 → 1280 JPEG 渲染图（`preview_rendition` 磁盘缓存 worker，400 个/200MB 上限）→ 长边 1600 全解；WIC 边解边缩（`wic.rs`）替代全解再缩；预览滚轮缩放 + 拖拽平移 + "加载中…" 占位
- QuickFind 优先走 FindX 命名管道（JSON 行 + `pinyin: true`，搜得到中文名），单次关键词查询分本地/全盘两段；FindX 不可用回退 Everything 三阶段；`pinyin_hit_span` 拼音命中高亮
- 缩略图补全：文件列表首图缩略图（≤32MB 图片文件）+ 历史条目启动回填（`backfill_file_thumbs`）
- 粘贴图片 DIB+PNG 双写（兼容老应用）；热键集中注册（`set_app_hotkeys`）；`should_auto_elevate` 防重复提权；Explorer XAML 搜索框/重命名不触发 QF；远程桌面连接框排除出文件对话框识别

### 设置窗口重建与 WPF 图标（2026-09-10）

- 图标统一用 WPF 版 `assets/clipboard.ico`：exe/任务栏经 `app.rc` + Windows SDK rc.exe 嵌入；托盘 64px PNG 染色改 WPF 同档双色（主色+横条浅色，FIFO 蓝/LIFO 金）
- 设置窗口改为**每次打开销毁重建**：Slint 软件渲染器（ReusedBuffer）在常驻窗 hide→show 后只局部重绘，页面残缺/空白（切页才恢复）；新实例等价首次显示，根治。实例强引用只存事件循环线程（thread_local），新 weak 经 `AppEvt::SettingsWindowReady` 回传
- 设置窗口打开期间 `always-on-top`（Slint 原生），呼出后两轮尽力抢前台（AttachThreadInput + Alt 键 hack），拿到焦点即降回普通 z 序；标题栏/任务栏有图标
- 排雷：Slint 的 `raw_window_handle` 在本工程下报 "cannot be represented" 拿不到 HWND——`win_popup::find_window_by_title`（EnumWindows）替代；FileJump `FJ_HWND` 曾恒 0（dock 跟随/重停靠失效）同法修复

## v0.6.0-m5 — FileJump 文件夹跳转（2026-09-03，数据层）

M5a-d 数据层完成，UI 手动回归待用户终端点验。

- 新 crate `clipx-filejump`：对话框检测（#32770 + 子控件特征 + WPS/IDMan 排除）/ 路径采集（TC / XY / DOpus / Explorer COM + Edit 回退）/ 注入调度（复用 ShellNavigate DLL，退避重试，WPS 永不注入，Alt+D/Ctrl+L 键盘链）
- Picker：Slint 浮层 + 全局 Ctrl+G + 托盘入口 + 前台轮询自动弹出 + 自动跳转最佳 + Everything 文件夹补充 + 收藏/最近持久化（settings.json 新增 `filejump_*` 9 项）
- 验收：`scripts/m5_acceptance.ps1` 数据层 PASS；单测 14/14；workspace 80 passed
- 运行要求：两个 ShellNavigate DLL 须与 clipx.exe 同目录（验收脚本自动 staging）

## v0.5.0-m4 — Everything 快速查找（2026-09-03）

M4 完成：Explorer 内 Everything 快速查找回归，WPF 侧该功能可下线。

- 新 crate `clipx-everything`：WM_COPYDATA 直连，不分发 Everything64.dll
- 双布局协商：官方 QUERYW（x64 指针宽）与 findx2-service 兼容包；空串探测缓存
- Everything 1.5 Alpha 窗口类后缀；服务在 session 0 时 `-startup` 唤醒用户态客户端
- Explorer 打字会话：钩子快路径 <1ms，三阶段查询（parent: / path: / 全盘），↑↓/翻页/Ctrl+1-9/Enter 定位选中
- Everything 不可达或 parent: 空：当前文件夹文件系统兜底
- 验收：`scripts/m4_acceptance.ps1`；Explorer 内打字须用户终端手动点验

## v0.4.0-m3 — 打磨与迁移（2026-09-03）

M3 完成：格式补全 + 收藏 + 菜单 + 自启 + WPF 历史迁移。

- 格式补全：文件列表（CF_HDROP）与富文本（CF_UNICODETEXT + HTML Format，kind=2/3）；富文本粘贴回写投影 + HTML 双格式，html 缺失退化为纯文本
- 剪贴板原子快照（ARCHITECTURE §7.7）：类型判定与数据读取同一次 OpenClipboard 周期，open 争抢/中途被打断整体重试，杜绝富文本误判降级
- 收藏/置顶：Ctrl+P 或右键菜单切换，置顶浮动顶部（ORDER BY pinned DESC）且不受容量裁剪影响；选中跟随原条目
- 右键上下文菜单：复制到剪贴板（不模拟粘贴）/ 置顶 / 删除；Menu 键打开，Esc 只关菜单不关弹窗
- 多屏定位：MonitorFromPoint 光标所在显示器工作区夹紧
- 开机自启：schtasks XML（对齐 WPF v1.9.8：无执行时限、电池可用、仅当前用户登录触发），托盘菜单可切换
- WPF 迁移命令 `--import-wpf`：真实库 6693 条幂等迁移（content_hash 去重、保留时间戳与 ocr_text），容量设置自动跟随
- 万条压测 `--bench`：seed 10000 条 162ms，最慢查询路径 7.09ms（验收线 100ms）
- `--uitest` 参数：程序化显示弹窗（UI 截图验收用，绕过热键依赖）
- 验收：scripts/m3_acceptance.ps1 剪贴板段全部通过；UI 段（F/G/H/J）待用户交互终端复跑（工具宿主环境窗口站权限受限，ARCHITECTURE §9）；单测 44/44 绿

## v0.3.0-m2 — 图片与 OCR（2026-09-03）

M2 完成：图片全链路 + OCR 可搜。

- 图片采集：位图 → PNG 入库（15MB 上限），宽 64px 等比缩略图即时生成
- OCR：Windows Media OCR 直调（windows crate WinRT，ADR-004 修订），有界队列异步执行、即用即释；CJK 后处理移植 WPF 版 OcrTextPostProcessor
- OCR 文本可搜：搜图中文字命中后 Enter 原样回贴图片（DIB 回写）
- Space 预览：原图懒加载（解码限长边 1600）+ OCR 文本展示，4K 图不崩不卡
- schema v4：payloads 增 ocr_text 列；总条数与图片条数双轨容量裁剪（max_items / max_image_items）
- 内存：启动 23.1MB；100 图连发峰值 82.8MB，空闲 trim 后回落 0.2MB
- 验收：scripts/m2_acceptance.ps1 全部通过；单测 37/37 绿

## v0.2.0-m1 — Windows 日用（2026-09-02）

M1 完成：可作为主力剪贴板工具日用。

- 搜索：FTS5 英文/数字词匹配 + LIKE 子串（preview / full_text）+ 拼音 blob（全拼连写 + 首字母连写，`nihao`/`nh` 均可命中）
- 键盘导航：↑↓ 移动、Enter 粘贴、Esc 关闭、可打印字符直接进搜索、空搜索下数字 1-9 快贴
- 粘贴回写：ClipboardGate 防自采 + Ctrl+V 模拟（不抢前台焦点）
- 无焦点输入：WH_KEYBOARD_LL 钩子接收弹窗按键（含 Shift 符号、小键盘数字），WH_MOUSE_LL 点击外部关闭
- UI 复刻 WPF 版：#1E1E1E 暗色主题、accent #139493、圆角行选中态、置顶 📌 徽标、空状态提示
- 系统托盘（显示/退出）、设置持久化（settings.json）、单实例互斥、失焦关闭
- store schema v3：payloads 表 + pinyin_blob 列，v1/v2 自动迁移
- 验收：scripts/m1_acceptance.ps1 全部通过；单测 8/8 绿

## v0.1.0-m0 — 骨架验证（2026-09-02）

M0 完成：技术路线跑通最小闭环。

- workspace 五 crate 骨架（core / store / monitor / ocr / app），依赖版本锁定
- Windows 剪贴板事件监听 → channel → blake3 去重 → SQLite（WAL + FTS5）入库
- Slint 最小弹窗：Ctrl+Alt+V 呼出/隐藏、列表显示、Esc 关闭（WH_KEYBOARD_LL 钩子，不抢前台焦点）
- 软件渲染器（ADR-009）：常驻 19.7MB / 私有 4.2MB，达标 10-30MB 目标
- 验收：入库延迟 63ms；100 连发 100/100 零漏采零重复；杀进程 WAL 零丢失；重启数据完整
- 验收脚本：scripts/m0_acceptance.ps1、scripts/s1_focus.ps1
