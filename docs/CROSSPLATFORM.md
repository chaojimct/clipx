# clipx 跨平台现状与演进边界

> 状态：v2.4 · 2026-12-26 · 对应 **v0.10.50**。本文描述当前真实平台能力与后续跨平台边界。

## 1. 现状矩阵

| 能力 | Windows 10/11 x64 | macOS | Linux（X11 / Wayland） |
|---|---|---|---|
| 构建 / 发布产物 | setup.exe + portable zip | ad-hoc 签名 dmg（`scripts/build_macos.sh`） | deb + tar.gz |
| CI 测试 | `cargo test --workspace` + Windows 发布流水线 | `cargo test --workspace` + macOS 发布流水线 | `cargo test --workspace` |
| GPUI 主面板与设置 | 完整 | 完整构建 + AppKit 窗口适配（`mac_win.rs`） | 共用代码可构建 |
| 无焦点浮层 | `WS_EX_NOACTIVATE` + `WH_KEYBOARD_LL` | AppKit `orderFrontRegardless` + 浮动层级 + `CGEventTap` | 未完整接入 |
| 剪贴板监听 | 事件驱动 | `clipx-monitor::platform_macos`（changeCount 轮询） | **未落地**（monitor 显式 bail） |
| 粘贴模拟 | `SendInput` + 粘贴模式 + Gate + 高 IL 降级 + 落文件 | `CGEvent` Cmd+V / 粘贴键 + 密码框 AXValue 直填 + Gate | 未落地 |
| 全局键盘/鼠标 | `WH_KEYBOARD_LL` / `WH_MOUSE_LL` | `keyboard_hook_mac.rs` 主动 tap / `mouse_hook_mac.rs` listen-only tap（需辅助功能授权） | 未落地 |
| 光标定位 / 行内补全 / 队列 HUD | TSF 信标注入 + UIA + 几何 + 选区锚点 + 平滑跟随 | `mac_ax.rs` AX 定位（`AXBoundsForRange`/安全框/控件框）+ 共用 GPUI 浮层与动画 | 未移植 |
| OCR | Windows Media OCR + RapidOCR（默认）；剪贴板图片与 Files 条目内图片逐文件 OCR（`file_ocr`，schema v13） | Vision `VNRecognizeTextRequest`（行/词框，zh-Hans/zh-Hant/en-US）；同一 `OcrJob::FileImage` 队列逐文件 OCR | 未接引擎（RapidOCR 计划） |
| 文档预览 `clipx-doc` + `xdoc-model`/`xdoc-gpui` | 支持：富文档原生渲染（docx/xlsx/pptx/md/odf/msg/csv）+ PDF 页面光栅预览与文本层选区（hayro）+ 文本/RTF 摘录；多文件条目缩略条逐文件切换；正文文字可拖选/选词/复制选区 | 同上（纯 Rust 解析 + `hayro` 光栅 + GPUI 渲染 + `SelectableStyledText`，跨平台共享；CJK 回退 PingFang/华文黑体） | 同上（纯 Rust 解析/光栅；UI 随 GPUI 构建；CJK 回退 Noto CJK/WenQuanYi） |
| 文件对话框跳转 | FileJump + ShellNavigate DLL + Everything | `mac_filejump.rs`：AX 识别 open/save panel、Finder 目录、`Cmd+Shift+G` 跳转 | 无 |
| 全盘/快速查找 | Everything / FindX / read_dir 降级 | Spotlight `mdfind`（`spotlight.rs`）/ `read_dir` | 无 |
| 密码库只读填充 | 支持（Windows Hello / DPAPI + 内建 bw） | 支持（Touch ID / 登录密码 + 登录钥匙串存会话）；`bw` CLI 需自备 | `clipx-vault` 可编译，未验证 |
| 托盘/自启 | Win32 托盘 + 计划任务 XML | 菜单栏状态项 + 登录项（LaunchAgents/plist） | 未完整接入 |
| 搜索/存储/拼音/融合排序 | 完整 | 共用（纯 Rust） | 共用（纯 Rust） |
| 无对位功能 | — | Win+V 接管、管理员提权、WPF 历史导入、Windows 系统剪贴板历史 | — |

