# clipx 输入增强 runtime 设计（当前落地 + 演进）

> 状态：v2.0 · 2026-12-21 · 对应 **v0.10.44**。本文记录“输入增强 runtime”理念的**实际落地范围**与后续演进边界；不是当前全部已实现功能的清单（当前全量功能见 [PRD.md](PRD.md) / [ARCHITECTURE.md](ARCHITECTURE.md)）。

## 1. 定位

clipx 的核心竞争力不是单点剪贴板功能，而是多年踩坑沉淀的**输入增强底座**：不抢焦点浮层、全局键盘/鼠标钩子、TSF/UIA 光标定位、粘贴模拟、OCR、文件对话框注入等。目标是把这些能力收敛为可复用的窄腰接口，让未来新增输入增强（密码填充、快捷短语、文件跳转、行内补全、翻译/AI 动作等）尽量少碰 Win32 细节、按应用特判数据化，并为非 Windows 平台预留后端。

设计原则（按优先级）：

1. **延迟是架构**：热键 → 首帧 <150ms，钩子回调零阻塞；慢探测（UIA/TSF/Everything/CLI）走后台、TTL 缓存或异步回投。
2. **Host 吸收平台之痛**：平台分支收在 host 后端或 `cfg` 模块，不散写进逻辑层。
3. **隐私由构造保证**：秘密默认不落盘、不进索引、不进日志（密码库走 ephemeral 通道，日志只记元数据）。
4. **窄腰模型**：结果/动作/查询/触发用少量统一类型描述，插件与宿主不互相渗透内部结构。
5. **每步可发布**：重构以可回退增量推进，Windows 日用主线始终保持可用。

## 2. 当前已落地

### 2.1 `clipx-host` 底座
- `quirks`：按应用 quirks 策略表（exe 归一、终端表、Shell 表、Electron 粘贴等待等），纯字符串逻辑、零平台依赖；新应用适配优先加表行，不散写 `exe.contains(...)`。
- `model`：窄腰类型骨架（`ItemId` / `Action` / `QueryCtx` / `Trigger`）。
- `platform`：`KeySource` / `PlatformPaste` / `PlatformPopup` / `PlatformDialog` trait 骨架与 `CapTier` / `DataSource` / `FillAction`；Windows 实现对应现有代码；macOS 当前以 `clipx-app` 内 `cfg(target_os = "macos")` 模块（`keyboard_hook_mac` / `mouse_hook_mac` / `mac_win` / `mac_ax` / `mac_filejump`）落地核心链路，尚未收敛进 host trait；Linux 保留 stub/占位。
- 依赖边界：只依赖 `clipx-core`，不依赖 UI、不新增常驻依赖（常驻 +0）。

### 2.2 内部插件事件收口（`clipx-app/src/plugin.rs`）
- `AppEvt::Qf*` / `AppEvt::Fj*` 收敛为 `AppEvt::PluginEvt`（plugin id + `PluginPayload`），后续 inline 等按同一包络扩展，不再加顶层事件变体。
- `AppPlugin` trait 作为注册表锚点；`QfPlugin` 为首个实现；文件夹跳转采集/事件/导航结果回投已进入统一载荷。
- 窗口与状态所有权仍在 `State`；在状态机迁移完成前不硬立伪通用注册表（保持可运行优先）。

### 2.3 已完成的隐私与安全整改
- 行内补全按键日志只记缓冲区长度（`buflen`），不再写用户输入原文。
- 密码库只读集成走 ephemeral 通道：现取 → 备份剪贴板 → 写入 → 粘贴 → 恢复 → 清零；会话 key 用 `Zeroizing`，主密码单次子进程注入，不落盘/不进日志。
- 敏感格式与密码管理器前台内容不落库（M1 网关）；`PayloadRef` 等调试输出脱敏方向保持。

### 2.4 能力现状（对应原 C1–C8）
| 能力 | 当前落点 |
|---|---|
| 无焦点浮层 | `gpui_float.rs` + 各 GPUI 浮窗；`win_popup.rs` 负责锚点/落位/避让 |
| 全局输入 | `keyboard_hook.rs` + `keymap.rs` + `gesture.rs` + `modifier.rs`；`mouse_hook.rs` 记录点击/选区手势 |
| 上下文感知 | `policy.rs`、前台窗口/密码框/终端判定、`explorer_shell.rs`、对话框采集 |
| 剪贴板读写 | `paste.rs` 原子写 + 多格式 + Gate；`clipx-monitor` 监听 |
| 粘贴/注入 | `SendInput` 多模式、高 IL 降级、Explorer 落文件；ShellNavigate DLL 注入；TSF 信标注入 |
| 检索 | `clipx-store` 分页/FTS/拼音窄表；`clipx-everything`；行内/文件跳转/快速查找各自候选收集 |
| 反馈面 | 托盘、toast、设置统一窗、更新/下载进度、`ux_status` |
| 生命周期 | 单实例、设置 load/save/normalize、store 单写者、OCR 有界队列、自启计划任务、`panic.log` |

## 3. 后续演进（未完成项）

- **状态机与插件收敛**：将 QF/FJ/inline 的窗口与状态逐步迁入 `AppPlugin` 注册表与统一 `dispatch`；路由表与输入开关集中管理，减少 `logic.rs` 单体复杂度与重复列表栈。
- **统一 Item/Action 抽象**：主弹窗结果、文件夹候选、密码库条目、短语走同一窄腰模型；动作（Paste/Copy/Open/Reveal/FillSecret）与目标解耦，统一操作与日志脱敏。
- **统一入口/触发器**：结构化 CLI/URI 触发、热键/事件/资源管理器上下文归一；现有多散装 `--flag` 入口逐步整理（不破坏既有 `--import-wpf`/`--anchor-probe` 等）。
- **崩溃隔离与可观测性**：插件/解析边界 panic 隔离、日志审计常态化、性能与延迟指标基线。
- **平台后端**：将已落地的 macOS 模块（CGEventTap/AX/AppKit）逐步收敛到 `KeySource`/`PlatformPaste`/`PlatformPopup`/`PlatformDialog` trait，并补 Linux（X11 先行，Wayland 降级复制模式），不要求插件代码改平台分支。
- **AI / 云同步**：仅保留扩展位与隐私政策，不在当前版本实现。

## 4. 纪律（硬约束）

1. 新增按应用特判只加 `clipx-host::quirks` 表行，不散写 `exe.contains`。
2. 新平台差异走 trait/`cfg` 模块，不污染纯逻辑 crate；`clipx-core`/`clipx-host` 保持无 UI、无平台依赖。
3. 秘密不经过历史入库、日志、Debug 输出；密码库失败降级不阻塞主流程。
4. 慢操作不进键盘钩子/热路径；任何探测必须可超时、可缓存、可取消。
5. 演进步骤必须可编译、可单测、可回退，Windows 日用回归不退化。