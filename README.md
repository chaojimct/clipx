<div align="center">

<img src="site/assets/shots/hero-main.webp" alt="clipx v0.16.0 深色主题真实界面：主面板与 Markdown 富文档预览" width="100%" />

<br/>

[![Release](https://img.shields.io/github/v/release/chaojimct/clipx?style=flat-square&color=14b8a6&label=release)](https://github.com/chaojimct/clipx/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/chaojimct/clipx/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/chaojimct/clipx/actions/workflows/ci.yml)
[![Platform](https://img.shields.io/badge/platform-Windows%20%C2%B7%20macOS%20%C2%B7%20Linux-0ea5e9?style=flat-square)](#平台支持)
[![Built with](https://img.shields.io/badge/built%20with-Rust%20%2B%20GPUI-f97316?style=flat-square)](https://www.rust-lang.org/)
[![License](https://img.shields.io/badge/license-MIT-64748b?style=flat-square)](LICENSE)

**一个快、轻、悦目的原生剪贴板管理器与输入增强工具。**
Windows 为主力平台（完整能力），macOS 核心链路可用，Linux 构建骨架；全部数据本地 SQLite 存储，无账号、无云同步。

[🌐 官网 / 介绍页](https://chaojimct.github.io/clipx/) · [⬇️ 下载最新版](https://github.com/chaojimct/clipx/releases/latest) · [📜 更新日志](CHANGELOG.md) · [📚 文档索引](#文档索引)

<sub>当前版本 **v0.16.10**（2026-12-30） · 数据库 schema **v13**</sub>

</div>

---

## ✨ 为什么是 clipx

| | 亮点 | 说明 |
|---|---|---|
| 🟢 | **全局悬浮球** | 桌面常驻的队列环：不占任务栏、不抢焦点，随时看到剪贴板状态。单击呼出面板、双击直接粘贴队首、右键切换模式与预览；可拖到任意位置并记住，三档尺寸（小 / 标准 / 大），环心可显示内容预览 |
| 🔁 | **FIFO / LIFO 两种特殊队列模式** | 一次整理多条、按顺序连续粘贴：`Alt+点击` 入队 / 出队，`Enter` 贴下一条并出队，`Ctrl+Enter` 整队一次贴完，`Alt+/` 在 普通 → LIFO → FIFO 间循环。顶栏、列表角标与悬浮球环弧实时显示队列剩余条数与下一条 |
| ⚡ | **呼出不抢焦点** | 热键（默认 `Ctrl+``，可改 `Alt+`` 或接管 `Win+V`）唤出无焦点置顶面板，直接打字搜索、回车粘贴，前台应用焦点全程不丢 |
| 🔒 | **纯本地、零依赖** | Rust + GPUI 原生渲染，无 Electron / 无 WebView；SQLite（WAL + FTS5）单文件存储，所有数据都在 exe 同级 `Data/`，整个目录可随盘迁移 |
| 🔍 | **中文搜索到位** | 全拼、首字母、次读音与常见模糊音（`z/zh`、`c/ch`、`s/sh`、`an/ang`、`en/eng`、`in/ing`）开箱即用；检索中空格分词 AND，命中高亮 |
| ⌨️ | **主面板效率操作** | **快捷短语**（右键设为短语、`面板主键+Tab` 只看短语、设置里管理）；`Ctrl+1…9` 快贴前 9 条、`Shift+↑↓` / `Shift·Ctrl+单击` 多选连贴；`Tab` 在 全部 → 文本 → 图片 → 文件 间循环，代码 / 链接 / 颜色 / 短语在底栏「类型」菜单点选；`Space` / `Ctrl+Space` 预览、`Ctrl+P` 置顶、`Del×2` 删除、`Shift+Enter` 贴 OCR 文字；右键可编辑文本、作为文件或 JSON 粘贴 |
| 🛡️ | **隐私与数据可控** | 托盘一键暂停采集、退出清空历史（保留短语）、标题 / 内容关键词过滤、系统标记为敏感的剪贴板内容自动跳过（密码管理器不落库）、排除应用不触发热键；历史 JSON 导出 / 导入（合并去重）、打开数据目录、清理非固定条目（主面板「更多」菜单里点两下确认） |
| 📚 | **不只能存文本** | 文本 / 富文本（原 HTML 格式粘回 Word / 浏览器）/ 图片 / 文件列表全采集；Office、Markdown、PDF、ODF 原生渲染预览，图片 OCR 与二维码识别、文字可拖选复制；链接条目自动抓标题 / 概述 / 图标，颜色条目直接出色块 |
| 🧩 | **输入增强五件套** | **文件夹快速跳转**（`Ctrl+G`）、**文件快搜**（FindX / Everything / Spotlight）、**预览窗格替代**（`IPreviewHandler`）、**空格预览**（Quick Look 式）、**图片 OCR**；再加行内补全、光标定位与密码库只读填充 |
| 🔌 | **MCP 服务：让 Agent 读懂剪贴板** | 默认关闭的本机只读 MCP 服务：把历史记录以 5 个只读工具（列最近、全文与 OCR 搜索、读单条、统计、来源）开放给 Claude Desktop / Cursor / VS Code / Windsurf / Claude Code；Streamable HTTP + Bearer 令牌仅监听 `127.0.0.1`，另有 `--mcp-stdio`；设置页集中展示运行状态、端点、请求统计与工具清单，并给各客户端**一键写入 / 合并配置**（自动带上令牌、保留其他 MCP 服务），未安装或无法安全合并时改为复制片段不改原文件 |
| 🎨 | **外观与可选增强** | 面板右上角外观菜单：液态玻璃 / 亚克力、列表 / 平铺、三档密度、6 种主题色（青绿 / 雾蓝 / 靛紫 / 玫红 / 琥珀 / 翠绿）与透明度；面板宽高、弹出位置、点击外部隐藏、双击间隔可调；行内补全与 Bitwarden / Vaultwarden 只读填充按需开启 |
| 🌍 | **全界面多语言 & 引导** | 简体中文 / 繁體中文 / English 覆盖**主弹窗、悬浮球、设置、引导页与全部对话框**，切换即时生效；首次安装与升级均为 10 步引导，悬浮球与队列排在最前，新增**主面板效率巡礼**与热键步的「按住方向键 / 连点轮选」说明，「输入增强五件套」与「可选插件（行内补全 / 密码库 / MCP 服务）」逐项带开关与试用指引 |

---

## 📸 界面预览

> 以下均为 **clipx 正式版在 Windows 上的真实界面实拍**（深色主题 · 亚克力材质；引导页实拍沿用 v0.14.0 界面），未做界面重绘；官网另有[完整画廊，支持点击放大](https://chaojimct.github.io/clipx/#shots)。

<p align="center">
  <img src="site/assets/shots/shot-floatball-queue.webp" alt="全局悬浮球 × FIFO / LIFO 两种特殊队列模式：真实界面实拍" width="100%" />
</p>

**全局悬浮球 × FIFO / LIFO 两种特殊队列模式**：左为 **FIFO 先进先出**（蓝色队列环，行角标 1 → 2 → 3 按加入顺序整组贴完）；右为 **LIFO 后进先出**（琥珀色队列环，从最新一条往回贴，队首实时预写回剪贴板）。悬浮球大号模式常驻桌面：环心预览 + 进度弧 + 剩余条数徽标，单击呼出面板、双击直贴队首、右键切换模式。

<p align="center">
  <img src="site/assets/shots/shot-onboarding-floatball.webp" alt="引导页第 2–3 步：全局悬浮球配置，以及默认普通模式下的 FIFO / LIFO 两种特殊队列模式介绍与一键试用" width="100%" />
</p>

**引导页 · 紧跟欢迎页的第 2–3 步**：先带你配置**全局悬浮球**（显示开关、小 / 标准 / 大三档尺寸、环心预览开关）；队列步**默认保持普通模式、不做三选一**，只并排介绍 **FIFO · 先进先出** 与 **LIFO · 后进先出** 两种特殊模式，各自带「试用一下」——自动放入最多 3 条示例、卡片高亮并显示剩余条数，点「结束试用」或离开该步即恢复普通模式、清掉示例。并附「如何触发 / 如何操作 / 快速试用」三行说明与「贴完自动回普通模式」等开关，全部即时保存生效。

<p align="center">
  <img src="site/assets/shots/shot-onboarding-features.webp" alt="引导页「主面板里的效率操作」中 / 英实拍：数字快贴与多选、快捷短语、快捷键与类型筛选、右键菜单与粘贴为文件、隐私与数据、外观与可选增强" width="100%" />
</p>

**引导页 · 主面板效率巡礼（第 6 步，升级引导同样包含）**：六张不重复的卡片讲清面板里的隐藏能力——**数字快贴与多选**（`Ctrl+1…9`、`Shift+↑↓` / `Shift·Ctrl+单击`）、**快捷短语**（右键设为短语、`面板主键+Tab` 只看短语）、**快捷键与类型筛选**（`Space` 预览、`Ctrl+P`、`Del×2`、`Tab` 八档循环（与底栏「类型」菜单同序））、**右键菜单与粘贴为文件**（编辑文本 / OCR / 作为文件或 JSON 粘贴 / 默认粘贴到文件）、**隐私与数据**（暂停采集、退出清空、关键词过滤、JSON 导出导入、敏感格式自动跳过）、**外观与可选增强**（右上角材质 / 布局 / 密度 / 主题色 / 透明度；行内补全与密码库入口）。呼出热键步补上「**按住方向键 · 连点轮选，松开直接粘贴且不外泄方向键**」，粘贴步补上富文本还原与「粘贴到文件」小贴士，OCR 卡补上二维码与 `Shift+Enter` 贴文字。

| 英文界面 · 主弹窗与悬浮球 | 英文界面 · 引导页第 2–3 步 |
|---|---|
| <img src="site/assets/shots/shot-popup-en.webp" alt="English UI：Clipboard popup、模式标签 Normal/FIFO/LIFO、筛选 All、底部提示与 Unlock 全量英文" width="100%" /> | <img src="site/assets/shots/shot-onboarding-i18n.webp" alt="English onboarding：Global floating ball 与 Batch queues: FIFO & LIFO 两屏" width="100%" /> |
| 标题 / 条目计数 / 模式标签 / 筛选 / 时间 / 底部快捷键提示 / 解锁状态全部英文化，悬浮球同样跟随当前语言。 | 引导页全部步骤、开关与「Trigger / How / Try it」操作指引均提供英文（以及简体、繁體中文），切换语言无需重启。 |

| 主面板 + 图片预览与文字识别（OCR） | 即打即搜 + 富文档原生预览 |
|---|---|
| <img src="site/assets/shots/shot-image-ocr.webp" alt="主面板 + 图片预览与文字识别（OCR）" width="100%" /> | <img src="site/assets/shots/shot-search-doc.webp" alt="搜索命中高亮与 Markdown 富文档独立预览" width="100%" /> |
| 原图色彩还原，底部标明识别行数；截图、复制的图片与文件条目里的图片自动 OCR 入库，既能被搜索命中，也能在图上选词、框选复制。 | 全拼、首字母、模糊音与路径都能命中并高亮；右侧原生渲染 Markdown 表格与标题层级，正文可拖选、双击选词并直接复制。 |

| 引导页 · 输入增强五件套 | 设置 · 插件逐项可控 |
|---|---|
| <img src="site/assets/shots/shot-onboarding-enh.webp" alt="升级引导「输入增强五件套」上下两屏" width="100%" /> | <img src="site/assets/shots/shot-settings.webp" alt="设置窗口：OCR 拓展与预览窗格" width="100%" /> |
| **文件夹快速跳转、文件快搜、预览窗格替代、空格预览、OCR** 逐项讲清「如何触发 / 如何操作 / 快速试用」，每项带启用开关，切换即时生效并保存。 | 13 个分组集中在一个设置窗：OCR 精度引擎模型按需下载、离线可用；预览窗格注册为系统 IPreviewHandler，覆盖 74 种格式、可一键恢复；MCP 服务页集中展示运行状态、端点、统计、工具清单与 Agent 一键添加。 |

<p align="center">
  <img src="site/assets/shots/shot-onboarding-done.webp" alt="引导完成页「一切就绪」：配置摘要" width="100%" />
</p>

**引导完成 · 一切就绪**：收尾给出当前配置摘要（呼出键、粘贴方式、外观主题、全局悬浮球、队列模式与输入增强 5 / 5 项已启用），可直达设置或立即开始；之后也能从托盘右键「新手引导」随时重看。

---

## 🧭 功能总览

### 全局悬浮球与特殊队列模式（FIFO / LIFO）
- **全局悬浮球**：桌面常驻的队列环，不占任务栏、不抢焦点。**单击**呼出主面板，**双击**直接粘贴队首（始终直贴，不入队），**右键**打开菜单（普通 / FIFO / LIFO、内容预览、打开或关闭面板、设置…）；可拖到任意顺手位置并记住，三档尺寸（小 / 标准 / 大），「环心显示内容预览」可开关（开 = 图片缩略图 / 文本摘要 / 域名或色块，关 = 仅类型字形）。
- **两种特殊队列模式**：`Alt+/` 循环切换 `普通 → LIFO → FIFO → 普通`，也可点顶栏模式标签或悬浮球右键切换；队列非空时新复制的内容会自动入队，贴空后（开启「贴完自动回普通模式」时）自动回到普通模式。
- **入队 = `Alt+点击`** 条目（再按一次出队）；**双击始终直接粘贴、不入队**。
- **FIFO 先进先出**：先加入的先贴，按加入顺序整组贴完；**LIFO 后进先出**：最后加入的最先贴，从最新一条往回贴。
- **出队粘贴**：`Enter` 贴下一条并出队；`Ctrl+Enter`（或全局 `Ctrl+Shift+V`）按顺序一次贴完整队并清空。
- **状态可见**：顶栏模式标签、列表行角标（1 / 2 / 3…）与悬浮球队列环（进度弧 + 光点 + 剩余条数徽标 + 环心即队首）实时同步；队首变化时自动预写回剪贴板，直接 `Ctrl+V` 也能贴出下一条。
- 队列 HUD 按**独立锚点**原地落位，行内补全卡片从 HUD 右侧出现（右侧放不下才翻到左侧），不闪烁不偏移。

### 剪贴板历史
- 采集文本、富文本（HTML）、图片与文件列表，**blake3** 强哈希去重；单次原子快照避免并发剪贴板竞争把富文本误判成纯文本。
- **SQLite（WAL + FTS5）** 持久化，schema **v13**；keyset 分页 + 搜索下推 store，万条历史不卡顿。
- `payload_search` 窄表 + 触发器同步拼音字段，列表查询不碰图片大字段；缩略图与载荷按需加载、用后即释。
- 置顶、来源应用、保留天数、容量上限（总条数 / 图片条数 / 单图体积）、标题 / 内容关键词过滤与敏感内容跳过；总条数与图片条数分别按容量裁剪，置顶条目永不被裁剪。

### 主面板（GPUI 原生）
- 无焦点置顶窗，键盘输入走低级键盘钩子 + 独立键映射表（见 [KEYMAP.md](docs/KEYMAP.md)）。
- 外观可配置：亮 / 暗 / 跟随系统、液态玻璃 / 亚克力材质、列表 / 平铺布局、三档密度、6 种主题色（青绿 / 雾蓝 / 靛紫 / 玫红 / 琥珀 / 翠绿）、透明度滑杆；**面板右上角的外观菜单**即可直接调整。设置里还可调面板宽度（280–1200）/ 最大高度（200–900）/ 预览行数（1–10）、弹出位置（光标处 / 鼠标处）、点击外部隐藏（任意点击 / 仅切换应用）与双击间隔（150–1000ms）。
- 预览面板：文本、图片（真实色彩）、OCR 文本与图上文字框选复制、富文档原生渲染、**链接 OG 卡片**（按需抓取 title / description / favicon，本地缓存 7 天、失败 6 小时）、**颜色条目色块预览**与代码识别。
- **多文件条目**预览逐文件切换（缩略图条、`<` `>`、`←` `→`、`PgUp` / `PgDn`），每个文件独立加载图片 / OCR / 富文档 / PDF / 纯文本预览。
- 文档文字可选中复制：docx / Markdown / pptx / xlsx / PDF 文本层 / 纯文本 / 代码均支持拖选、双击选词，`Ctrl+C` 直接复制选区并入库。
- 顶栏图钉可临时钉住弹窗（不随失焦/粘贴隐藏）；条目 `Ctrl+P` 置顶；顶栏 FIFO / LIFO 标签双击可钉住当前队列模式。

### 快捷短语与面板效率操作
- **快捷短语**：历史条目右键「**设为快捷短语** / 修改快捷短语」；设置 → 记录与检索 内置**短语管理器**（新增、选行、修改触发词与内容、删除；短语候选按触发匹配与使用次数排序）；类型筛选含「短语」；`面板主键+Tab` 切换**只看短语**；行内补全候选也会带出短语。
- **数字快贴**：`面板主键 + 1…9`（面板主键默认 `Ctrl`，可在设置改为 `Alt` / `Win` / `CapsLock`）按当前可见序号直接粘贴第 1–9 条。
- **多选连贴**：`Shift+↑↓` 连选、`Shift+单击` 选区、`Ctrl+单击` 加减选；`Enter` 一次粘贴全部选中条目，`Ctrl+Enter` 换行连贴 / 队列整队贴完；`Alt`（或按住呼出键）+ 单击入队，中键预览。
- **导航与常用键**：`↑↓` 选择、`←→ / PgUp / PgDn` 翻页、`Home / End` 首尾；空查询 `Space` 预览，检索中 `Space` 作分词 AND、`Ctrl+Space` 强制预览；`Ctrl+P` 置顶 / 取消置顶；`Del×2` 两段确认删除；`Shift+Enter` 把当前图片的 OCR 文字直接粘贴到前台窗口；`Esc` 逐级关闭菜单 / 预览 / 搜索 / 面板。
- **类型筛选与内容识别**：`Tab` 循环切换 **全部 → 文本 → 代码 → 图片 → 链接 → 颜色 → 文件 → 短语** 八档（与底栏「**类型**」下拉八项同序，键盘与菜单是同一套）；自动识别链接（OG 卡片）、颜色（色块）与代码；右键「**只看来自 X**」按来源应用过滤。

### 右键菜单与转换
- 条目右键：**编辑文本**（就地文本编辑浮层改完写回历史）、**设为 / 修改快捷短语**、**OCR 粘贴 / 复制文字**、**打开文件 / 在文件管理器中定位**、**复制路径**、**图片另存为**、**只看来自某应用**、**批量粘贴**（全部条目）、**复制密码库账号**。
- **作为文件粘贴**：把条目落成一个临时文件再以 `CF_HDROP` 粘贴；**粘贴为 JSON 文件**：落盘格式化 JSON（含 `kind` / `preview` / `source_app` / `text` / `files` / `ocr` 等字段），方便脚本消费或调试。
- **粘贴到文件（默认开启）**：在桌面 / 资源管理器没有输入框时，文本或图片会先落成 `clipx-YYYYMMDD-HHMMSS` 时间戳文件再粘贴；可在设置里关闭，右键也能随时手动改选「作为文件粘贴 / 粘贴为 JSON 文件」。
- **富文本还原**：采集的 HTML 会按原格式写回剪贴板，粘到 Word / 浏览器保留粗体、链接、列表等格式；不支持富文本的目标自动降级为纯文本。

### 隐私与数据管理
- **暂停采集**：托盘右键或设置里一键暂停 / 恢复剪贴板监听。
- **退出清空历史**：设置开关「退出时清空历史」——仅清空历史条目，**快捷短语保留**。
- **不记录过滤**：「不记录标题含 / 不记录内容含」关键词过滤（空格或逗号分隔多词，命中整条丢弃）。
- **系统敏感格式门**：Windows 监听 `ExcludeClipboardContentFromMonitorProcessing`，macOS 识别 `nspasteboard` 的 concealed / transient 类型；密码管理器等应用标记为敏感的剪贴板内容不落库、不进入历史。
- **排除应用**：设置 → 高级 可维护应用名单，前台属于这些进程时**全局热键不触发**；可从「最近进程」直接拾取添加。
- **导出 / 导入**：「导出历史…」将完整副本写入 `Data/clipx-export.json`，可在另一台机器用「导入历史…」按内容去重合并；支持打开数据目录。
- **清理与容量**：两段确认清空历史 / 清空非固定条目；容量按最大条数 / 图片条数 / 单图体积裁剪，置顶条目不参与裁剪；全部数据都在本地 `Data/`（SQLite + 附件 + OCR 模型 + 链接缓存），无账号、无云同步、无遥测。

### 按住功能键 + 方向键 / 连点轮选
- 面板呼出后**按住功能键**（`Alt+`` 的 Alt、默认 `Ctrl+`` 的 Ctrl、`Win+V` 的 Win）：
  - `↑` / `↓` 上下选择，`←` / `→` 左右翻页（多文件预览逐文件切换，否则滚一屏）；
  - 导航即算「轮选过」，**松开功能键直接粘贴当前条并关窗**；
  - 带功能键的方向键全部被面板吞掉，**不穿透**系统（`Win+↑/↓/←/→` 贴靠 / 最大化、`Alt+←/→` 前进后退都不会触发）。
- **连点轮选**：面板已打开且功能键未松开时，继续连点呼出键（`Alt+``、`Ctrl+``、`Win+V` 均适用）可循环选中下一条，松手直接粘贴。

### 行内补全与浮窗跟随
- **行内补全**（默认关闭，可开启）：在输入位置就地预览匹配的剪贴板 / 短语条目，`Tab` 补全；支持**智能（前缀优先 + 拼音 / 子串宽召回） / 仅原文前缀 / 包含**三种匹配方式，可配置**排除应用**列表；候选按短语前缀、原文前缀、应用亲和、置顶与使用频率稳定排序，过长或多行内容自动过滤 / 截断，对 IME 组合输入与终端做兼容处理。
- **光标定位栈**：TSF 信标 DLL 注入（x64 / x86）+ `ITfContextView::GetTextExt` 真实插入点，配合 UIA / 传统光标 / 控件几何回退；按宿主窗口与所在屏 DPI 精确归一化，支持多屏与混合缩放。
- **只读场景选区锚点**：无法输入光标的应用 / 网页中，拖选或双击选词并 `Ctrl+C` 后，队列 HUD 以选区收笔点为锚点展示；点击别处、切换前台窗口、开始打字或闲置超时后自动失效。
- 浮窗跟随**平滑动画**（默认开启，可配置关闭）：约 150ms 缓出滑动，目标连续变化从当前位置接续、不回跳；锚点探测按耗时自适应节流（快 120ms / 中 280ms / 慢 650ms），避免高负载窗口拖慢跟随。
- **接受补全的剪贴板保护**：`Tab` 接受前备份原剪贴板文本，粘贴完成后自动恢复；目标窗口权限较高时改为写入完整文本并提示手动 `Ctrl+V`，写入 / 恢复失败会明确提示，不静默丢内容。
- **自检诊断**：设置 → 行内补全 内置 `Data/inline_focus.log` 说明；开启 `CLIPX_DEBUG=1` 后日志会记录守卫原因（已禁用 / 自身窗口 / 终端 / 密码框 / 排除应用）、匹配数量、跟随耗时与接受结果。

### OCR 识别、二维码与富文档预览
- 默认启用 **RapidOCR**（ONNX / PP-OCRv6 small，DirectML 加速），模型按需下载到 `Data/ocr-models/`；失败或未启用时回退 Windows Media OCR；macOS 使用系统 Vision。
- 识别结果保留行框与词框：预览图上悬停高亮、单击选词、框选多行按阅读序复制；`Shift+Enter` 在面板里直接把当前图片的 OCR 文字粘贴到前台窗口；文件条目内的图片自动进入 OCR 队列（schema v13 `file_ocr` 表）并可被搜索命中。
- **二维码本地识别**（`rqrr`，不联网）：预览里在图片上画出定位框，可复制二维码内容或打开其中的链接。
- **富文本原样粘贴**：采集的 HTML 在粘贴时写回剪贴板，粘到 Word / 浏览器保留格式；不支持富文本的目标自动降级为纯文本。
- 富文档复用两个独立库：
  - **`xdoc-model`**：纯解析 / 版式模型（无 UI 依赖）——docx / doc / odt / msg、xlsx / xls / ods / csv、pptx / ppt / odp（绝对坐标版式、图片裁切 / 旋转 / 翻转、备注）、Markdown、RTF（文本摘录）、PDF（纯 Rust `hayro` 页面光栅 + 文本层，不打包 pdfium）。
  - **`xdoc-gpui`**：GPUI 原生渲染——docx / markdown 虚拟滚动、xlsx 多工作表虚拟表格、pptx 按页虚拟滚动（首屏前 3 页秒开 + 后台补全）、PDF 纸张样式单页渲染；`SelectableStyledText` 让文档文字可拖选复制。
- 解析上限与降级：结构化文档 64 MB、Markdown 16 MB；超限或失败自动降级元数据卡，预览永不 panic。

### 系统级输入增强（五件套）
- **📁 文件夹快速跳转（`Ctrl+G`）**：在任意「打开 / 保存」对话框呼出，**收藏 / 最近文件夹 + 模糊搜索**，敲几个字直达目标目录。Windows 通过 `ClipboardXShellNavigate` 原生 DLL 检测对话框并注入路径（兼容 WPS 等常见对话框，误判已排除）；macOS 通过 AX 识别 open / save panel 并以 `Cmd+Shift+G` 跳转。
- **🔎 文件快搜**：在资源管理器（或桌面）直接打字即搜，**当前文件夹优先、再延伸全盘**；`↑↓` 选择、`←→` 翻页、`Ctrl+1…9` 快选、`Enter` 定位、`Esc` 关闭。Windows 优先 **FindX** 拼音检索、**Everything** 兜底，均未安装时退回当前目录枚举；macOS 使用 **Spotlight**（`mdfind`）。
- **🪟 预览替代（`IPreviewHandler` 预览窗格）**：把 clipx 注册为资源管理器的预览窗格处理器（HKCU，自动备份并覆盖原处理器，可一键恢复），选中文件右侧即出原生渲染预览，替代系统自带预览控件；覆盖**图片、PDF、Office、Markdown、文本代码**等。由同一个 GPUI `PreviewFloat` 贴齐预览子窗渲染：浮窗与预览子窗**逐像素一致**，**拖动资源管理器实时跟随**（≈200ms 心跳自愈矩形与 z-order）；支持异步 OCR 与本地二维码识别（`rqrr`，不联网）。
- **⚡ 空格预览（Quick Look 式）**：资源管理器选中文件按 `空格` 就地弹出预览浮窗，再按 `空格` / `Esc` 关闭；图片、文档、表格、幻灯片、PDF、文本代码原生渲染、可拖选复制；点击别处或焦点进入编辑框自动收起；修饰键放行（`Shift+滚轮` 横向滚动不闪退）；与右侧预览窗格可同时使用。
- **🔤 OCR 识别**：截图、复制的图片与文件条目内图片自动 OCR 入库并参与搜索；默认 **RapidOCR**（ONNX / PP-OCRv6 small，DirectML 加速，模型按需下载），失败回退 Windows Media OCR，macOS 使用 Vision；行框 / 词框悬停高亮、单击选词、框选多行按阅读序复制（详见上方「OCR 识别、二维码与富文档预览」）。

### MCP 服务：给 Agent 的只读剪贴板接口（可选，默认关闭）
<img src="site/assets/shots/shot-mcp-settings.webp" alt="clipx v0.16.0 设置 → MCP 服务 实拍：服务状态、5 个只读工具与 Agent 一键添加" width="100%" />

- **入口与开关**：**设置 → MCP 服务**（或托盘右键「MCP 服务」直达）。默认关闭；开启后随主进程在 `127.0.0.1:52888` 启动 Streamable HTTP 端点（`/mcp`，端口可改 1024–65535），首次开启自动生成 32 位十六进制 Bearer 令牌并保存在本机设置中（界面不明文展示），之后开关复用同一令牌，已写入客户端的配置不失效。
- **5 个只读工具**：`list_recent_clipboard`（最近记录，支持类型 / 置顶 / 游标分页）、`search_clipboard`（深度搜索：正文、富文本、文件名、全文与 **OCR 文字**，支持中文 / 拼音 / 模糊音）、`get_clipboard_item`（文本截断、HTML、文件列表、图片尺寸 / MIME / 字节数 + OCR 文本，不返回图片二进制）、`get_clipboard_stats`、`list_clipboard_sources`。全部标注只读，**不写剪贴板、不写数据库**。
- **信息展示**：服务状态（运行中 / 未启用 / 失败原因）、端点、请求数 / 工具调用数 / 会话数 / 最近请求时间、重启服务按钮、工具清单与安全说明同页展示；令牌自动生成并保存在本机设置中、**不在界面明文展示**，一键添加或复制配置时自动携带，且复制内容不进入剪贴板历史。
- **Agent 一键添加**：Claude Desktop（写入 `claude_desktop_config.json`，走 `--mcp-stdio`；也支持命令行 `clipx.exe --mcp-stdio`）、Cursor（`~/.cursor/mcp.json`）、VS Code（用户级 `mcp.json`，`servers.clipx`）、Windsurf（`mcp_config.json`）、Claude Code（复制 `claude mcp add` 命令）、复制通用 HTTP / stdio JSON 片段。写入时**合并并保留其他 MCP 服务与顶层字段**；配置目录不存在或现有 JSON 非法时**只复制片段、不改原文件**；复制内容不会进入剪贴板历史，写入后重启客户端即可。
- **安全边界**：未启用不监听端口；仅绑定回环地址，仅放行本机 Origin 的 CORS，Bearer 令牌校验，健康检查不泄露令牌。协议细节、工具参数与故障排查见 [docs/MCP.md](docs/MCP.md)。

### 密码库只读填充（可选，默认关闭）
- **能力边界**：只对接 Bitwarden / Vaultwarden 官方 CLI（`bw`），**只读取登录类条目**填入当前登录框，不建库、不新建 / 编辑 / 删除条目、不写回密码库；笔记、卡片、身份等非登录条目不在范围内。只有启用后才会检测 / 下载 / 拉起 `bw` 与 `bw serve`，未启用时不会安装也不会启动任何后台进程。
- **接入与状态向导**：设置 → 密码库 按状态（未装 CLI / 未登录 / 已锁定 / 已解锁 / 异常）给出下一步与主操作；可一键下载官方 OSS 包（约 40 MB，SHA-256 校验），支持邮箱 + 主密码 + 2FA 登录与自建服务器 URL；常驻「运行自检」只读展示 CLI 版本、状态、`bw serve` 健康与最近错误（脱敏不泄露条目）。
- **解锁、会话与自动锁定**：主密码永不落盘，会话密钥仅留内存（`zeroize`）；「记住此设备」Windows 走 Windows Hello，macOS 走 Touch ID / 钥匙串；`bw serve` 按锁文件校验、孤儿回收、崩溃退避管理。锁定 / 登出 / 空闲超时或系统锁屏（Windows）会自动 `bw lock`、清空缓存并关闭填充窗（默认 10 分钟，可调 0/5/10/15/30/60 分钟）。
- **填充入口（默认不介入输入框）**：设置 → 密码库 → 输入框辅助 里「输入框内填充」**默认关闭**，关着时行内探针完全停摆——不在任何输入框旁画钥匙按钮、不轮询前台窗口，只用主窗检索（`Ctrl+Alt+L` / 面板 `bw ` 前缀）。打开后才出现钥匙按钮，并可按需再开「贴框自动弹出」。行内填充在各类站点上误报、贴框错位偏多，故默认收敛到主窗。
- **匹配与填充**：开启后贴框自动弹候选（350ms 焦点去抖；浏览器按地址栏 host 严格匹配，仅精确站点 / 同可注册域子域自动弹，标题与自定义词不会救无关站点，host 未知不自动弹）；`↑↓` 选择、`Enter` 全填、`Alt+1/2/3` 分填账号 / 密码 / 验证码、`Alt+Enter` 全填、`Ctrl+Alt+L` 自动填充，支持逐字打出模式（兼容 RDP / 禁止粘贴的输入框，TOTP 仍走剪贴板）；面板 `bw ` 搜索；右键可「复制账号」；可查看并清除应用关联记忆。
- **填充兜底与安全**：UIA 直填前严格确认字段角色（密码只进密码框、用户名不进密码框），失败立即中断并恢复 / 清空剪贴板；多步登录页（先账号后密码）自动补一次重探并给出「先下一步 / 回车再按热键」等下一步指引；结构化填充日志只记分支 / 结果 / 应用名，不含账号、密码、TOTP 或 host。
- **平台支持**：Windows 完整支持（UIA 直填与严格角色守卫、地址栏站点严格匹配、空闲 / 锁屏自动锁定）；macOS 通过辅助功能 API 识别安全输入框并填充，浏览器地址栏严格匹配与自动锁定的自动触发目前以 Windows 为主（macOS 可用热键 / 钥匙入口手动呼出）。

### 其他系统集成
- 托盘 / 菜单栏常驻与菜单（暂停采集、清空历史、新手引导、设置…）、全局热键、开机自启（Windows 计划任务 / macOS 登录项）、`Win+V` 替换（可选）、通知（可强制自绘通知样式）、以管理员身份启动（UAC）、单实例、GitHub Release 更新检查与可选自动更新。
- 高级设置提供**按键穿透**开关与掩码（Caps / Shift / Ctrl / Alt / Win、保留面板导航键）、穿透规则录制与规则列表。

### 国际化与引导
- **全界面多语言**：简体中文 / 繁體中文 / English，默认「跟随系统」，可在「设置 → 常规 → 界面语言」或引导页里随时切换，**即时生效、无需重启**。覆盖范围包括**主弹窗**（标题 / 条目计数 / 模式标签 / 筛选 / 重置时间 / 预览占位与报错 / 图片尺寸 / 底部快捷键提示 / 解锁状态 / 右键菜单）、**全局悬浮球**（环签与右键菜单）、**引导页**（全部步骤、开关与指引）、**设置窗口与各类对话框（含 MCP 服务页、托盘菜单与全部提示）**；英文界面见上方截图。
- **首次安装引导（10 步）**：`欢迎（语言）→ 全局悬浮球 → FIFO / LIFO 队列 → 呼出热键 → 粘贴方式 → 主面板效率巡礼 → 输入增强五件套 → 可选插件 → 外观与启动 → 完成`。**欢迎页之后立刻是悬浮球与队列**：当场开关悬浮球、选尺寸与环心预览；队列步**默认保持普通模式、不要求做选择**，只介绍 FIFO / LIFO 两种特殊模式，并各带一个「**试用一下**」按钮 —— 点击即切到该模式并放入 3 条示例，到任意窗口按 `Enter` 连贴体验，点「结束试用」或离开本步自动恢复普通模式（「贴完自动回普通 / 合并文本 / 队列 HUD」仍可当场调整）。
- **呼出热键步**除选热键与 `Win+V` 替换外，还讲清「**按住方向键 · 连点轮选**」：按住功能键点 `↑↓←→`，或按住功能键连点呼出键（`Alt+`` / `Ctrl+`` / `Win+V` 均适用）循环选下一条，**松开直接粘贴**；`↑↓←→` 由面板接管不漏给系统，`Alt+Tab`、`Alt+F4`、`Win+其他` 等系统组合仍照常放行；**粘贴方式步**补充富文本原样还原与「粘贴到文件」小贴士。
- **主面板效率巡礼（第 6 步，首次与升级均包含）**：六张不重复的卡片——数字快贴与多选、快捷短语、快捷键与类型筛选、右键菜单与粘贴为文件、隐私与数据、外观与可选增强，并附链接卡片 / 颜色色块 / 多文件预览 / 文档拖选 / 二维码 / 富文本细节提示。
- **输入增强引导**：引导页设有「输入增强五件套」专页，**文件夹快速跳转、文件快搜、预览窗格替代、空格预览、OCR** 逐项讲清「如何触发 / 如何操作 / 快速试用」，每项都带启用开关（即时保存并生效），OCR 卡同时说明二维码识别与 `Shift+Enter` 贴 OCR 文字，页脚补充多文件逐文件切换与文档正文拖选复制，无需再翻设置。
- **可选插件与外部集成引导**：设有「可选插件：行内补全、密码库与 MCP 服务」专页，讲清三个默认关闭的进阶能力如何触发、操作与快速试用；每张卡带启用开关（默认关闭、不影响主剪贴板流程、开关即时保存）。密码库卡明确只读与登录类条目边界、未启用不安装/不拉起 `bw` 进程、需要 `bw` CLI 与登录解锁，并带「去 设置 → 密码库 启用 / 下载 / 登录 →」直达入口；**MCP 服务卡**说明 5 个只读工具、HTTP / stdio 与 Agent 一键添加，未安装客户端会改为复制片段，并带「去 设置 → MCP 服务 查看端点 / 一键添加 →」直达入口。
- **升级引导（10 步）**：`本版亮点 → 全局悬浮球 → FIFO / LIFO 队列 → 呼出热键 → 粘贴方式 → 主面板效率巡礼 → 输入增强五件套 → 可选插件 → 外观与启动 → 完成`，版本更新后首次启动即可把主面板的新操作、效率功能、输入增强与可选插件完整过一遍并当场开关。
- **外观步**覆盖主题、开机自启、自动检查更新，并提示更多外观在面板右上角的外观菜单（材质 / 布局 / 密度 / 6 种主题色 / 透明度）。

---

## ⌨️ 快捷键速查

| 快捷键 | 作用 |
|---|---|
| `Ctrl+``（可改 `Alt+`` 或 `Win+V`） | 呼出 / 隐藏主面板 |
| 面板内输入 | 拼音 / 模糊音 / 前缀 / 路径实时检索；空格分词 AND 并高亮命中 |
| `↑` `↓` / `Enter` | 选择条目 / 粘贴并关窗 |
| `←` `→` / `PgUp` `PgDn` / `Home` `End` | 翻页 / 多文件预览逐个切文件 / 首尾 |
| `Space`（空查询）· `Ctrl+Space` · 中键 | 预览当前条目（检索中默认分词，`Ctrl+Space` 强制预览） |
| **按住功能键 + `↑` `↓` `←` `→`** | **上下选择 / 左右翻页，松开功能键直接粘贴（↑↓←→ 由面板接管，`Alt+Tab`、`Win+其他` 等系统组合照常放行）** |
| 按住功能键连点 `Alt+`` / `Ctrl+`` / `Win+V` | 循环选下一条，松手直接粘贴 |
| `面板主键 + 1…9` | 按当前可见序号快贴第 1–9 条（面板主键默认 Ctrl，可改 Alt / Win / CapsLock） |
| `面板主键 + Tab` | 只看快捷短语（再按恢复全部） |
| `Shift+↑↓` / `Shift·Ctrl+单击` | 连选 / 加减多选，`Enter` 多选一次连贴 |
| `Tab` | 循环切换类型筛选（全部 → 文本 → 代码 → 图片 → 链接 → 颜色 → 文件 → 短语，与底栏「类型」菜单同序） |
| `Ctrl+P` | 置顶 / 取消置顶当前条目 |
| `Del` ×2 | 删除当前条目（两段确认） |
| `Shift+Enter` | 粘贴当前图片的 OCR 文字 |
| `Alt+点击` | FIFO / LIFO 入队 / 出队（双击始终直接粘贴） |
| `Ctrl+Enter` | 按队列顺序整队粘贴并清空 / 多选换行连贴 |
| `Alt+/` | 全局切换 普通 / FIFO / LIFO 模式 |
| `Ctrl+Shift+V` | 全局批量粘贴当前队列 |
| 右键条目 | 编辑文本 / 设为快捷短语 / 作为文件或 JSON 粘贴 / OCR / 只看来自 / 另存图片 |
| `Ctrl+G` | 文件对话框跳转 |
| `Ctrl+Alt+L` | 密码库自动填充（启用后）；`Alt+1/2/3` 分填用户名 / 密码 / TOTP，`Alt+Enter` 全填 |
| 资源管理器内 `空格` | 空格快速预览选中文件 |
| `Shift+滚轮` | 预览与空格预览内横向滚动 |
| `Ctrl+C` | 复制文档正文选区并写入历史 |
| `Esc` | 逐级关闭菜单 / 预览 / 搜索 / 面板 |

完整键位与路由规则见 [docs/KEYMAP.md](docs/KEYMAP.md)、[docs/INTERACTIONS.md](docs/INTERACTIONS.md)。

---

## 🚀 安装

**Windows 10/11 x64**（[全部产物](https://github.com/chaojimct/clipx/releases/latest)）
- 安装版：`clipx-<version>-setup.exe`
- 便携版：`clipx-<version>-win-x64-portable.zip`（解压即用，目录需可写）

**macOS**：`clipx-<version>-macos.dmg`，把 `clipx.app` 拖入「应用程序」。dmg 为 ad-hoc 签名未公证，首次需右键「打开」，并在「系统设置 → 隐私与安全性 → 辅助功能」授予权限。

**Linux**：`clipx-<version>-linux-x64.tar.gz` / `clipx_<version>_amd64.deb`（当前为构建骨架，桌面后端尚未落地）。

> 首次启动与升级均进入 **10 步引导页**：先在欢迎页选界面语言，确认**全局悬浮球**（开关 / 尺寸 / 环心预览），再了解 **FIFO / LIFO 两种队列模式**（默认保持普通模式，可一键试用并自动恢复），随后选呼出热键（含按住方向键 / 连点轮选说明）、`Win+V` 替换与粘贴方式，过一遍**主面板效率巡礼**（数字快贴与多选、快捷短语、快捷键与类型筛选、右键菜单与粘贴为文件、隐私与数据、外观与可选增强），在「输入增强五件套」专页逐项了解触发方式与快速试用、按需开关，再过一遍**可选插件**（行内补全、密码库只读填充，默认关闭；密码库卡可直达 设置 → 密码库 启用 / 下载 / 登录）的触发 / 操作 / 试用与开关，最后配置外观、自启与更新即可开始使用。
> 老版 Windows ClipboardX（WPF）历史库首次启动自动导入，也可用 `clipx --import-wpf <clipboard_history.db>` 手动重跑。

---

## 🗂 平台支持

| 平台 | 状态 | 说明 |
|---|---|---|
| Windows 10/11 x64 | **主力平台 · 完整功能** | 安装版 / 便携版；TSF 信标、`Win+V` 接管、预览窗格插件、文件对话框跳转、Windows Hello 等全部可用 |
| macOS | **核心功能支持** | AppKit / GPUI 无焦点浮层与菜单栏、CGEventTap 键鼠、AX 光标与文件跳转、`Cmd+V` / AX 直填、Vision OCR、Spotlight、Touch ID 快速解锁、登录项自启（CI 出 ad-hoc 签名 dmg） |
| Linux | 构建骨架 | 纯 Rust crate 跨平台检查与 release 构建通过；剪贴板监听 / 粘贴桌面后端待落地 |

---

## 🧱 架构与仓库结构

```
clipx-app         GPUI UI、托盘 / 菜单栏、热键、键盘钩子、逻辑状态机与平台装配
clipx-core        纯逻辑：条目模型、去重、搜索语义、拼音、容量与配置
clipx-store       SQLite（WAL + FTS5）、keyset 分页、迁移、文件图片 OCR 表、WPF 历史导入
clipx-monitor     剪贴板监听（Windows 事件驱动 / macOS changeCount）
clipx-ocr         OCR trait 与调度（RapidOCR / Windows Media OCR / macOS Vision）、二维码解码
clipx-doc         文档型预览解析与摘录（worker 线程解析，不进 FTS）
xdoc-model        文档解析 / 版式模型库（docx/xlsx/pptx/markdown/odf/msg/csv/pdf，无 UI 依赖）
xdoc-gpui         GPUI 文档渲染组件库（可选中文字，配色与图片由宿主注入）
findx2-pinyin     xdoc-model 依赖的拼音检索库
clipx-everything  全盘检索（Everything / Spotlight / FindX）
clipx-filejump    文件对话框跳转（Windows / macOS 后端）
clipx-jump        跨平台 open / reveal
clipx-tsf         x64 / x86 TSF 光标信标 DLL（Windows）
clipx-host        输入增强 runtime 底座：quirks / 窄腰模型 / 平台 trait
clipx-vault       Bitwarden / Vaultwarden 只读填充（bw CLI）
clipx-preview-handler  资源管理器预览窗格 IPreviewHandler COM DLL（Windows）
```

更完整的架构、数据流、schema 与链路说明见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

---

## 🛠 构建与测试

环境：Rust stable；Windows 使用 MSVC 工具链，macOS 使用 `scripts/build_macos.sh`（Xcode Command Line Tools）。

```powershell
# 开发构建
cargo build -p clipx-app --bin clipx

# 全量单测
cargo test --workspace --locked
cargo test -p clipx-app --bin clipx --quiet

# Release 构建（Windows 含 icon 资源与随包 DLL staging）
cargo build --release --locked -p clipx-app --bin clipx
```

```bash
# macOS 打包（clipx.app + ad-hoc 签名 dmg）
bash scripts/build_macos.sh
```

> Windows 完整发布还包括 64 位与 32 位 `clipx-tsf` 信标 DLL、`ClipboardXShellNavigate*.dll`、预览处理器 DLL 与 DirectML 运行库，由 [`.github/workflows/release.yml`](.github/workflows/release.yml) 自动打包进安装版与便携包。版本号由 tag `v*` 驱动。

---

## 📚 文档索引

| 文档 | 内容 |
|---|---|
| [docs/PRD.md](docs/PRD.md) | 产品定位、场景、功能清单、非目标与验收口径 |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 当前架构、crate 分层、数据流、schema v13、输入 / 定位 / 粘贴链路 |
| [docs/INTERACTIONS.md](docs/INTERACTIONS.md) | 主面板、队列、HUD、行内补全、选区锚点与粘贴的交互规格 |
| [docs/KEYMAP.md](docs/KEYMAP.md) | 键盘与鼠标路由规则、按键分级、文本编辑语义 |
| [docs/VISUAL_SPEC.md](docs/VISUAL_SPEC.md) | 视觉 token、模式色、组件与动效规范 |
| [docs/ROADMAP.md](docs/ROADMAP.md) | 当前状态、已交付里程碑、后续计划与发版检查 |
| [docs/CROSSPLATFORM.md](docs/CROSSPLATFORM.md) | 平台现状与跨平台演进边界 |
| [docs/PAGINATION_FTS_PLAN.md](docs/PAGINATION_FTS_PLAN.md) | 分页 + 搜索下推重构记录 |
| [docs/runtime-design.md](docs/runtime-design.md) | 输入增强 runtime 与内部插件事件模型 |
| [docs/MCP.md](docs/MCP.md) | MCP 只读服务：协议端点、5 个工具、Agent 一键接入、安全边界与故障排查 |
| [CLAUDE.md](CLAUDE.md) | 开发与真机验证规约、硬约束、常见坑 |
| [CHANGELOG.md](CHANGELOG.md) | 逐版本变更记录 |

<details>
<summary>研究底稿归档（保留作参考）</summary>

[electron-uia-research.md](docs/electron-uia-research.md) · [tsf-caret-research.md](docs/tsf-caret-research.md) · [listary-reference.md](docs/listary-reference.md) · [perf-baseline.md](docs/perf-baseline.md) · [search-scoring.md](docs/search-scoring.md) · [migration-research.md](docs/migration-research.md) · [research/next-references.md](docs/research/next-references.md)

</details>

---

## 📄 许可证

[MIT](LICENSE) © 2026 mact