## 2. 平台实现方式（macOS 对位）

- **原则**：逻辑层不分叉，平台后端换实现；Windows 有的核心能力在 macOS 给同语义对位。
- **窗口/浮层**（`mac_win.rs`）：GPUI 建窗后由 AppKit `NSWindow` 执行显隐/浮动层级/落位；CG 坐标（左上原点）在落窗前换算 AppKit 坐标；菜单栏状态项对齐托盘语义。
- **输入**（`keyboard_hook_mac.rs` / `mouse_hook_mac.rs`）：键盘为会话级主动 `CGEventTap`，复用跨平台 `keymap::route`（按键码转 Windows VK 物理等价，字符用 `CGEventKeyboardGetUnicodeString`）；普通键吞 down 必吞 up，修饰键只记账放行；Cmd 组合未命中时映射成 Ctrl 再路由。鼠标为 listen-only tap，用 `CGWindowListCopyWindowInfo` 枚举本进程在屏窗口判断“点外部关闭”。
- **辅助功能**（`mac_ax.rs`）：`AXUIElement` 直调承担 UIA 角色；键盘 tap 回调内禁止 AX 调用，前台态由 120ms 观察线程写原子量；所有 AX 调用有消息超时；未授权辅助功能时返回空，不猜测落点。
- **文件跳转**（`mac_filejump.rs`）：识别 `AXIdentifier = open-panel/save-panel` 及结构兜底；Finder 当前目录取 `AXDocument`；跳转走系统 `Cmd+Shift+G` → 写路径 → 回车，不注入宿主。
- **OCR**（`clipx-ocr/src/vision.rs`）：`VNRecognizeTextRequest` accurate，词框用 `boundingBoxForRange:`，归一化后翻成左上原点，与 Windows 行/词框结构一致。
- **全盘检索**（`clipx-everything/src/spotlight.rs`）：`mdfind` + `kMDItemFSName` 通配；`parent:` 走 `read_dir`；单查 200–400ms，时间预算下限 1.5s。
- **密码库快速解锁**（`hello.rs`）：`LAContext`（Touch ID，失败可用登录密码）+ 登录钥匙串保存会话 key（不存主密码），与 Windows DPAPI + Hello 同语义。

## 3. CI 与发布

- **CI（`.github/workflows/ci.yml`）**：`windows-latest` / `macos-latest` / `ubuntu-24.04` 三平台跑 `cargo test --workspace --locked`；`cross-check` 在 Linux runner 上交叉检查 `aarch64-apple-darwin` 与 `x86_64-unknown-linux-gnu` 的纯 Rust crate。
- **Release（`.github/workflows/release.yml`）**：tag `v*` 或手动触发。
  - Windows：构建 `clipx-app`、x64/x86 `clipx-tsf` 信标、ShellNavigate DLL、DirectML 运行库，Inno Setup 安装包 + 便携 zip。
  - macOS：调用 `scripts/build_macos.sh --skip-build` 组装 `clipx.app` 并 ad-hoc 签名打 dmg（未公证，首次右键打开；运行需授予辅助功能权限）。
  - Linux：deb + tar.gz。

## 4. 后续演进原则

1. **Windows 优先**：Windows 全量回归是发版前提；macOS 保持核心链路不退化，Linux 在资源允许时推进。
2. **接口先行**：新平台差异走 `#[cfg]` 平台模块或 `clipx-host` trait，不把平台 `if` 散写进逻辑层；纯逻辑 crate 保持无 UI/无平台依赖。
3. **macOS 后续**：真机全链路验证（辅助功能/输入监控授权、多屏、输入法、密码库 Touch ID、文件跳转各类面板）；继续打磨 AX 定位与 IME 边界。
4. **Linux 后续**：先补 X11 剪贴板监听与粘贴（Wayland 明确降级为复制模式），再评估热键/托盘/OCR 与打包依赖。
5. **不承诺特性等同**：Windows 专属增强不移植；macOS 不做 Win+V 接管/管理员提权/WPF 导入等无前提能力。