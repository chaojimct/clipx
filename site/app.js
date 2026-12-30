/* clipx landing — i18n, reveal effects, mockup animation, live download links */
(function () {
  "use strict";

  /* ---------------- i18n ---------------- */
  var I18N = {
    zh: {
      "meta.title": "clipx — 快、轻、悦目的原生剪贴板与输入增强工具",
      "meta.desc": "clipx 是一个快、轻、悦目的原生剪贴板管理器与输入增强工具：全局悬浮球与 FIFO / LIFO 两种特殊队列模式，Rust + GPUI 原生渲染，呼出不抢焦点，SQLite 本地存储，支持拼音搜索、图片 OCR 与二维码、富文档预览、快捷短语、数字快贴与多选、右键菜单与粘贴为文件 / JSON、隐私与数据管理、文件夹快速跳转、文件快搜、资源管理器预览窗格替代与空格预览、Bitwarden / Vaultwarden 密码库只读填充、面向 Agent 的只读 MCP 服务（一键接入 Claude Desktop / Cursor / VS Code / Windsurf），全界面简体中文 / 繁體中文 / English。",
      "nav.features": "特性",
      "nav.shots": "截图",
      "nav.enhance": "增强",
      "nav.interaction": "交互",
      "nav.shortcuts": "快捷键",
      "nav.download": "下载",
      "hero.eyebrow": "Windows · macOS · Linux · 开源 MIT",
      "hero.h1a": "剪贴板，",
      "hero.h1b": "快人一步。",
      "hero.lead": "一个快、轻、悦目的原生剪贴板管理器与输入增强工具。全局悬浮球常驻桌面，FIFO / LIFO 两种特殊队列模式按序连贴；热键呼出不抢焦点，拼音模糊搜索即刻命中，文档预览、图片 OCR 一应俱全；还能用只读 MCP 服务把剪贴板开放给各类 Agent——全界面三语，全部数据留在本机。",
      "hero.cta1": "下载最新版",
      "hero.cta2": "查看源码",
      "hero.meta1": "纯本地 · 无账号 · 无云同步",
      "hero.meta2": "Rust + GPUI 原生渲染",
      "hero.meta3": "SQLite + FTS5 本地存储",
      "hero.imgalt": "clipx v0.16.10 深色主题真实界面：主面板与 Markdown 富文档预览",
      "mock.search": "jianTieBan",
      "mock.row1m": "终端 · 12 秒前",
      "mock.row2m": "浏览器 · 3 分钟前",
      "mock.row3t": "设计稿截图.png",
      "mock.row3m": "图片 · 2560×1440 · OCR 可搜索",
      "mock.row4t": "季度复盘纪要.docx",
      "mock.row4m": "文档 · 原生渲染 · 文字可选中",
      "mock.row5m": "编辑器 · 5 分钟前",
      "mock.pvhead": "预览 · 文本",
      "mock.pvpill": "置顶",
      "mock.k2": "Ctrl+Enter 全部粘贴",
      "mock.k3": "Space 预览",
      "mock.k4": "Ctrl+C 复制",
      "mock.f1": "选择",
      "mock.f2": "粘贴",
      "mock.f3": "呼出 / 隐藏",
      "mock.f4": "队列模式",
      "keys.release": "松开即粘贴",
      "chips.1t": "不抢焦点",
      "chips.1d": "呼出即用，前台应用焦点不丢",
      "chips.2t": "零网络依赖",
      "chips.2d": "纯本地 SQLite，数据随目录迁移",
      "chips.3t": "原生渲染",
      "chips.3d": "Rust + GPUI，无 Electron / WebView",
      "chips.4t": "多语言",
      "chips.4d": "简体中文 · 繁體中文 · English",
      "shots.tag": "界面预览 · REAL SCREENSHOTS",
      "shots.h2": "真机实拍，所见即所得",
      "shots.p": "以下均为 clipx 正式版在 Windows 上的真实界面实拍（深色主题 · 亚克力材质 · 含中文与英文界面），未做任何界面重绘；点击任意一张可放大查看。",
      "shots.0t": "全局悬浮球 × FIFO / LIFO 两种特殊队列模式",
      "shots.0d": "左为 FIFO 先进先出（蓝色队列环，按加入顺序 1 → 2 → 3 整组贴完）；右为 LIFO 后进先出（琥珀色队列环，从最新一条往回贴）。悬浮球常驻桌面：环心预览 + 进度弧 + 剩余条数徽标，单击呼出面板、双击直贴队首、右键切换模式。",
      "shots.0alt": "全局悬浮球与 FIFO / LIFO 两种特殊队列模式实拍",
      "shots.0bt": "引导页 · 全局悬浮球与 FIFO / LIFO 队列（紧跟欢迎页）",
      "shots.0bd": "首次安装与升级均为 10 步，欢迎 / 版本亮点之后立刻是悬浮球与队列：当场开关悬浮球、选三档尺寸与环心预览；队列步默认保持普通模式、不做选择，只介绍 FIFO / LIFO 两种特殊模式并各带「试用一下」（自动放入 3 条示例，结束试用或离开即恢复普通模式）；每一步都附「如何触发 / 如何操作 / 快速试用」，所选即时保存生效。",
      "shots.0balt": "引导页第 2–3 步：全局悬浮球与 FIFO / LIFO 队列实拍",
      "shots.0ct": "英文界面 · 主弹窗与悬浮球",
      "shots.0cd": "标题、条目计数、Normal / FIFO / LIFO 模式标签、筛选 All、时间、底部快捷键提示与 Unlock 全量英文化；悬浮球环签与右键菜单同样跟随当前语言，切换即时生效、无需重启。",
      "shots.0calt": "English UI：主弹窗与悬浮球实拍",
      "shots.0dt": "英文界面 · 引导页第 2–3 步",
      "shots.0dd": "引导页全部步骤、开关与「Trigger / How / Try it」操作指引均提供 English，与简体中文、繁體中文一起覆盖主弹窗、悬浮球、设置窗口与全部对话框。",
      "shots.0dalt": "English onboarding：Global floating ball 与 Batch queues 两屏",
      "shots.0et": "引导页 · 主面板效率巡礼（中 / 英）",
      "shots.0ed": "数字快贴与多选、快捷短语、快捷键与类型筛选、右键菜单与粘贴为文件、隐私与数据、外观与可选增强六张卡；升级引导同样包含本页，首次与升级各 10 步。呼出热键步还讲清「按住方向键 / 连点轮选，松开直接粘贴」，粘贴步补充富文本还原与「粘贴到文件」说明。",
      "shots.0ealt": "引导页「主面板里的效率操作」中英文实拍",
      "shots.1t": "主面板 + 图片预览与文字识别（OCR）",
      "shots.1d": "原图色彩还原，底部标明识别行数；截图、复制的图片与文件条目里的图片自动 OCR 入库，既能被搜索命中，也能在图上选词、框选复制。",
      "shots.1alt": "主面板与图片预览、OCR 界面实拍",
      "shots.2t": "即打即搜 + 富文档原生预览",
      "shots.2d": "全拼、首字母、模糊音与路径都能命中并高亮；右侧原生渲染 Markdown 表格与标题层级，正文可拖选、双击选词并直接复制。",
      "shots.2alt": "搜索命中高亮与 Markdown 富文档独立预览实拍",
      "shots.3t": "引导页 · 输入增强五件套",
      "shots.3d": "文件夹快速跳转、文件快搜、预览窗格替代、空格预览与 OCR 逐项讲清「如何触发 / 如何操作 / 快速试用」，每项带启用开关，切换即时生效并保存。",
      "shots.3alt": "升级引导「输入增强五件套」上下两屏实拍",
      "shots.4t": "引导页 · 升级亮点与呼出快捷键",
      "shots.4d": "先看本版新功能，再选呼出热键（Alt+` 或 Ctrl+`）并决定是否接管 Win+V；全流程 6 步覆盖关键配置，随时可跳过。",
      "shots.4alt": "升级引导「版本亮点」与「选择呼出快捷键」实拍",
      "shots.5t": "设置 · 插件逐项可控",
      "shots.5d": "13 个分组集中在一个设置窗：OCR 精度引擎模型按需下载、离线可用；预览窗格注册为系统 IPreviewHandler，覆盖 74 种格式，可一键恢复；MCP 服务页集中展示运行状态、端点、统计、工具清单与 Agent 一键添加。",
      "shots.5alt": "设置窗口「OCR 拓展」与「预览窗格」实拍",
      "shots.6t": "引导页 · 一切就绪",
      "shots.6d": "收尾给出当前配置摘要（呼出键、粘贴方式、外观主题、全局悬浮球、队列模式与输入增强 5 / 5 项已启用），可直达设置或立即开始；之后也能从托盘右键「新手引导」随时重看。",
      "shots.7alt": "MCP 服务设置页实拍：服务状态、5 个只读工具与 Agent 一键添加",
      "shots.7t": "MCP 服务：运行状态 · 5 个只读工具 · Agent 一键添加",
      "shots.7d": "设置 → MCP 服务 三组界面实拍：服务状态与实时请求统计（令牌自动生成并本机保存、不明文展示）、5 个只读工具与安全说明、Claude Desktop / Cursor / VS Code / Windsurf / Claude Code 及 HTTP / stdio 片段的一键写入 / 合并与复制；未安装客户端或配置无法安全合并时只复制片段、不改原文件。",
      "shots.6alt": "引导完成页「一切就绪」实拍",
      "feat.tag": "核心能力",
      "feat.h2": "一个面板，装下你的整个剪贴板",
      "feat.p": "从「刚复制过什么」到「把十条内容按顺序贴进表单」，clipx 把高频输入动作都做顺了：悬浮球常驻桌面看队列，FIFO / LIFO 按序连贴。",
      "feat.fbt": "全局悬浮球，常驻桌面",
      "feat.fbd": "不占任务栏、不抢焦点：单击呼出面板、双击直贴队首、右键切换模式或内容预览；环心预览 + 进度弧 + 剩余条数徽标，三档尺寸，可拖到任意位置并记住。",
      "feat.qt": "FIFO / LIFO 两种特殊队列模式",
      "feat.qd": "一次整理多条、按顺序连续粘贴：Alt+点击 入队或出队，Enter 贴下一条并出队，Ctrl+Enter 整队贴完，Alt+/ 循环 普通 → LIFO → FIFO。",
      "feat.1t": "无焦点呼出，即打即搜",
      "feat.1d": "热键唤出置顶面板时不夺走前台应用焦点；支持全拼、首字母、次读音与模糊音（z/zh、an/ang…），中文搜索一次命中。",
      "feat.2t": "文本 · 图片 · 文件，全采集",
      "feat.2d": "文本、HTML 富文本、图片与文件列表统一入库，blake3 去重，键集分页 + FTS5，万条历史依旧流畅。",
      "feat.3t": "文档与图片原生预览",
      "feat.3d": "Word / Excel / PowerPoint / Markdown / PDF 原生渲染、可拖选复制；图片 OCR 行词框选、二维码本地识别。",
      "feat.4t": "批量队列 FIFO / LIFO",
      "feat.4d": "Alt+/ 一键切换队列模式，Ctrl+Enter 按序贴完全部；桌面悬浮队列环显示条数与下一条。",
      "feat.5t": "行内补全与光标跟随",
      "feat.5d": "在输入位置就地补全剪贴板与短语，Tab 上屏；智能 / 仅原文前缀 / 包含三种匹配方式 + 排除应用，TSF 真实光标定位 + 自适应节流平滑跟随（120–650ms），多屏混合 DPI 不跑偏；接受补全自动备份恢复剪贴板。",
      "feat.6t": "资源管理器深度集成",
      "feat.6d": "文件夹快速跳转、文件快搜、预览窗格替代、空格预览与 OCR 五大输入增强，下面一一展开。",
      "feat.mcpt": "MCP 服务：给 Agent 的只读剪贴板接口",
      "feat.mcpd": "默认关闭的本机只读 MCP 服务：5 个工具——list_recent_clipboard 列最近、search_clipboard 全文与 OCR 深度搜索、get_clipboard_item 读单条（文本 / HTML / 文件列表 / 图片元信息与 OCR）、get_clipboard_stats 与 list_clipboard_sources；Streamable HTTP + Bearer 令牌仅监听 127.0.0.1，另支持 --mcp-stdio。设置页集中展示运行状态、端点、请求统计与工具清单，并为 Claude Desktop / Cursor / VS Code / Windsurf / Claude Code 提供一键写入或合并配置（自动带上令牌、保留其他 MCP 服务），未安装或配置无法安全合并时只复制片段、不改原文件；令牌不在界面明文展示，全部工具只读，不写剪贴板与数据库。",
      "feat.7t": "密码库只读填充",
      "feat.7d": "可选接入 Bitwarden / Vaultwarden（bw CLI）：仅支持登录类条目的只读填充，不新建 / 编辑 / 删除条目，也不写回密码库；未启用不安装、不拉起任何进程。主密码永不落盘、会话仅留内存，Windows Hello / Touch ID 快速解锁；提供状态向导与只读自检、自动锁定（Windows 空闲超时 / 系统锁屏）、地址栏站点严格匹配与贴框自动弹候选（Windows），Ctrl+Alt+L / Alt+1/2/3 / Alt+Enter 填充、逐字打出模式；macOS 支持辅助功能识别与填充。",
      "feat.8t": "全界面多语言与新手引导",
      "feat.8d": "简体中文 / 繁體中文 / English 覆盖主弹窗、悬浮球、设置与引导页，切换即时生效；首次安装与升级均为 10 步引导：悬浮球与队列排在最前，主面板效率巡礼讲清数字快贴、快捷短语、右键转换、隐私数据、外观与可选增强，输入增强五件套与可选插件（行内补全 / 密码库只读填充：仅登录类条目、未启用不拉起进程，可直达 设置 → 密码库 启用 / 下载 / 登录 / MCP 服务：5 个只读工具、HTTP 与 stdio、Agent 一键添加，可直达 设置 → MCP 服务）逐项讲清触发 / 操作 / 快速试用并能当场开关。",
      "feat.9t": "快捷短语与面板效率",
      "feat.9d": "历史条目右键「设为快捷短语」，或在 设置 → 记录与检索 管理；Tab 在 全部 → 文本 → 图片 → 文件 间循环，代码 / 链接 / 颜色 / 短语在底栏「类型」菜单点选，Space 预览、Ctrl+Space 强制预览、Ctrl+P 置顶、Del×2 删除、面板主键+Tab 只看短语。链接自动抓标题 / 概述 / 图标，颜色条目直接出色块。",
      "feat.10t": "数字快贴与多选",
      "feat.10d": "面板主键（默认 Ctrl）+ 1…9 按当前可见序号快贴；Shift+↑↓ / Shift·Ctrl+单击 多选后 Enter 一次连贴；Alt+单击入队、中键预览；Shift+Enter 把图片 OCR 文字直接贴到当前窗口。",
      "feat.11t": "右键菜单与粘贴为文件",
      "feat.11d": "右键条目可编辑文本、OCR 粘贴 / 复制、另存图片、复制路径、只看来自某应用、批量粘贴；也能作为文件或 JSON 文件粘贴。在桌面 / 资源管理器直接粘贴文字或图片时，自动落成时间戳文件；富文本按原 HTML 格式粘回 Word / 浏览器。",
      "feat.12t": "隐私与数据可控",
      "feat.12d": "托盘一键暂停采集；退出可清空历史（保留短语）；支持标题 / 内容关键词过滤、排除应用（前台不触发热键），密码管理器等敏感剪贴板格式自动跳过；历史可导出 / 导入 JSON（按内容去重合并）、打开数据目录、清理非固定条目。",
      "feat.13t": "外观与个性化",
      "feat.13d": "面板右上角外观菜单：液态玻璃 / 亚克力材质、列表 / 平铺布局、三档密度、6 种主题色与透明度滑杆；面板宽高、弹出位置（光标处 / 鼠标处）、点击外部隐藏与双击间隔等细节也能调。",
      "enh.tag": "输入增强 · 系统集成",
      "enh.h2": "不止剪贴板：把顺手做进系统里",
      "enh.p": "五个高频动作，clipx 都替你把路铺平：对话框里直达文件夹、资源管理器里搜全盘、用原生预览替换系统预览窗格、按空格即看，以及把图片里的文字变成可搜可选的文本。升级后新手引导会逐项讲清如何触发、如何操作、如何快速试用，并可当场决定是否启用。",
      "enh.1t": "文件夹快速跳转",
      "enh.1d": "在任意「打开 / 保存」对话框里按 Ctrl+G，直接跳到收藏或最近用过的文件夹，再也不用一层层点进去。",
      "enh.1a": "收藏夹 + 最近访问 + 模糊搜索，敲几个字就能定位",
      "enh.1b": "Windows 通过原生 ClipboardXShellNavigate DLL 注入路径，WPS 等常见对话框同样适用",
      "enh.1c": "macOS 用辅助功能识别对话框，自动以 Cmd+Shift+G 跳转",
      "enh.1bar": "另存为 — 季度报告.docx",
      "enh.1path1": "工作",
      "enh.1path2": "项目",
      "enh.1f0": "旧版归档",
      "enh.1ph": "输入关键字或路径，例如：设计",
      "enh.1f1": "设计素材",
      "enh.1f2": "客户合同",
      "enh.1r1": "季度复盘",
      "enh.1fav": "收藏",
      "enh.1rec": "最近",
      "enh.2tag": "Everything · FindX · Spotlight",
      "enh.2t": "文件快搜",
      "enh.2d": "在资源管理器里直接敲字就开始搜：当前文件夹优先，没找到立刻延伸到全盘；中文、拼音、首字母都能命中。",
      "enh.2a": "FindX 拼音检索优先、Everything 兜底，两者都没装也能退回当前目录搜索",
      "enh.2b": "↑↓ 选择、←→ 翻页、Ctrl+1…9 快选、Enter 定位、Esc 关闭",
      "enh.2c": "macOS 使用 Spotlight（mdfind）检索全盘",
      "enh.2bar": "资源管理器 · 2026-Q4",
      "enh.2q": "季度",
      "enh.2r1": "季度复盘纪要.docx",
      "enh.2r2": "2026-Q4-预算表.xlsx",
      "enh.2r3": "季度汇报.pptx",
      "enh.2local": "当前文件夹",
      "enh.2all": "全盘",
      "enh.2hint": "↑↓ 选择 · ←→ 翻页 · Ctrl+1…9 快选 · Enter 定位 · Esc 关闭",
      "enh.3tag": "IPreviewHandler 预览窗格",
      "enh.3t": "预览替代：资源管理器预览窗格",
      "enh.3d": "把 clipx 注册为资源管理器的预览窗格处理器，选中文件，右侧即出原生渲染的预览，替代系统自带的预览控件。",
      "enh.3a": "覆盖图片、PDF、Office、Markdown 与文本代码；注册在 HKCU 并自动备份原处理器，可一键恢复",
      "enh.3b": "浮窗与资源管理器预览子窗逐像素对齐，拖动窗口实时跟随",
      "enh.3c": "支持异步 OCR 与本地二维码识别，不联网",
      "enh.3f1": "季度复盘纪要.docx",
      "enh.3f2": "2026-Q4-预算表.xlsx",
      "enh.3f3": "季度汇报.pptx",
      "enh.3f4": "现场照片.png",
      "enh.3pane": "预览窗格 · clipx",
      "enh.3doc": "季度复盘纪要",
      "enh.3cap": "原生渲染 · 拖动窗口实时跟随",
      "enh.4t": "空格预览（Quick Look 式）",
      "enh.4d": "在资源管理器里选中文件按一下空格，就地弹出浮窗预览；再按空格或 Esc 关闭，浏览节奏不被打断。",
      "enh.4a": "图片、文档、表格、幻灯片、PDF 与文本代码原生渲染，正文可拖选复制",
      "enh.4b": "点击别处或焦点进入编辑框自动收起；与右侧预览窗格可同时使用",
      "enh.4c": "按住 Shift 滚轮可横向滚动（表格锁定纵向），预览不闪不退",
      "enh.4bar": "Explorer · 设计稿",
      "enh.4n1": "设计稿-终版.png",
      "enh.4n2": "封面-横版.png",
      "enh.4n3": "需求说明.docx",
      "enh.4n4": "接口文档.md",
      "enh.4name": "设计稿-终版.png",
      "enh.4hint": "按 Space 弹出 · 再按 Space / Esc 关闭 · 与右侧预览窗格可同时使用",
      "enh.5tag": "本地 OCR · 离线可用",
      "enh.5t": "OCR 识别：截图里的字也能搜、能选",
      "enh.5d": "截图、复制的图片，以及文件条目里的图片都会自动 OCR 入库：既能被搜索命中，也能在图上直接选词、框选复制。",
      "enh.5a": "默认 RapidOCR（ONNX · PP-OCRv6 · DirectML 加速），模型按需下载；失败回退 Windows Media OCR，macOS 使用系统 Vision",
      "enh.5b": "行框 / 词框悬停高亮，单击选词、框选多行按阅读顺序复制；识别文本同步入库可检索",
      "enh.5c": "纯本地离线识别，不联网；附带本地二维码识别",
      "enh.5bar": "screenshot.png · 2560×1440",
      "enh.5o1": "季度复盘",
      "enh.5o2": "营收同比增长 18%",
      "enh.5o3": "下季度重点：华东区交付",
      "enh.5hint": "已识别 3 行 · 可搜索 · 单击选词 / 框选复制",
      "inter.tag": "新交互 · R2 延伸",
      "inter.h2": "按住功能键，方向键选起来",
      "inter.p": "面板呼出后不用离开手位：按住呼出时的功能键，上下选、左右翻，松开直接粘贴；也可以按住功能键连点呼出键循环选下一条。↑↓←→ 由面板接管、不漏给系统，Alt+Tab、Alt+F4、Win+其他 等系统组合仍照常放行。",
      "inter.s1t": "呼出面板",
      "inter.s1d": "Alt + ` / Ctrl + ` / Win + V，呼出时的功能键继续按住",
      "inter.s2t": "方向键导航",
      "inter.s2d": "↑↓ 上下选择 · ←→ 左右翻页（多文件预览逐文件切换）",
      "inter.s3t": "松开功能键 = 粘贴",
      "inter.s3d": "导航即算轮选过，松开功能键直接粘贴当前条并关窗",
      "inter.release": "松开 = 粘贴",
      "inter.link": "查看交互规格 →",
      "sc.tag": "快捷键",
      "sc.h2": "记住这几个，就够了",
      "sc.p": "全部键位都可以在设置里重新录制；完整路由规则见 docs/KEYMAP.md。",
      "sc.1t": "呼出 / 隐藏主面板",
      "sc.1d": "可改 Alt+` 或接管 Win+V",
      "sc.2t": "上下选择条目",
      "sc.2d": "Enter 粘贴并关窗",
      "sc.3t": "多文件预览切文件 / 翻页",
      "sc.3d": "或 PgUp / PgDn",
      "sc.4t": "按住功能键 + 方向键",
      "sc.4d": "松开功能键直接粘贴",
      "sc.4k": "Alt + ↑↓←→",
      "sc.5t": "连点呼出键轮选，松手粘贴",
      "sc.5d": "Alt / Ctrl / Win 呼出均适用",
      "sc.5k": "连点 ` + 松手",
      "sc.6t": "批量粘贴全部并清空队列",
      "sc.6d": "按当前队列顺序",
      "sc.7t": "全局切换 普通 / FIFO / LIFO",
      "sc.7d": "实时显示队列 HUD",
      "sc.8t": "全局批量粘贴队列",
      "sc.8d": "任何应用里都能触发",
      "sc.9t": "文件对话框跳转",
      "sc.9d": "收藏 / 最近文件夹 + 模糊搜索",
      "sc.10t": "资源管理器空格预览",
      "sc.10d": "再按空格或 Esc 关闭",
      "sc.10k": "Space",
      "sc.11t": "预览当前条目",
      "sc.11d": "空查询按 Space · 检索中 Ctrl+Space 强制预览 · 中键亦可",
      "sc.12t": "置顶 / 取消置顶",
      "sc.12d": "置顶条目永不被容量裁剪",
      "sc.13t": "删除当前条目",
      "sc.13d": "两段确认，再按一次 Del 即删除",
      "sc.14t": "循环切换类型筛选",
      "sc.14d": "全部 → 文本 → 图片 → 文件 四档循环；代码 / 链接 / 颜色 / 短语在底栏「类型」菜单点选",
      "sc.15t": "按当前可见序号快贴（前 9 条）",
      "sc.15d": "快贴 1…9 号条目，面板主键默认 Ctrl，可改为 Alt / Win / CapsLock",
      "sc.15k": "Ctrl + 1…9",
      "sc.16t": "只看快捷短语",
      "sc.16d": "再按一次恢复全部；短语在 设置 → 记录与检索 管理",
      "sc.16k": "主键 + Tab",
      "sc.17t": "多选并一次连贴",
      "sc.17d": "Shift+↑↓ / Shift·Ctrl+单击 加减选，Enter 连贴",
      "sc.18t": "粘贴图片 OCR 文字",
      "sc.18d": "把当前图片识别到的文字直接贴到前台窗口",
      "sc.19t": "FIFO / LIFO 入队 · 出队",
      "sc.19d": "双击始终直接粘贴，不入队",
      "sc.19k": "Alt + 点击",
      "sc.20t": "条目右键菜单",
      "sc.20d": "编辑 / 设为短语 / 作为文件或 JSON 粘贴 / 只看来自",
      "sc.20k": "右键条目",
      "dl.tag": "下载",
      "dl.h2": "选择你的平台，三十秒开始使用",
      "dl.p": "全部产物由 GitHub Actions 从源码构建；当前最新版本 v{ver}，完整历史见 Release 页面。",
      "dl.win": "主力平台，全部功能可用。推荐安装版；也可选免安装的便携版。",
      "dl.win1": "安装版",
      "dl.win2": "便携版（解压即用）",
      "dl.mac": "核心链路可用（ad-hoc 签名，未公证）。首次需右键打开并在系统设置里授予辅助功能权限。",
      "dl.mac1": "磁盘映像",
      "dl.linux": "目前为构建骨架：纯 Rust 部分三平台通过编译与测试，桌面后端待落地。",
      "dl.linux1": "压缩包",
      "dl.linux2": "Debian 包",
      "dl.foot": "首次启动与升级均进入 10 步新手引导：先选语言，再配置全局悬浮球与 FIFO / LIFO 队列，定热键与粘贴方式，过一遍主面板效率巡礼（数字快贴、快捷短语、右键转换、隐私数据、外观与可选增强）、输入增强五件套与可选插件（行内补全 / 密码库只读填充：仅登录类条目，未启用不拉起进程，可直达密码库设置），最后配外观与开机自启。",
      "dl.more": "全部版本与更新日志 →",
      "foot.tagline": "快、轻、悦目的原生剪贴板管理器与输入增强工具。用 Rust + GPUI 写得又快又好看。",
      "foot.releases": "版本发布",
      "foot.changelog": "更新日志",
      "foot.arch": "架构文档",
      "foot.issues": "问题反馈",
      "foot.built": "Built with Rust & GPUI · Windows · macOS · Linux"
    },
    en: {
      "meta.title": "clipx — a fast, light, native clipboard manager & input enhancer",
      "meta.desc": "clipx is a fast, lightweight native clipboard manager and input enhancer built with Rust + GPUI: a global floating ball, two special queue modes (FIFO / LIFO), a popup that never steals focus, fuzzy pinyin search, OCR and QR decoding, rich document previews, snippets, number quick-paste and multi-select, right-click transforms with paste-as-file / JSON, privacy controls, folder quick-jump, quick file find, preview-pane replacement, Space quick look, optional Bitwarden / Vaultwarden read-only fill, and a local read-only MCP server for agents (one-click setup for Claude Desktop / Cursor / VS Code / Windsurf) — all stored locally, with full UI localisation in 简体中文 / 繁體中文 / English.",
      "nav.features": "Features",
      "nav.shots": "Screenshots",
      "nav.enhance": "Enhance",
      "nav.interaction": "Interaction",
      "nav.shortcuts": "Shortcuts",
      "nav.download": "Download",
      "hero.eyebrow": "Windows · macOS · Linux · MIT",
      "hero.h1a": "Clipboard,",
      "hero.h1b": "at the speed of thought.",
      "hero.lead": "A fast, lightweight and handsome native clipboard manager & input enhancer. A global floating ball stays on your desktop, two special queue modes (FIFO / LIFO) paste items in order, the hotkey popup never steals focus, fuzzy pinyin search hits instantly — plus document previews, OCR, and a read-only MCP server that lets agents search your clipboard. Everything stays on your machine.",
      "hero.cta1": "Download latest",
      "hero.cta2": "View source",
      "hero.meta1": "Local-first · no account · no cloud",
      "hero.meta2": "Rust + GPUI native rendering",
      "hero.meta3": "SQLite + FTS5 storage",
      "hero.imgalt": "clipx v0.16.10 dark theme: main panel with a Markdown document preview",
      "mock.search": "jiantieban",
      "mock.row1m": "Terminal · 12s ago",
      "mock.row2m": "Browser · 3m ago",
      "mock.row3t": "design-shot.png",
      "mock.row3m": "Image · 2560×1440 · OCR searchable",
      "mock.row4t": "Q4-retro-notes.docx",
      "mock.row4m": "Document · native preview · selectable",
      "mock.row5m": "Editor · 5m ago",
      "mock.pvhead": "Preview · Text",
      "mock.pvpill": "Pinned",
      "mock.k2": "Ctrl+Enter paste all",
      "mock.k3": "Space preview",
      "mock.k4": "Ctrl+C copy",
      "mock.f1": "Select",
      "mock.f2": "Paste",
      "mock.f3": "Show / hide",
      "mock.f4": "Queue mode",
      "keys.release": "Release to paste",
      "chips.1t": "Never steals focus",
      "chips.1d": "Summon, type, paste — your app stays focused",
      "chips.2t": "Zero network",
      "chips.2d": "Local SQLite; move data with the folder",
      "chips.3t": "Native rendering",
      "chips.3d": "Rust + GPUI, no Electron / WebView",
      "chips.4t": "Multilingual",
      "chips.4d": "简体中文 · 繁體中文 · English",
      "shots.tag": "SCREENSHOTS · REAL UI",
      "shots.h2": "Real captures, straight from the app",
      "shots.p": "Genuine captures of clipx on Windows (dark theme, acrylic material, Chinese and English UI). Nothing redrawn. Click any shot to zoom in.",
      "shots.0t": "Global floating ball × the two special queue modes, FIFO and LIFO",
      "shots.0d": "Left: FIFO (blue queue ring — items 1 → 2 → 3 are pasted in the order they were added). Right: LIFO (amber queue ring — pasted from the newest item backwards). The floating ball lives on your desktop: ring preview + progress arc + remaining-count badge; click to open the panel, double-click to paste the head immediately, right-click to switch modes.",
      "shots.0alt": "Real capture: global floating ball with FIFO and LIFO queue modes",
      "shots.0bt": "Onboarding · Global floating ball & FIFO / LIFO queues (right after Welcome)",
      "shots.0bd": "10 steps on both first install and upgrade — the floating ball and queue steps come right after Welcome / What's new. Enable the ball, pick one of three sizes and ring preview; the queue step stays on Normal by default and asks no choice — it introduces the two special modes, FIFO and LIFO, each with a “Try it” button (queues 3 sample items, restores Normal when you end the trial or leave the step); every step explains how to trigger, operate and quickly try it, and all choices save instantly.",
      "shots.0balt": "Onboarding steps 2–3: global floating ball and FIFO / LIFO queues",
      "shots.0ct": "English UI · Clipboard popup and floating ball",
      "shots.0cd": "Title, item count, Normal / FIFO / LIFO mode chips, the All filter, timestamps, footer shortcut hints and Unlock — all in English; the floating ball ring label and context menu follow the active language too. Switch once, applied live with no restart.",
      "shots.0calt": "English UI: clipboard popup and floating ball",
      "shots.0dt": "English UI · Onboarding steps 2–3",
      "shots.0dd": "Every onboarding step, toggle and Trigger / How / Try it guide is available in English alongside 简体中文 and 繁體中文, covering the popup, floating ball, settings and all dialogs.",
      "shots.0dalt": "English onboarding: Global floating ball and Batch queues screens",
      "shots.0et": "Onboarding · Productivity inside the panel (Chinese / English)",
      "shots.0ed": "Six cards — number quick-paste & multi-select, snippets, shortcuts & type filter, right-click menu & paste as file, privacy & data, appearance & optional add-ons. The upgrade tour includes this page too: 10 steps on both first install and upgrade. The hotkey step also covers hold-arrows / tap-to-cycle with release-to-paste, and the paste step adds rich-text round-tripping and paste-to-file.",
      "shots.0ealt": "Onboarding page “Productivity inside the panel” in Chinese and English",
      "shots.1t": "Main panel + image preview & OCR",
      "shots.1d": "True-colour image preview with the recognised line count in the footer; screenshots, copied images and images inside file entries are OCR-indexed automatically — searchable, with word picking and drag-to-copy on the image.",
      "shots.1alt": "Main panel with image preview and OCR",
      "shots.2t": "Filter as you type + native rich-document preview",
      "shots.2d": "Full pinyin, initials, fuzzy sounds and paths all match and highlight; Markdown tables and headings render natively on the right with selectable, copyable text.",
      "shots.2alt": "Search matches highlighted next to a standalone Markdown preview",
      "shots.3t": "Onboarding · Five input enhancers",
      "shots.3d": "Folder quick-jump, quick file find, preview-pane replacement, space quick-look and OCR each explain how to trigger, operate and try them — with an inline switch that applies and saves instantly.",
      "shots.3alt": "Onboarding step with the five input enhancers, top and bottom screens",
      "shots.4t": "Onboarding · What's new & summon hotkey",
      "shots.4d": "See what's new in this release, pick a summon hotkey (Alt+` or Ctrl+`), and opt into Win+V takeover; six steps cover the key settings and can be skipped anytime.",
      "shots.4alt": "Onboarding steps for what's new and choosing the summon hotkey",
      "shots.5t": "Settings · Granular plugin controls",
      "shots.5d": "Thirteen sections in one settings window: OCR precision models download on demand and work offline; the preview pane registers as a system IPreviewHandler covering 74 formats, restorable in one click; the MCP Server page shows live status, endpoint, stats, tool list and one-click agent setup.",
      "shots.5alt": "Settings window showing the OCR extension and preview pane sections",
      "shots.6t": "Onboarding · All set",
      "shots.6d": "A closing summary of your choices (hotkey, paste mode, theme, floating ball, queue mode and 5/5 enhancers enabled) with shortcuts to settings or start; replay anytime from the tray menu.",
      "shots.7alt": "MCP Server settings: live status, 5 read-only tools and one-click agent setup",
      "shots.7t": "MCP server: live status · 5 read-only tools · one-click agent setup",
      "shots.7d": "Three shots of Settings → MCP Server: service status and live request stats (token generated locally and never shown in plain text), the 5 read-only tools with the security note, and one-click write / merge or copy for Claude Desktop / Cursor / VS Code / Windsurf / Claude Code plus HTTP / stdio snippets; missing clients or configs that can't be merged safely get a copied snippet without touching the file.",
      "shots.6alt": "Onboarding finish screen: all set",
      "feat.tag": "Capabilities",
      "feat.h2": "One panel for your entire clipboard",
      "feat.p": "From “what did I just copy?” to pasting ten items into a form in order — clipx makes everyday input work feel effortless: the floating ball keeps the queue in sight, FIFO / LIFO paste in order.",
      "feat.fbt": "Global floating ball, always on your desktop",
      "feat.fbd": "No taskbar clutter, never steals focus: click to open the panel, double-click to paste the queue head immediately, right-click for modes or the content preview. Ring preview + progress arc + remaining-count badge, three sizes, draggable anywhere and remembered.",
      "feat.qt": "Two special queue modes: FIFO / LIFO",
      "feat.qd": "Collect several items and paste them in order: Alt+Click to enqueue or dequeue, Enter pastes the next item and dequeues it, Ctrl+Enter pastes the whole queue, Alt+/ cycles Normal → LIFO → FIFO.",
      "feat.1t": "Summon without stealing focus",
      "feat.1d": "The hotkey opens an always-on-top panel while the foreground app keeps focus. Full pinyin, initials, secondary readings and fuzzy sounds (z/zh, an/ang…) are built in.",
      "feat.2t": "Text, images and files — all captured",
      "feat.2d": "Plain text, rich HTML, images and file lists go into one store with blake3 dedup, keyset pagination and FTS5 — smooth even with 10,000+ items.",
      "feat.3t": "Native document & image preview",
      "feat.3d": "Word, Excel, PowerPoint, Markdown and PDF rendered natively with selectable text; OCR line/word boxes and offline QR decoding for images.",
      "feat.4t": "Batch queues: FIFO / LIFO",
      "feat.4d": "Alt+/ toggles queue mode; Ctrl+Enter pastes everything in order. The floating queue ring shows the count and what's next.",
      "feat.5t": "Inline completion & caret following",
      "feat.5d": "Inline suggestions right at the caret, Tab to accept. Three match modes (Smart / Prefix / Contains), excluded-app list, true TSF caret location with adaptive 120–650ms smooth following across mixed-DPI monitors, and automatic clipboard backup & restore when accepting.",
      "feat.6t": "Deep Explorer integration",
      "feat.6d": "Folder quick-jump, quick file find, preview-pane replacement, Space quick look and OCR — five input enhancers, detailed just below.",
      "feat.mcpt": "MCP server: read-only clipboard access for agents",
      "feat.mcpd": "An opt-in local read-only MCP server exposing 5 tools — list_recent_clipboard, search_clipboard (deep full-text & OCR search), get_clipboard_item (text / HTML / file list / image metadata + OCR), get_clipboard_stats and list_clipboard_sources. Streamable HTTP with a Bearer token listens on 127.0.0.1 only, plus a --mcp-stdio mode. Settings show live status, endpoint, request stats and the tool list, and offer one-click write / merge setup for Claude Desktop / Cursor / VS Code / Windsurf / Claude Code (token included automatically, other MCP servers kept); if a client is missing or its config can't be merged safely it copies a snippet without touching the file. The token is never shown in the UI, and every tool is read-only — it never modifies the clipboard or database.",
      "feat.7t": "Read-only vault fill",
      "feat.7d": "Optional Bitwarden / Vaultwarden integration (bw CLI): read-only fill for login items only — it never creates, edits or deletes items or writes back to the vault, and installs or launches no process while disabled. Your master password is never stored and the session stays in memory, with Windows Hello / Touch ID unlock. Includes a status wizard and redacted self-check, auto-lock on idle timeout or system lock (Windows), strict address-bar site matching and focus-anchored popup (Windows), Ctrl+Alt+L / Alt+1/2/3 / Alt+Enter fill and a type-out mode; macOS supports detection and fill via Accessibility.",
      "feat.8t": "Full UI localisation & onboarding",
      "feat.8d": "简体中文 / 繁體中文 / English cover the popup, floating ball, settings and onboarding — applied live. Both first-run and upgrade tours are 10 steps: floating ball and queues up front, a panel-productivity tour (number quick-paste, snippets, right-click transforms, privacy & data, appearance & add-ons), and each of the five enhancers plus the optional plugins (inline completion / read-only vault fill — login items only, no process launched while disabled, with a direct link to Settings → Vault to enable / download / sign in / MCP server — 5 read-only tools, HTTP & stdio, one-click agent setup, with a direct link to Settings → MCP Server) explained with trigger / how / try-it and switchable on the spot.",
      "feat.9t": "Snippets & panel efficiency",
      "feat.9d": "Right-click a history item → Save as snippet, or manage snippets in Settings → History & search; Tab cycles All → Text → Image → File and Code / Link / Color / Snippet come from the Type menu in the footer, Space previews, Ctrl+Space forces preview, Ctrl+P pins, Del×2 deletes, panel modifier+Tab shows snippets only. Links fetch title / summary / icon and colours show swatches.",
      "feat.10t": "Number quick-paste & multi-select",
      "feat.10d": "Modifier (Ctrl by default) + 1…9 pastes the Nth visible item; Shift+↑↓ / Shift·Ctrl+click to multi-select, then Enter pastes them all; Alt+click enqueues, middle-click previews; Shift+Enter pastes the image's OCR text straight into the current window.",
      "feat.11t": "Right-click menu & paste as file",
      "feat.11d": "Right-click an item to edit text, paste / copy OCR text, save an image, copy path, show only one app or paste all; paste as a file or JSON file too. Pasting text or images on the desktop / in Explorer drops a timestamped file automatically; rich text pastes back in its original HTML format into Word / browsers.",
      "feat.12t": "Privacy & data in your hands",
      "feat.12d": "Pause capture from the tray; clear history on exit (snippets kept); filter by title / content keywords and exclude apps from triggering the hotkey; sensitive clipboard formats such as password managers are skipped automatically; export / import history as JSON (deduped on merge), open the data folder and clear unpinned items.",
      "feat.13t": "Appearance & personalisation",
      "feat.13d": "The panel's top-right appearance menu: liquid glass / acrylic material, list / tile layout, three densities, six accent colours and an opacity slider; panel width / height, popup anchor (caret / mouse), click-outside hiding and double-click delay are all adjustable too.",
      "enh.tag": "Input enhancer · System integration",
      "enh.h2": "More than a clipboard: input enhancers baked into the OS",
      "enh.p": "Five everyday chores, smoothed out: jump straight to a folder from any dialog, search the whole disk from Explorer, replace the system preview pane with a native renderer, preview with a tap of Space, and turn text inside images into searchable, selectable text. After upgrading, the onboarding tour explains how to trigger, use and quickly try each one — and lets you enable it on the spot.",
      "enh.1t": "Jump straight to a folder",
      "enh.1d": "Press Ctrl+G in any Open / Save dialog to leap to a favourite or recent folder — no more clicking through levels.",
      "enh.1a": "Favourites + recents + fuzzy search: a few keystrokes is all it takes",
      "enh.1b": "On Windows the native ClipboardXShellNavigate DLL injects the path — works with WPS and other common dialogs",
      "enh.1c": "On macOS Accessibility detects the dialog and triggers Cmd+Shift+G for you",
      "enh.1bar": "Save As — Q4-report.docx",
      "enh.1path1": "Work",
      "enh.1path2": "Projects",
      "enh.1f0": "Archive",
      "enh.1ph": "Type a keyword or path, e.g. design",
      "enh.1f1": "Design Assets",
      "enh.1f2": "Client Contracts",
      "enh.1r1": "Q4 Retro",
      "enh.1fav": "Favourite",
      "enh.1rec": "Recent",
      "enh.2tag": "Everything · FindX · Spotlight",
      "enh.2t": "Quick file find",
      "enh.2d": "Just start typing in Explorer: the current folder is searched first, then the whole disk; Chinese, pinyin and initials all match.",
      "enh.2a": "FindX pinyin search first, Everything as fallback, and the current folder when neither is installed",
      "enh.2b": "↑↓ select, ←→ page, Ctrl+1…9 quick-pick, Enter locate, Esc close",
      "enh.2c": "On macOS Spotlight (mdfind) searches the whole disk",
      "enh.2bar": "Explorer · 2026-Q4",
      "enh.2q": "Q4",
      "enh.2r1": "Q4-retro-notes.docx",
      "enh.2r2": "2026-Q4-budget.xlsx",
      "enh.2r3": "Q4-report.pptx",
      "enh.2local": "This folder",
      "enh.2all": "Whole disk",
      "enh.2hint": "↑↓ select · ←→ page · Ctrl+1…9 quick-pick · Enter locate · Esc close",
      "enh.3tag": "IPreviewHandler preview pane",
      "enh.3t": "Preview replacement: Explorer preview pane",
      "enh.3d": "Register clipx as Explorer's preview-pane handler: select a file and a natively rendered preview appears on the right, replacing the built-in preview control.",
      "enh.3a": "Covers images, PDF, Office, Markdown and text/code; registered under HKCU with the old handler backed up — one-click restore",
      "enh.3b": "The floating pane matches Explorer's preview host pixel for pixel and follows window drags in real time",
      "enh.3c": "Async OCR and local QR decoding included — fully offline",
      "enh.3f1": "Q4-retro-notes.docx",
      "enh.3f2": "2026-Q4-budget.xlsx",
      "enh.3f3": "Q4-report.pptx",
      "enh.3f4": "site-photo.png",
      "enh.3pane": "Preview pane · clipx",
      "enh.3doc": "Q4 Retro Notes",
      "enh.3cap": "Native rendering · follows drags in real time",
      "enh.4t": "Space quick look",
      "enh.4d": "Select a file in Explorer and tap Space to pop up a floating preview right there; Space or Esc closes it without breaking your flow.",
      "enh.4a": "Images, documents, spreadsheets, slides, PDF and text/code rendered natively with selectable text",
      "enh.4b": "Closes when you click away or focus moves into an edit box; works alongside the right-hand preview pane",
      "enh.4c": "Hold Shift while scrolling to pan sideways (sheets keep vertical lock) — the preview never flickers away",
      "enh.4bar": "Explorer · Design",
      "enh.4n1": "design-final.png",
      "enh.4n2": "cover-wide.png",
      "enh.4n3": "spec.docx",
      "enh.4n4": "api.md",
      "enh.4name": "design-final.png",
      "enh.4hint": "Tap Space to open · Space / Esc to close · works alongside the preview pane",
      "enh.5tag": "Local OCR · offline",
      "enh.5t": "OCR: text inside screenshots is searchable and selectable",
      "enh.5d": "Screenshots, copied images and images inside file items are OCR'd automatically: they show up in search, and you can pick words or drag-select lines right on the image.",
      "enh.5a": "RapidOCR by default (ONNX · PP-OCRv6 · DirectML accelerated) with on-demand models; falls back to Windows Media OCR, and uses Vision on macOS",
      "enh.5b": "Line/word boxes highlight on hover; click a word or box-select multiple lines to copy in reading order — recognised text goes into search too",
      "enh.5c": "Runs entirely offline; local QR decoding included",
      "enh.5bar": "screenshot.png · 2560×1440",
      "enh.5o1": "Q4 review",
      "enh.5o2": "Revenue up 18% YoY",
      "enh.5o3": "Next quarter: East China delivery",
      "enh.5hint": "3 lines recognised · searchable · click to pick / box-select to copy",
      "inter.tag": "New interaction · R2 extension",
      "inter.h2": "Hold the modifier, steer with arrow keys",
      "inter.p": "Once the panel is open your hand never leaves home row: keep the summon modifier held to pick up/down or page left/right and release to paste — or keep it held and tap the summon key repeatedly to cycle to the next item. The four arrow keys are taken over by the panel and never leak to the system, while system combos such as Alt+Tab, Alt+F4 or Win+anything still work as usual.",
      "inter.s1t": "Summon the panel",
      "inter.s1d": "Alt + ` / Ctrl + ` / Win + V — keep the modifier held",
      "inter.s2t": "Arrow-key navigation",
      "inter.s2d": "↑↓ moves selection · ←→ pages (or switches files in multi-file preview)",
      "inter.s3t": "Release the modifier = paste",
      "inter.s3d": "Navigating counts as cycling, so releasing the modifier pastes the current item and closes the panel",
      "inter.release": "Release = paste",
      "inter.link": "Read the interaction spec →",
      "sc.tag": "Shortcuts",
      "sc.h2": "Remember these and you're set",
      "sc.p": "Every shortcut can be re-recorded in Settings; see docs/KEYMAP.md for the full routing rules.",
      "sc.1t": "Show / hide the main panel",
      "sc.1d": "Remappable to Alt+` or take over Win+V",
      "sc.2t": "Select items up / down",
      "sc.2d": "Enter pastes and closes",
      "sc.3t": "Multi-file preview: switch file / page",
      "sc.3d": "Or PgUp / PgDn",
      "sc.4t": "Hold modifier + arrow keys",
      "sc.4d": "Release the modifier to paste",
      "sc.4k": "Alt + ↑↓←→",
      "sc.5t": "Tap the summon key to cycle, release to paste",
      "sc.5d": "Works with Alt / Ctrl / Win summon",
      "sc.5k": "tap ` + release",
      "sc.6t": "Paste the whole queue and clear it",
      "sc.6d": "In current queue order",
      "sc.7t": "Global toggle Normal / FIFO / LIFO",
      "sc.7d": "Shows the queue HUD instantly",
      "sc.8t": "Global paste-queue-All",
      "sc.8d": "Works in any application",
      "sc.9t": "File dialog jump",
      "sc.9d": "Favourite / recent folders + fuzzy search",
      "sc.10t": "Explorer Space preview",
      "sc.10d": "Press Space or Esc again to close",
      "sc.10k": "Space",
      "sc.11t": "Preview the current item",
      "sc.11d": "Space on an empty query · Ctrl+Space forces preview while typing · middle-click works too",
      "sc.12t": "Pin / unpin",
      "sc.12d": "Pinned items are never trimmed by capacity limits",
      "sc.13t": "Delete the current item",
      "sc.13d": "Two-step confirm: press Del once more",
      "sc.14t": "Cycle the type filter",
      "sc.14d": "All → Text → Image → File (four steps); pick Code / Link / Color / Snippet from the Type menu in the footer",
      "sc.15t": "Quick-paste by visible index (first 9)",
      "sc.15d": "Pastes item 1…9; the panel modifier is Ctrl by default and can be Alt / Win / CapsLock",
      "sc.15k": "Ctrl + 1…9",
      "sc.16t": "Show snippets only",
      "sc.16d": "Press again to show all; manage snippets in Settings → History & search",
      "sc.16k": "Modifier + Tab",
      "sc.17t": "Multi-select and paste all",
      "sc.17d": "Shift+↑↓ / Shift·Ctrl+click to add or remove, Enter pastes them all",
      "sc.18t": "Paste image OCR text",
      "sc.18d": "Pastes the text recognised in the current image into the foreground window",
      "sc.19t": "FIFO / LIFO enqueue · dequeue",
      "sc.19d": "Double-click always pastes directly without enqueuing",
      "sc.19k": "Alt + Click",
      "sc.20t": "Item right-click menu",
      "sc.20d": "Edit / save as snippet / paste as file or JSON / show only from one app",
      "sc.20k": "Right-click an item",
      "dl.tag": "Download",
      "dl.h2": "Pick your platform, start in 30 seconds",
      "dl.p": "Every artifact is built from source by GitHub Actions. Latest version is v{ver}; full history lives on the Releases page.",
      "dl.win": "Primary platform with every feature. Installer recommended; the portable zip is also available.",
      "dl.win1": "Installer",
      "dl.win2": "Portable (unzip & run)",
      "dl.mac": "Core features available (ad-hoc signed, not notarized). Right-click → Open the first time and grant Accessibility permission in System Settings.",
      "dl.mac1": "Disk image",
      "dl.linux": "Build skeleton for now: the pure-Rust parts compile and pass CI on all three platforms; desktop backends are pending.",
      "dl.linux1": "Tarball",
      "dl.linux2": "Debian package",
      "dl.foot": "First launch and every upgrade open a 10-step tour: pick a language, set up the global floating ball and FIFO / LIFO queues, choose hotkey and paste behaviour, walk through the panel productivity tour (quick-paste, snippets, right-click transforms, privacy & data, appearance & add-ons), the five system enhancers and optional plugins (inline completion / read-only vault fill — login items only, no process launched while disabled, with a direct shortcut to Vault settings), then finish with theme and autostart.",
      "dl.more": "All releases & changelog →",
      "foot.tagline": "A fast, light and handsome native clipboard manager & input enhancer, built with Rust + GPUI.",
      "foot.releases": "Releases",
      "foot.changelog": "Changelog",
      "foot.arch": "Architecture",
      "foot.issues": "Issues",
      "foot.built": "Built with Rust & GPUI · Windows · macOS · Linux"
    }
  };

  var state = {
    lang: "zh",
    version: "0.16.10",
    assets: []
  };

  function dict() { return I18N[state.lang] || I18N.zh; }

  function t(key) {
    var v = dict()[key];
    if (v == null) v = I18N.zh[key];
    if (v == null) return null;
    return v.replace("{ver}", state.version);
  }

  function applyLang(lang) {
    state.lang = lang === "en" ? "en" : "zh";
    document.documentElement.lang = state.lang === "en" ? "en" : "zh-CN";
    try { localStorage.setItem("clipx.lang", state.lang); } catch (e) {}
    var d = dict();
    document.querySelectorAll("[data-i18n]").forEach(function (el) {
      var key = el.getAttribute("data-i18n");
      var val = d[key];
      if (val == null) val = I18N.zh[key];
      if (val == null) return;
      el.textContent = val.replace("{ver}", state.version);
    });
    document.querySelectorAll("[data-i18n-alt]").forEach(function (el) {
      var key = el.getAttribute("data-i18n-alt");
      var val = d[key];
      if (val == null) val = I18N.zh[key];
      if (val != null) el.setAttribute("alt", val.replace("{ver}", state.version));
    });
    var titleEl = document.querySelector('meta[name="description"]');
    if (titleEl && d["meta.desc"]) titleEl.setAttribute("content", d["meta.desc"]);
    if (d["meta.title"]) document.title = d["meta.title"];
    document.querySelectorAll(".lang-switch button").forEach(function (b) {
      b.classList.toggle("active", b.getAttribute("data-lang") === state.lang);
    });
  }

  function initLang() {
    var saved = null;
    try { saved = localStorage.getItem("clipx.lang"); } catch (e) {}
    if (!saved) {
      var nav = (navigator.language || "zh").toLowerCase();
      saved = nav.indexOf("zh") === 0 ? "zh" : "en";
    }
    applyLang(saved);
    document.querySelectorAll(".lang-switch button").forEach(function (b) {
      b.addEventListener("click", function () { applyLang(b.getAttribute("data-lang")); });
    });
  }

  /* ---------------- reveal on scroll ---------------- */
  function initReveal() {
    var els = document.querySelectorAll(".reveal");
    if (!("IntersectionObserver" in window)) {
      els.forEach(function (el) { el.classList.add("in"); });
      return;
    }
    var io = new IntersectionObserver(function (entries) {
      entries.forEach(function (en) {
        if (en.isIntersecting) {
          en.target.classList.add("in");
          io.unobserve(en.target);
        }
      });
    }, { threshold: 0.12 });
    els.forEach(function (el) { io.observe(el); });
  }

  /* ---------------- card spotlight ---------------- */
  function initCards() {
    document.querySelectorAll(".card").forEach(function (c) {
      c.addEventListener("mousemove", function (e) {
        var r = c.getBoundingClientRect();
        c.style.setProperty("--mx", (e.clientX - r.left) + "px");
        c.style.setProperty("--my", (e.clientY - r.top) + "px");
      });
    });
  }

  /* ---------------- mockup: cycle selected row ---------------- */
  function initMockup() {
    var rows = Array.prototype.slice.call(document.querySelectorAll(".win-list .row"));
    if (rows.length < 2) return;
    if (window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    var idx = 0;
    setInterval(function () {
      rows[idx].classList.remove("active");
      idx = (idx + 1) % rows.length;
      rows[idx].classList.add("active");
    }, 2200);
  }

  /* ---------------- screenshot lightbox ---------------- */
  function initLightbox() {
    var box = document.getElementById("lightbox");
    if (!box) return;
    var img = box.querySelector(".lightbox-img");
    var closeBtn = box.querySelector(".lightbox-close");
    var lastFocus = null;
    var hideTimer = null;
    function open(src, alt) {
      if (!src) return;
      if (hideTimer) { window.clearTimeout(hideTimer); hideTimer = null; }
      lastFocus = document.activeElement;
      img.src = src;
      img.alt = alt || "";
      box.hidden = false;
      document.body.classList.add("no-scroll");
      window.requestAnimationFrame(function () { box.classList.add("open"); });
      if (closeBtn) closeBtn.focus();
    }
    function close() {
      if (box.hidden) return;
      box.classList.remove("open");
      document.body.classList.remove("no-scroll");
      hideTimer = window.setTimeout(function () {
        box.hidden = true;
        img.removeAttribute("src");
        hideTimer = null;
      }, 220);
      if (lastFocus && lastFocus.focus) lastFocus.focus();
    }
    document.querySelectorAll(".shot-media").forEach(function (btn) {
      btn.addEventListener("click", function () {
        var thumb = btn.querySelector("img");
        open(btn.getAttribute("data-shot"), thumb ? thumb.getAttribute("alt") : "");
      });
    });
    if (closeBtn) closeBtn.addEventListener("click", close);
    box.addEventListener("click", function (e) { if (e.target === box) close(); });
    document.addEventListener("keydown", function (e) {
      if (e.key === "Escape" || e.key === "Esc") close();
    });
  }

  /* ---------------- keypad demo ---------------- */
  function initKeypad() {
    var pad = document.querySelector(".keys-pad");
    if (!pad) return;
    if (window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    var mod = pad.querySelector('[data-key="mod"]');
    var release = pad.querySelector('[data-key="release"]');
    var arrows = Array.prototype.slice.call(pad.querySelectorAll(".key:not(.mod):not([data-key='release'])"));
    var step = 0;
    var seq = [0, 1, 2, 3, 1, 2, 0, 3]; // arrow indices
    function tick() {
      mod.classList.remove("lit-mod");
      arrows.forEach(function (a) { a.classList.remove("lit"); });
      release.classList.remove("lit");
      var phase = step % (seq.length + 2);
      if (phase === 0) {
        mod.classList.add("lit-mod");
      } else if (phase <= seq.length) {
        mod.classList.add("lit-mod");
        arrows[seq[phase - 1]].classList.add("lit");
      } else {
        release.classList.add("lit");
      }
      step++;
    }
    tick();
    setInterval(tick, 680);
  }

  /* ---------------- live release assets ---------------- */
  function pickAsset(assets, suffix) {
    for (var i = 0; i < assets.length; i++) {
      if (assets[i].name.toLowerCase().indexOf(suffix) >= 0) return assets[i];
    }
    return null;
  }

  function wireAssets(assets, version) {
    var map = {
      setup: ["dl-win-setup", "-setup.exe"],
      portable: ["dl-win-portable", "portable.zip"],
      macos: ["dl-mac-dmg", ".dmg"],
      linux: ["dl-linux-tar", "linux-x64.tar.gz"],
      deb: ["dl-linux-deb", ".deb"]
    };
    Object.keys(map).forEach(function (key) {
      var hit = pickAsset(assets, map[key][1]);
      if (!hit) return;
      var link = document.getElementById(map[key][0]);
      if (link) link.setAttribute("href", hit.browser_download_url);
      document.querySelectorAll('[data-asset="' + key + '"]').forEach(function (el) {
        el.textContent = hit.name;
      });
    });
    if (version) {
      state.version = version;
      document.querySelectorAll(".eyebrow b").forEach(function (el) { el.textContent = "v" + version; });
      applyLang(state.lang);
    }
  }

  function initLatestRelease() {
    if (!window.fetch) return;
    fetch("https://api.github.com/repos/chaojimct/clipx/releases/latest", { headers: { Accept: "application/vnd.github+json" } })
      .then(function (r) { return r.ok ? r.json() : null; })
      .then(function (rel) {
        if (!rel || !rel.assets) return;
        var ver = (rel.tag_name || "").replace(/^v/, "");
        wireAssets(rel.assets, ver || null);
      })
      .catch(function () { /* keep static fallbacks */ });
  }

  document.addEventListener("DOMContentLoaded", function () {
    initLang();
    initReveal();
    initCards();
    initLightbox();
    initKeypad();
    initLatestRelease();
  });
})();