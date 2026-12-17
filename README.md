# clipx

跨平台剪贴板管理器：Rust + Slint 原生渲染，常驻托盘，热键呼出不抢焦点弹窗，SQLite 持久化，拼音搜索，内建 OCR（Windows Media OCR / macOS Vision / Linux Tesseract）。

目标：Windows / macOS / Linux 全平台，常驻内存 10-30MB。

| 文档 | 内容 |
|---|---|
| [docs/PRD.md](docs/PRD.md) | 产品需求、功能清单（P0/P1/P2）、验收指标 |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 架构、选型决策（ADR）、数据流、数据库设计、平台矩阵 |
| [docs/ROADMAP.md](docs/ROADMAP.md) | 里程碑 M0-M7、验收标准、风险跟踪 |
| [CLAUDE.md](CLAUDE.md) | AI 辅助开发规约与硬约束 |

状态：**v0.10.34**（2026-12-17，正式发版）。修复 v0.10.33 回归：恢复主弹窗同步 TSF 精确定位；移除打字期 TSF 注入与钩子里的 ToUnicodeEx 查询（不再干扰微信/输入法）；队列 HUD 与行内补全恢复「真实 caret 优先，拿不到再用最近左键落点 + 键盘输入会话」，对无 caret 宿主做短退避避免重复等 UIA。此前 v0.10.33 删除微信/企业微信几何特判与白名单。详见 CHANGELOG。此前 v0.10.28 含 GPUI 剪贴板交互收敛（双击永远粘贴、Alt+点击门闩、行内回车粘贴、Esc 分层、高亮横排）、密码库 bw serve 生命周期修复、外观菜单精简；v0.10.27 的 listary 计划第 1–9 步：性能基线 harness、融合排序（默认列表纯时间序）、隐私 Ignore 名单、拼音多音/模糊、会话增量、事件驱动+UIA 直驱 WPS、findx 下推、热路径零拷、高 IL 降级，详见 CHANGELOG。此前已定版摘录：v0.10.13（2026-10-23）。落点跟随修正：TSF 信标提到 30 秒光标缓存之前（修「只有第一下对、后面位置不变」），退化矩形不再计入信标黑名单、冷却 60s→6s、阈值 2→3（修「偶尔首次位置不对」——在会话列表这类非输入区呼出两次，曾把整个进程拉黑一分钟，期间点回输入框也只吃启发式假点），首次装钩超时 400→600ms；新增 `--caret-probe` 定位分支诊断。v0.10.12 秒搜（Everything 链路 release 死锁修复，单查热路径 12–33ms；FileJump 常驻 worker 覆盖式投递，去掉每键 150ms 白等；引擎可选 Everything/FindX，都没装时内置递归兜底）、32 位宿主光标信标与跨位数上传框跳转（企业微信 / WPS / 腾讯会议等一批 32 位应用同时受益）。v0.10.11 TSF 光标信标：像素级呼出定位（DLL 注入），Electron 类应用面板精确跟随输入光标，输入法零干扰。Windows 全功能日用，对齐并超越 WPF 1.9.8；另含首次启动自动导入老版 WPF 历史（含已做过的 OCR）、弹窗质感（自绘滚动条 / 内高光 / 过渡动画）、检索体验（拼音命中高亮、空格分词交集、不完全拼音可高亮）、图上 OCR 选词、可选 OCR 精度拓展包（`--features ocr-rapid`）、文档型文件预览（docx/pptx/xlsx/pdf/文本）、应用内自动更新（带下载进度条与右下角提示条反馈；设置含「关于」页，托盘菜单精简为高频 6 项）。修复快速查找 / 文件跳转浮层呼出瞬间表头与底栏整块不渲染的问题（Slint 软件渲染器增量重绘所致）；更新中心重做——关于页集中展示检查/下载状态与进度，两个更新开关（启动检查 / 自动安装）并入，发现新版本时才出现「下载并安装」。Windows 上可关 `ClipboardX-filejump.exe`，剪贴板 + FileJump + Explorer 打字查找单进程，内存目标 10-30MB。安装包脚本 `scripts/clipx.iss`。v0.10.9 修**批量粘贴在 Cursor 等 Electron 应用里「时好时坏」**（剪贴板写入改为单次 OpenClipboard 内原子写 + 真实等待重试；旧路径是 clear/set 两次独立打开、且重试只 `Sleep(0)` 等于没重试；批量推进改「按下武装、松开消费」，修饰键只信自记账位——旧实现 Ctrl 比 V 先松开会丢一次推进；`cursor`/`code` 收回终端判定，不再把编辑器/对话输入框的 Ctrl+V 换成 Shift+Insert）与**检索卡顿**（拼音列从含图片 BLOB 的 payloads 抽到独立窄表，单次检索 47ms → 3~5ms；升级不再重建 FTS）。v0.10.10 修**弹窗「所有按键监听失效」**（Alt armed 位跨会话残留：Alt+\` 隐藏时吞 Alt↓ 置 armed、Alt↑ 未消费残留，下次呼出时把系统见过的 Alt↑ 吞掉 → 系统认为 Alt 一直按着 → 所有普通键被判成修饰组合放行给前台应用；修法：显隐切换清 armed + 呼出/看门狗自愈「系统物理态 vs 钩子记账位」错位）。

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
