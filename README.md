# clipx

跨平台剪贴板管理器：Rust + Slint 原生渲染，常驻托盘，热键呼出不抢焦点弹窗，SQLite 持久化，拼音搜索，内建 OCR（Windows Media OCR / macOS Vision / Linux Tesseract）。

目标：Windows / macOS / Linux 全平台，常驻内存 10-30MB。

| 文档 | 内容 |
|---|---|
| [docs/PRD.md](docs/PRD.md) | 产品需求、功能清单（P0/P1/P2）、验收指标 |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 架构、选型决策（ADR）、数据流、数据库设计、平台矩阵 |
| [docs/ROADMAP.md](docs/ROADMAP.md) | 里程碑 M0-M7、验收标准、风险跟踪 |
| [CLAUDE.md](CLAUDE.md) | AI 辅助开发规约与硬约束 |

状态：**v0.10.40**（2026-12-17，正式发版）。队列 HUD 位置固定不变，行内补全卡片出现时贴到 HUD 右侧、上下居中（右侧放不下才翻左侧），消除仅有 HUD 与卡片出现之间 HUD 左移闪烁。上一版 v0.10.39：队列 HUD 在行内补全卡片可见时改为贴卡片左侧（放不下才翻右侧）；并修复 Edge 等 Chromium 宿主里队列 HUD 出现慢/不跟手：独立锚点探测成功后刷新复用时刻、250ms 节流，不再每键重跑 UIA 导致逻辑线程积压。上一版 v0.10.38：队列 HUD 在输入法候选窗出现时与行内补全卡片走同一避让规则（优先抬到候选窗上方，上方放不下挪到右侧），单独显示时也能避开候选窗；同时补上候选窗弹/收时的落位重算触发链。上一版 v0.10.37：企业微信定位彻底改用 32 位 TSF 信标真光标（DLL 注入 + `GetTextExt`），移除窗口几何/最近点击点估算：有真光标才显示主弹窗/行内补全/队列 HUD，失焦或拿不到直接隐藏；TSF 坐标按宿主窗口 DPI 与所在屏 DPI 精确归一化，修复 system-aware 企业微信在 100% 副屏上坐标翻倍导致跟不住的问题；另含 x86 信标后台预热。微信继续使用 UIA/TSF 优先 + 空框 BBox/输入区几何兜底。详见 CHANGELOG。

待办：macOS 真机验证（M6a）与几项交互手动点验，清单见 [docs/ROADMAP.md](docs/ROADMAP.md) 的「遗留手动验证登记」。

前身：Windows 版 ClipboardX（WPF，../clipboard），其交互行为是本项目的规格书。老版历史**首次启动自动导入**（自动发现 WPF 数据目录，随后写标记不再重复；手动重跑 `clipx --import-wpf <db>`），容量设置一并跟随。

## 从老版 WPF ClipboardX 迁移

老版历史在 clipx 首启时**自动导入**，无需手工操作。导入之后还有一件事要做：**让老版退休**——它若仍在运行或开机自启，会出现两套剪贴板监听并行、热键相撞、历史双写的分叉。

clipx 会探测老版状态（安装目录 / 数据根 / 是否在跑 / 是否仍自启），并在「设置 → 关于」给出「老版 ClipboardX 迁移收尾」卡片：

1. 点**「停用老版开机自启」**——只删自启项（HKCU Run 值 + 登录计划任务），**不动老版的程序与历史数据**。
   - 老版以**管理员模式**启动时，其自启任务为最高权限注册，普通权限删不掉。此时提示会告知「需管理员权限」并保留按钮，**以管理员身份重新运行 clipx 再点一次**即可（或直接运行老版卸载程序）。
2. 确认 clipx 里能查到老数据后，运行**老版自己的卸载程序**。
   - ⚠️ 卸载向导会问「是否同时删除配置与历史记录」，**必须选「否」**——选「是」会递归删除 `%LocalAppData%\ClipboardX`（历史库就在这里）。

老版路径参考（Windows）：程序 `%LocalAppData%\Programs\ClipboardX`，数据 `%LocalAppData%\ClipboardX`。迁移路径与老版更新通道的可行性研究见 [docs/migration-research.md](docs/migration-research.md)。

## 便携版（解压即用，U盘随身带）

clipx 默认就是便携数据布局：**所有数据都在 exe 同级 `Data/` 目录**（历史库 `clipx.db`、设置 `settings.json`、预览图、OCR 模型、密码库会话），不写注册表、不依赖用户目录。

- **安装版**：`clipx-*-setup.exe`，装到 `%LocalAppData%\clipx`，`Data/` 自然就在它下面。
- **便携版**：`clipx-*-win-x64-portable.zip`，解压即用（首次启动自动建 `Data/`，需目录可写——U盘/任意文件夹都行，`Program Files` 下会失败）。
- **迁移**：整个文件夹（含 `Data/`）整体拷走、换盘符即完成迁移，开机自启除外（计划任务里记的是绝对路径，换位置后重设一次）。
- 便携版**不自动更新**（避免多份拷贝分叉），有新版时手动下载覆盖即可，`Data/` 原地保留。
