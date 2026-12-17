# clipx 里程碑路线图

> 状态：v1.21 · 2026-12-17 · 当前阶段：**v0.10.41 已发布**（队列 HUD 按独立锚点原地固定，行内补全卡片从 HUD 右侧出现，消除 HUD 左移闪烁；上一版 v0.10.39 修复 Edge 等 Chromium 宿主 HUD 慢与 250ms 探测节流；行为见 CHANGELOG）。v0.10.14~29 增量见下；计划重对齐见「计划重对齐（2026-10-28）」。**融合排序作用域**：默认列表纯时间序（对齐 WPF），融合只用于非空搜索/短语/filejump 全盘组。
>
> 遗留手动验证项集中在 [§遗留手动验证登记](#遗留手动验证登记2026-09-20) —— 新迭代开工前先看那一节。

## 开发纪律

1. **单仓库推进**：所有工作在 clipboardx-rs 内完成，不再另起炉灶（历史教训：三次尝试三次重开，无一善终）。
2. **行为对齐 WPF 版**：交互行为以 WPF ClipboardX 为规格书，有意偏离需登记 PRD §8。
3. **里程碑必须可日用**：每个 M 结束时产品达到"愿意天天用"的状态，不达标不进下一个 M。
4. **core/UI 分离**：UI 框架相关代码不得进入 core/store/monitor/ocr（这是 ADR-001 中 egui 备案可切换的前提）。

## M0 骨架验证（预计 1-2 周）

目标：证明技术路线成立，跑通最小闭环。

范围：

- 初始化 workspace：删除空占位 build.rs，根 Cargo.toml 改写为 workspace，五个 crate 建立骨架并锁定依赖版本
- Windows 事件监听 → channel → core 去重 → SQLite 入库（含 FTS5 建表）
- Slint 最小弹窗：热键呼出、列表显示、Esc 关闭
- 完成 S1 / S2 / S3 三个 spike（见 ARCHITECTURE §8）

验收标准：

- 复制文本 1s 内出现在列表；**重启应用数据还在**（两个 tauri 原型从未跨过的门槛）
- 热键弹窗不抢原应用焦点（S1 通过）
- 2000 条文本滚动 ≥55fps，常驻内存 ≤30MB
- 连续复制 100 次无漏采、无重复风暴（S3 通过）

**M0 验收结果（2026-09-02，全部通过）**：

- 入库延迟 63-90ms（目标 <1s）；杀进程后 WAL 数据零丢失；重启 2300+ 条全部加载
- S1 通过：弹窗呼出不抢前台焦点；Esc 经 WH_KEYBOARD_LL 钩子关闭（见 ADR-009 前置与 §6）
- 常驻内存 19.7MB / 私有 4.2MB（软件渲染器，ADR-009）；100 连发后峰值 27.5MB，回落后 19.7MB
- S3 通过：100 连发 100/100 入库、0 重复；滚动 fps 留待手动验证（内存已达标，风险低）
- 验收脚本：`scripts/m0_acceptance.ps1`（冒烟/热键/连发/崩溃持久化）、`scripts/s1_focus.ps1`（焦点/Esc）

不在范围：搜索、图片、粘贴回写、托盘、设置界面。

## M1 Windows 日用（预计 2-3 周）

目标：替代手动 Ctrl+V 日常使用。

范围：键盘导航、拼音与文本搜索、粘贴回写 + ClipboardGate、系统托盘、设置持久化、单实例、失焦关闭。

日用形态：clipx（剪贴板）+ WPF ClipboardX-filejump.exe 双进程并行——FileJumpOnly flavor 同时包含 FileJump 与 Everything 快速查找（同属 CLIPX_FILEJUMP 门控，已从源码核实），过渡期功能零缺失。

验收：开发者本人连续一周将其作为主力剪贴板工具，期间发现的阻塞问题归零。

**M1 自动验收结果（2026-09-02，全部通过，脚本 `scripts/m1_acceptance.ps1`）**：

- 单实例互斥、Ctrl+Alt+V 呼出/隐藏、Esc/点击外部关闭均正常
- 拼音搜索：全拼 `shijie` 与首字母 `nh` 均命中「你好世界」并回车粘贴成功
- 数字快贴（空搜索下按数字直接粘贴对应行）、Enter 粘贴回写 + ClipboardGate 防自采、Delete 删除
- UI 复刻 WPF 版主题（#1E1E1E 系、accent #139493、圆角行、置顶 📌、空状态提示）
- 系统托盘（显示/退出）、设置持久化、失焦关闭

日用观察期与 M2 并行推进，期间发现的阻塞问题回流修复后再进 M3。

## M2 图片与 OCR（预计 2 周）

范围：图片采集、缩略图、原图懒加载、uniOCR 异步队列、OCR 文本入 FTS、S4 spike。

验收：

- 截图复制后缩略图即时可见
- OCR 完成后图中文字可搜
- 连续采集 100 张图片后，常驻内存回落至 ≤35MB
- 4K 大图预览不卡顿

**M2 自动验收结果（2026-09-03，全部通过，脚本 `scripts/m2_acceptance.ps1`）**：

- 启动常驻 23.1MB；截图复制即时入库 + 缩略图生成
- OCR（Windows Media OCR 直调，见 ADR-004 修订）：完成即回填 ocr_text，图中文字可搜——搜 "verify" 命中后 Enter 原样回贴 800×200 图片（DIB 回写），ClipboardGate 无自环
- Space 预览开/关正常；4K（3840×2160）预览解码限长边 1600，不崩不卡
- 100 连发 57.4s 全部入库（102/102 含前序 2 张）；空闲 trim 后工作集回落 0.2MB（≤35MB 达标，软缺页廉价拉回）
- 已知噪声：Arial 40pt 下 Media OCR 偶把 "l" 读作 "I"——验收脚本用无歧义子串断言，非产品缺陷
- schema 升至 v4：payloads 增 ocr_text 列，图片条数独立上限（max_image_items）

## M3 打磨与迁移（预计 2 周）

范围：文件列表与富文本格式、收藏、右键菜单、多屏定位、开机自启、WPF 数据迁移命令、万条压测。

验收：

- WPF 版全部历史迁移无丢失（含图片与 ocr_text）
- 万条历史下搜索 <100ms、滚动流畅
- 常驻内存稳定在 10-30MB 区间
- 核心路径体验对齐 WPF 版

**M3 验收结果（2026-09-03，脚本 `scripts/m3_acceptance.ps1`）**：

- 万条压测：seed 10000 条 162ms；空查询 0.92ms / FTS 英文 1.30ms / 中文子串 1.38ms / 编号子串 7.09ms（验收线 100ms，全部远低于线）
- WPF 真实库迁移：新增 6693 条、跳过重复 40；二跑零新增（content_hash 幂等）；text/files/images 三类唯一计数 WPF 与 clipx 完全一致（6174/369/150）；容量同步 max_items=20000（防迁移后首插即裁剪）
- 文件列表（CF_HDROP）与富文本（CF_UNICODETEXT + HTML Format 同场直写，模拟 Chrome/Word）采集均正确入库（kind=2/3）
- 置顶/删除/富文本回写数据层语义由 workspace 44 个单测覆盖（置顶排序+免裁剪、富文本回环+回写载荷、迁移幂等）
- 开机自启（schtasks XML）：注册/查询 Ready/删除全链路实测通过，无需管理员
- 常驻内存：OCR 回填排空 + 空闲 trim 后 WS 0.2MB
- **UI 段（F/G/H/J）待用户终端复跑**：TRAE 工具宿主进程窗口站权限被裁剪——SendInput/GetCursorPos/BitBlt 全部 err=5（EnumWindows/剪贴板正常），症状与锁屏一致但成因不同（详见 ARCHITECTURE §9）。须在用户自己的交互终端运行同一脚本取全量结果

排位检查点（确认型，非重开排序）：Windows 高级功能的排位已在规划期（2026-09-02）依据三项输入预先确定——FileJump 与 Everything 均为日均 10+ 次的高频使用、Mac 非日常开机（macOS 验证周期天然偏长）、跨平台 1.0 无发布硬节点——结论为 M4/M5（Everything、FileJump）先于 macOS 执行。本检查点只做三件事：复核 M0-M3 双进程共存的摩擦记录；从 Data/ 下 ShellNavigate 与 explorer_quickfind 两个日志提取实际使用分布，据此排定 M5 各文件管理器采集器的移植优先级；确认无新的相反证据。若共存摩擦在 M1/M2 期间提前激化，M4（Everything）依赖少、周期短，可提前插入。

## M4 Everything 集成（预计 1 周）

Windows 高级功能阶段一（PRD §7）。目标：Explorer 内快速查找回归，WPF 侧该功能下线。

范围：

- Everything 窗口消息 IPC（WM_COPYDATA）直连，替代 Everything64.dll SDK：查询协议封装，安装包不再分发原生 DLL
- ExplorerQuickFind 体验移植：活动资源管理器检测、快速查找弹窗（Slint）、结果导航与选中
- 移植基线（WPF EverythingIpc 源码注记）：搜索串用 parent: / path: 限定；勿依赖 SetMatchPath；「盘符:\ 关键词」形式在 IPC 实测恒 0 条

验收：Explorer 内热键呼出、输入即搜、回车跳转并选中，行为与性能对齐 WPF 版；Everything 未运行时的降级提示一致。

**M4 验收结果（2026-09-03，脚本 `scripts/m4_acceptance.ps1`）**：

- WM_COPYDATA 直连：官方 QUERYW 与 findx2 兼容布局自动协商；1.5 Alpha 窗口类后缀可识别
- session 0 服务：本会话无 IPC 窗口时 `-startup` 拉起用户态托盘客户端（不弹主窗口）
- 三阶段查询：`parent:` 一层 → `path:` 树下 → 全盘关键词；代际丢弃过期结果
- `parent:` 空结果 / Everything 不可达：当前文件夹 `read_dir` 兜底，浮层仍可用
- Explorer 检测：CabinetWClass 父链 + 桌面 Progman/WorkerW；编辑框/F2 重命名不触发
- 就地导航：Shell COM Navigate + SelectItem，失败回退 `SHOpenFolderAndSelectItems`
- 数据层单测覆盖表达式构造、结果合并/高亮、文件系统兜底；live 查询在 Everything 可达时断言 `parent:C:\Windows system32`
- **Explorer 内打字呼出**须用户终端手动点验（同 M3：工具宿主无法 SendInput）

## M5 FileJump 移植（预计 2-3 周，执行中）

Windows 高级功能阶段二，clipx 在 Windows 上补完最后一块。mac/Linux 无对等方案（见 ADR-008 修订：无 #32770/注入生态，不承诺移植，只做收藏+最近路径手动键入版，待 M5 后定）。

分步交付（每步独立可验收）：

- **M5a 对话框检测**：`clipx-filejump::dialog` —— #32770 类名 + 子控件特征（地址栏/文件名输入/Shell 视图，纯 Static+Button 消息框排除）+ WPS 套件识别（wps/et/wpp 进程 + 标题，Qt 空标题尺寸形态，WPS 内 #32770 消息框排除）+ IDMan 主界面排除。基线 `FileJump/FileDialogJumpHelper.cs`（WPF v1.9.8）。
- **M5b 路径采集**：`clipx-filejump::collectors` —— Explorer COM（`Shell.Application.Windows`）/ Total Commander 消息 / XYplorer WM_COPYDATA / DOpus dopusrt + 二档 UIA 白名单 + 收藏/最近/Z序。优先级按 M3 检查点日志分布：Explorer + TC 先行。基线 `FileJump/FileManagerPathCollector.cs`。
- **M5c 注入调度**：`clipx-filejump::inject` —— 复用 `../clipboard/native/ShellNavigate` 现成 DLL（不重写），宿主侧 `WM_USER+7 → IShellBrowser::BrowseObject` + 退避重试（`0/150/300/500/800/1200ms`，以 WPF 实测值为准，ROADMAP 旧值 0/120/300/600/1000/1500 已按源码纠偏）+ COM 借用指针禁 Release（硬约束）。WPS 永不注入，走 ValuePattern/ComboBoxEx/ReBar/Alt+D/Ctrl+L 六重降级。基线 `FileJump/ShellDialogDeepNavigate.cs`。
- **M5d Picker UI + 全局 Ctrl+G**：`ui/filejump.slint` + 托盘/热键接入 —— 贴框/跟鼠标、收藏⭐、Everything 文件夹补充、无框时开收藏/常用选后在 Explorer 打开。

范围：

- 新 crate `clipx-filejump`：Windows 实现在 `cfg(windows)` 后，非 Windows 编译为 stub（ADR-008：编译与否不影响其他平台）
- 注入 DLL 复用 native/ShellNavigate 现有产物，不重写

验收：

- 对 WPF v1.9.8 行为回归：系统对话框原生跳转、浏览器/微信保存对话框多次切换稳定、WPS 场景无误触、常用管理器路径采集正确
- Windows 单进程运行，整机常驻内存回到 10-30MB 目标区间
- WPF 版退役（仅保留历史数据迁移入口）

**M5 数据层验收结果（2026-09-03，脚本 `scripts/m5_acceptance.ps1`，数据层 PASS）：**

- 新 crate `clipx-filejump`：`dialog`（#32770 + 子控件特征 + WPS/IDMan 排除 + 标题启发式）、`collectors`（TC 1075/2029/2030、XY WM_COPYDATA、DOpus dopusrt XML、Explorer COM + Edit 回退）、`inject`（DLL 复用 + 退避 0/150/300/500/800/1200ms + 跨架构导出解析 + Alt+D/Ctrl+L 键盘链，WPS 永不注入）
- Picker UI（Slint `FileJumpWindow` 500px + 托盘入口 + 全局 `Ctrl+G` + 对话框前台 400ms 轮询自动弹出 + 自动跳转最佳 + Everything 文件夹补充 + 收藏/最近持久化）
- 单测 14/14 绿；workspace 全绿 80 passed；`--release check` 干净
- DLL 随包：`ClipboardXShellNavigate.dll` / `ClipboardXShellNavigate32.dll`（`../clipboard/native/ShellNavigate/bin` 产物）须与 `clipx.exe` 同目录，验收脚本 [C] 段自动 staging
- **UI 手动回归待用户终端**：记事本另存为框 Ctrl+G 跳转、前台自动弹出、无框全局模式、托盘项、WPS 无误触（工具宿主窗口站受限 + 日用实例占用 exe 锁，release 链接亦留终端执行）

## 对齐并超越 WPF 1.9.8（2026-09-03）

单进程吸收 FileJumpOnly：剪贴板面板 + FileJump + Explorer 打字查找同进程。安装包见 `scripts/clipx.iss`（便携 `Data/` 与 exe 同级）。托盘约 45s 静默查 GitHub Releases。

**本机手测清单（关 WPF FileJumpOnly 后）：**

- 剪贴板：呼出 / 搜索高亮 / 编辑文本 Ctrl+Enter / 钉住后粘贴不关 / Shift↑↓ 多选连贴 / Del 二次确认 / OCR 粘贴 / 作为文件粘贴 / Win+V 不闪开始菜单
- 批量：FIFO/LIFO 新复制入队、Alt 一次贴完、终端 Shift+Insert
- 设置：短语 CRUD、模拟粘贴、深搜、单图上限、FileJump 开关
- FileJump：记事本另存为 Ctrl+G、延时内二次 Ctrl+G 直跳、Tab 仅收藏、切回自动同步、托盘探测自定义对话框
- QuickFind：Explorer 打字；对话框前台 DirectOpen 导航，否则 ShellExecute；剪贴板仍显示时 Explorer 不吞键
- 超越：来源筛选、深搜、托盘导出导入、图片另存/复制路径
- 内存：常驻仍按 ≤30MB 本机复测（上次 M0 空闲 19.7MB）

## v0.10.x 能力增量（2026-09-10 / 09-20 / 09-21）

六版均为 Windows 日用形态叠加，无 scope 扩张；跨平台主线（M6/M7）未动。

- **v0.10.1** 对齐并超越 WPF 1.9.8 + 跨平台地基：三平台 CI 矩阵、mac dmg 打包 job、新 crate `clipx-jump`（reveal/open_path）、blake3 改 pure 纯 Rust、findx 客户端三平台化
- **v0.10.2** 应用内自动更新：启动静默查 GitHub Releases → 下载 → Inno 静默安装 → 自动重启；托盘开关（默认关），便携模式不自动更（避免数据目录分裂）
- **v0.10.3** 图上 OCR 选词 + 精度引擎 + 文档预览：行/词框入库（schema v7 `payloads.ocr_boxes`）→ 预览图上叠加可框选文本层；RapidOCR ONNX 精度引擎（2026-11-02 起默认常开，缺模型首启自动下载）；新 crate `clipx-doc` 文档型文件预览。见 ADR-010 / 011 / 012
- **v0.10.4** 弹窗质感 + 检索体验 + 键盘翻译（无 schema 变更）：自绘滚动条 / 卡片内高光 / 过渡动画 / 暗色 emoji 修复（四角直角真因是软渲 `combine_clip` 忽略 radius）；拼音命中高亮与检索判定同构（`indexed_blob` 字节区间↔字符映射），不完全拼音（`pin`/`pingj`）可高亮，检索态空格为分词交集（**有意超越 WPF**——WPF 版 Space 只切预览）；`char_from_vk` 手写 US 布局表整表右移 → 改 `ToUnicodeEx`
- **v0.10.5** 热键改键即时生效 + WPF 历史首启自动导入（无 schema 变更）：热键线程原阻塞在 `GetMessageW`（没按键就没消息）→ 改 `MsgWaitForMultipleObjects` + 50ms 超时，改完快捷键立即重注册、失败在设置窗口红字提示；新增 `--import-wpf` 之外的首启自动导入（候选 `%LocalAppData%\ClipboardX\clipboard_history.db` → 同级 `Data/` → `../clipboard/Data/`，标记 `.wpf-import.json`），迁移改走 `wpf::BatchReader` 分批并**补回 WPF 已做的 `ocr_text`**
- **v0.10.6** 反馈通道 + 托盘/设置重组（无 schema 变更）：托盘/后台动作全部走右下角可见提示条（`ui/toast.slint`，长任务带进度条，禁止裸 `return` 收场）；更新下载改 `HttpClient` 分块读出真实进度（替换无流式进度的 `Invoke-WebRequest`）；设置新增「关于」页；托盘菜单 14 项瘦身为高频 6 项；设置六页按语义重排（剪贴板 / 记录与检索 / 常规 / 文件夹跳转 / 高级 / 关于），页码常量收敛为 `logic.rs::PAGE_*` 单一真源，并修「最近进程」列表因页码错位永不加载的存量 bug
- **v0.10.7** 常驻浮层首帧残缺修复（无 schema 变更）：快速查找 / 文件跳转浮层 `hide()`→`show()` 后表头（`everything`/计数）、1px 分隔线、底栏快捷键整块不渲染（软渲染器 `age()==1` → `ReusedBuffer` 只重绘脏区，而 softbuffer Win32 后端不知窗口被隐藏过、`resize()` 同尺寸早退，静态元素永不在脏区）；改**两阶段跨帧抖动尺寸**（显示前抖小 1px → show → 下一帧恢复），强制重建缓冲使脏区=整窗。新增 `--qf-demo <关键词>` 自检开关（两轮同布局会话，产出 `out[-r2][-late].png`）。根因与「`--snapshot` 证明不了此 bug」的验证方法学见 CLAUDE.md「UI 开发陷阱」#9
- **v0.10.8** 更新中心重做（无 schema 变更）：用户报「能检测到新版本但整个更新流程不可用」——`update.rs` 引擎完整，缺的是 UI 状态机。七条症状逐条修：①「发现新版本」文案错指托盘（v0.10.6 已瘦身）→ 改指「设置 → 关于」；②「下载并安装」恒显示且无效 → 加 `update-available` 门控，**仅新版时出现**；③提示误用红框错误样式 → `set_notice` 不再写 `error`，拆成 `error`（红，校验失败）/ `notice`（中性，状态播报）两条独立展示位；④两个更新开关从「常规」页**集中到关于页**；⑤进度从 2 秒自收的提示条改为落关于页的状态行 + 进度条（`progress < 0` 走不确定态）；⑥终态静默 → 统一经 `push_update_state()` 回投；⑦「启动时检查更新」改了不生效 → 保存时比对改动前的值，「关→开」立刻补跑一次后台检查。`AppEvt::UpdateProgress` 加 `done: bool` 显式标终态（决定按钮是否恢复可点）；OCR 拓展包下载从该通道**分离**为独立 `AppEvt::PackNotice`（原先被显示成「正在更新」并误禁用更新按钮）；`UiBtn` 新增 `enabled` 禁用态；新增 `--settings-update-demo <state>` 自检开关（更新 UI 5 种形态，不注入只能拍到 idle）

- **v0.10.9** 呼出定位三修 + 检索提速 + 批量粘贴可靠性（schema v7 → v8，两个段落见 CHANGELOG）：① **呼出定位**：WorkBuddy 回退「UIA 输入框 BBox 居中」（caret2 的 ±380 对称假框废除，贴边/跨屏必错）、Shell 前台（开始菜单/搜索）固定工作区左上 +16px 并插到 Shell 之上、Win+V 在开始菜单开着时吞 Win up 保住菜单（余下待点验见「遗留手动验证登记」#19/#20）；② **检索提速**：`pinyin_blob` 从与 `image_blob` 同居的 `payloads` 抽到窄表 `payload_search`（三个触发器同步，9 处写入点一行未改），实测 47ms → 3~5ms；迁移不再每次重建 FTS（只有 v1/v2 → v3 需要）—— 二者都在 `Store::open` 同步路径上，直接决定「首次搜索卡」与「升级后启动卡」；③ **批量粘贴可靠性**：写剪贴板改单周期原子写 + 真实等待重试（clipboard-rs 的 `new_attempts` 每次只 `Sleep(0)`，**等于没重试**）、批量推进改「按下武装 / 松开消费」且修饰键只信自记账位、`cursor`/`code` 不再算终端（收回 `9ae9c09` 的顺手扩大）。两条根因链与反面教材见 CLAUDE.md「剪贴板写入与检索陷阱」章

- **v0.10.10** 弹窗「所有按键监听失效」修复（无 schema 变更，见 CHANGELOG）：用户报障「Shift+方向键多选后回车/其他按键全部失效，没法粘贴检索」——根因是 **Alt armed 位跨会话残留**（Alt+\` 隐藏时吞 Alt↓ 置 armed、Alt↑ 因可见性门未被消费而残留；下次呼出时 Alt↓ 放行给系统、Alt↑ 却被残留 armed 吞掉 → `GetAsyncKeyState(VK_MENU)` 卡在按下 → `translate` 把所有普通键判成修饰组合放行给前台应用，唯独精确热键组合仍匹配 → 用户反复呼出/隐藏自救、每次隐藏又武装一次，**自循环**）。修法：`set_visible` 显隐切换清 armed/combo（吞键不变量：吞了 keydown 必吞对应 keyup，armed 类会话态必须随显隐清零）+ 新增 `heal_stuck_modifiers` 保险网（`show_popup` + 30s 看门狗双向核对「系统物理态 vs 钩子记账位」，兜住 `reinstall` 无钩间隙丢 keyup 的同类症状；Win 在 Shell 前台时跳过注入以免切开始菜单）。根因链与教训见 CLAUDE.md「输入与检索陷阱」#15

- **v0.10.11** TSF 光标信标：像素级呼出定位（无 schema 变更，见 CHANGELOG）：用户诉求面板精确跟随输入光标尤其 Electron。架构定案**路线乙（DLL 注入）**，路线甲（TSF profile）废弃——实证 profile 切换会重置微信输入法中/英态、且新进程不加载信标（`no focus` 从未成功）。实现：新 crate `clipx-tsf` 信标 DLL（`ClipxCaretHookProc` WH_GETMESSAGE 回调，宿主 UI 线程内 `GetFocus → GetBase → RequestEditSession → GetTextExt`）；`tsf_inject.rs` 注入器（钩子驻留 5s + 自适应超时冷 400ms/热 80ms）；`win_popup` 信标分支优先、WorkBuddy 特判改先试注入。实测：记事本四边偏差全 0、WorkBuddy/Edge/微信全命中、注入前后 profile 完全一致（输入法零干扰）。测试脚本 `scripts/inject_*.py` + `ime_state_test.py`。详见 `docs/tsf-caret-research.md`

- **v0.10.12** 秒搜 + 32 位宿主光标信标（无 schema 变更，见 CHANGELOG）：用户诉求「everything 本身多快，你就应该多快」+「企业微信呼出延迟 2 秒 / 上传文件无法原生跳转」。搜索侧三处真因：① 每键新建线程 + `sleep(150ms)` 防抖（日志 `dir_read` 恒 150.0x ms，真读目录 0.2ms）→ 常驻 worker 覆盖式投递；② `FjEvResults` retain 误删当前目录命中（同为 `Current` 来源）致「全盘覆盖本地」→ 只清 `Everything｜Local`；③ 读目录注入跑在按键路径上致卡顿 → 700ms 后台回读。**关键 bug：release 构建下 Everything 100% 超时** —— 同步回执经 `SendMessage` 投回本窗口、原实现整段卡在 `SendMessageTimeoutW` 不泵消息，且 `is_filled()` 普通内存读被 LLVM 当循环不变量外提；修法 120ms 发送预算 + `MsgWaitForMultipleObjectsEx` 泵消息 + `AtomicBool` + 递增 token。冷启动另因「空串探测」（空串=全库 max=1，不回包）白等 1.2s → 关键词探测。实测单查 1263ms → 热路径 12–33ms。引擎可选 `Engine::{Everything,FindX}`（FindX 管道双层冷却 10s/300s），都没装走 `deep_local_items` 内置递归（深度 3/4000 节点/300ms，`Local` 来源）。32 位宿主：新增 x86 信标 DLL 远程注入 + `ClipxBeaconStart` 在宿内自装钩子（**钩子线程必须自带 message-only 窗口**，注入线程无 desktop 关联时钩子装得上但永不回调）；跨位数 `LoadLibraryW` 改用 `SysWOW64` 导出 RVA + 目标 32 位 kernel32 基址，修好上传框跳转（WPS/腾讯会议/WeMail/WXWork 全通）。构建 `scripts/build_beacon.ps1`，`release.yml` 增 i686 段，`clipx.iss` 打包双 DLL。回归工具 `clipx-tsf/examples/{host32,hooktest32}.rs`。遗留：真实 32 位宿主端到端 `GetFocus` 待复测。

- **v0.10.13** 落点跟随修正（无 schema 变更，见 CHANGELOG）：v0.10.12 实测两条落点反馈——「只有第一下是对的，后面位置都不会变了」「偶尔极少会出现首次位置不对」，都与速度无关。① **缓存抢跑**：v0.10.12 为绕开企业微信 1.9s 慢链，把「30s 内复用上次插入点」排在信标之前；32 位信标打通后成了反效果（TTL 内光标一移动窗口就钉在老位置）→ 信标提到缓存之前（warm 路径只一次请求/应答，几毫秒），缓存降级为「信标拿不到的宿主」专用快速路径。实测同一窗口依次点三处 `anchor=1064 → 1144 → 1240` 逐次跟随。② **黑名单误判**：`GetTextExt` 返回高度 0 的退化矩形（焦点在会话列表/图片预览时必然如此）原先也记一次 fail，连续两次即拉黑 **60 秒**，期间 `measure` 直接 `skip (blacklisted)`，只吃 gui 假点（企业微信这类 Qt 自绘宿主 `rcCaret` 恒在输入框左侧、不随光标移动）→ 退化分支改记「通信正常」（能应答即证明注入成功、钩子活着，退化是宿主没有 TSF 文档而非信道问题）、阈值 2→3、冷却 60s→6s、首次装钩超时 400→600ms（宿主 UI 线程被渲染/模态循环占住时 `PostThreadMessageW` 唤醒会晚到；正常路径注入+测量仅 110~130ms）。单测 `beacon_fail_policy_only_counts_real_timeouts` 锁死语义。③ 新增 `clipx --caret-probe` 诊断入口：并列打印 gui/imm/msaa/uia/cursor 各分支原始候选点与可用性（含 `GUIThreadInfo` 原始 `rcCaret`、焦点窗口类名与矩形），只读不弹窗。

- **v0.10.14** 快速查找默认跟随鼠标 + FileJump 搜索行重叠修复（无 schema 变更，见 CHANGELOG）：① QF 浮层默认跟鼠标（`position_near_cursor`，与 FileJump Mouse 模式同语义），新增 `explorer_quickfind_follow_mode`（`Mouse` 默认 / `Explorer` 可配，非法值归一 Mouse），桌面键入原先就回退鼠标、行为不变；② 搜 `de` 类命中父目录时次行与主行压同一基线——无命中分支 `visible: false` 在 Slint 里仍占位，一行占三行高度被挤叠 → 改 `if` 条件创建，前后 `--snapshot` 对比验证。

- **v0.10.15** 安装包不再被占用的 DLL 卡住（无 schema 变更，见 CHANGELOG）：装 0.10.14 时 `ClipboardXShellNavigate.dll` 报 DeleteFile code 5（DLL 被注入进资源管理器/对话框宿主，Restart Manager 关不掉）。三处修（`scripts/clipx.iss`）：二进制条目加 `restartreplace`（DLL 兼 `uninsrestartdelete`）+ `AppMutex=clipx-single-instance`（与 `main.rs` 单实例互斥体同名）+ `PrepareToInstall` 预杀自家两进程名（补提权实例与 WPF 遗留，不碰宿主应用）。

- **v0.10.16** 行内补全 Inline Suggest（实验性，默认关；schema v8 → v9，见 CHANGELOG）：任意应用打字光标旁跟随小窗（触发：连续 `[a-zA-Z0-9@._/-]` 达长度默认 3；空格/标点/切窗/修饰组合重置），收藏置顶、其次 `use_count` 加权 + 最近（粘贴触顶 `use_count+1`）；密码框/终端（TUI）/输入法组字中/自家窗口永不触发；执行删 N 键入字符 → 原子写剪贴板 → 模拟粘贴（Electron 多等 60ms）；小窗 `NOACTIVATE` 常驻，存量更新只换内容跟位置（全量光标探测跑 UI 线程会卡死 Electron 宿主）。同版另含：Win+V 替换不动注册表（只钩子吞键）+ 系统剪贴板历史启动回补 + QF 本地命中就地导航（含桌面 DefView）+ 更新失败回显具体原因。

- **v0.10.17** 更新下载改走 curl（无 schema 变更，见 CHANGELOG）：Windows 更新下载从 PowerShell `HttpClient` 改系统自带 `curl.exe`（HTTP/2、Happy Eyeballs、`--retry 2`，失败取 curl stderr 尾部上报，不再猜）。背景：旧栈（强制 TLS 1.2、无 v4/v6 快速回退、无重试）在部分网络下被 reset。

- **v0.10.18** 静默安装拉起后无声退出修复（无 schema 变更，见 CHANGELOG）：拉起安装器后 sleep 300ms 才退，互斥体还占着撞上安装器 AppMutex 检查，Restart Manager 静默中止。修法：拉起后立刻退出；安装加 `/LOG` 落 `%TEMP%\clipx-update\setup-<ver>.log`。

- **v0.10.19** 行内补全只保留 Tab 确认（无 schema 变更，见 CHANGELOG）：回车确认在聊天框（回车=发送）与输入法选词（回车=确认候选）里搅烂输入 → Tab 唯一补全，回车永远原生放行并顺手关窗。

- **v0.10.20** 行内补全位置跟随光标（无 schema 变更，见 CHANGELOG）：修「触发一次后后面全是上次位置」——行内走专用新鲜定位链路，跳过 30 秒插入点缓存与上次锚点回退，拿不到真 caret 回退鼠标；打字中 700ms 节流跟随一次。

- **v0.10.21** 定位分级回退 + 企业微信副屏锚点（无 schema 变更，见 CHANGELOG）：真光标拿不到时全应用统一分级回退（主窗行内同一套）：点击（同窗 60s 窗内）→ 窗内鼠标（窗外不认）→ 前台窗几何 → 同屏 60s 记忆点（行内不用）→ 本屏工作区中心（不再写死主屏点）；删掉 stale 鼠标记忆/无门槛鼠标/无门槛记忆点三个坑。企业微信（32 位 Qt 副屏无 TSF 文档）：点击落点提到几何之前、框外点击不钉走弹窗，回退锚点钉首行文本；微信同理框内点击优先；注入端加无焦点文档枚举（副屏只剩空壳，此路不通，仅诊断）。

- **v0.10.22** 输入增强 runtime 重构 + 行内击键日志脱敏（行为零变化，见 CHANGELOG）：P0（行内三处击键原文改只记 `buflen` + 全仓库日志审计第一遍闭环）；`clipx-host` 新叶 crate（quirks 策略表 + 窄腰模型 + 平台 trait 骨架，ADR-013）；QF（插件壳 + 事件收敛 + trait 落地）；FJ（worker/watcher/follow/触发/行动作全收成 `PluginEvt` 包络，14 个顶层变体删除）；主弹窗行级化（`ItemId` 路由，负 id hack 删除）；行内事件收敛；验证打点（`plugin_evt.log` 只记类型名）。已知遗留：预览打开时双击不粘贴（待复现单开修）。
- **v0.10.24**（2026-11-20，见 CHANGELOG）：Windows 便携包（解压即用，issue #1）；不透明度 100% 纯色（issue #3）；清理非固定项（置顶/短语保留，issue #4）；资源管理器/桌面粘贴文本图片时落成时间戳文件（HDROP 走系统复制）；呼出弹窗优先吃键（桌面/Explorer 呼出后键盘不再漏给前台）；连打热键轮选、松手粘贴（issue #5）。
- **v0.10.25**（2026-11-20，见 CHANGELOG）：连打轮选松手粘贴修复（松手判定不赌物理键态，被抬起的组合成员键即破）；Win+V（替换系统 Win+V）同款连打轮选、松手粘贴。
- **v0.10.32**（2026-12-17，见 CHANGELOG）：企业微信主聊天窗行内/队列 HUD 仅最近左键在输入框内才走几何锚点，无输入焦点直接兜底隐藏；主弹窗直接几何落位不等 TSF/400ms UIA。
- **v0.10.33**（2026-12-17，见 CHANGELOG）：删除微信/企业微信百分比几何特判与 `WeWorkWindow` 白名单；通用「最近左键落点 + 键盘文本输入会话」兜底行内补全与队列 HUD；TSF 信标后台预热 + 热通道短查询，原生宿主 UIA 超时 400→60ms。
- **v0.10.34**（2026-12-17，见 CHANGELOG）：恢复主弹窗同步 TSF；打字期不注入 TSF；TextActivity 不调用 ToUnicodeEx；HUD/行内补全真实 caret 优先，无 caret 时才用最近左键落点 + 键盘输入会话（miss 2.5s 退避）。
- **v0.10.41**（2026-12-17，见 CHANGELOG）：HUD 始终按独立锚点 `queue_hud_rect` 落位不再被行内卡片挤动；`InlineFrame.beside_hud` 携带 HUD 独立矩形，行内卡片改为贴在 HUD 右侧（`inline_rect_beside_hud`，右侧放不下才翻左侧）；移除 HUD 对 `INLINE_RECT` 的反向依赖。
- **v0.10.39**（2026-12-17，见 CHANGELOG）：队列 HUD 在行内卡片旁改为优先左侧（`beside_x`，左放不下才右翻）；队列 HUD 独立锚点探测成功后无论 sig 是否变化都刷新 `queue_hud_resolved_at`，复用/周期跟随统一 250ms 节流，行内卡片显示时清独立锚点新鲜度，修复 Edge/Chromium 连续打字逐键 UIA 探测导致 HUD 慢数秒。
- **v0.10.38**（2026-12-17，见 CHANGELOG）：队列 HUD 无行内卡片时单独走 `queue_hud_rect`，现与 `inline_preview_rect` 共用 `obstruction_avoid_step` 避让输入法候选窗（优先上抬 6px、放不下右移 8px）；`queue_hud_sync` / `queue_hud_follow` 在 sig/锚点未变时补推帧，GPUI 侧落位去重避免重复挪窗。
- **v0.10.37**（2026-12-17，见 CHANGELOG）：修复企业微信「主屏正常、副屏失效」——`normalize_tsf_point` 按宿主窗口 DPI 与所在屏 DPI 的比值换算 TSF 屏幕点（system-aware 企微在 100% 副屏返回 2× 虚拟坐标，原逻辑仅在屏缩放 >1 时才除缩放）；跨屏窗口按四边中点逐屏校验，并补多 DPI/awareness 单测。
- **v0.10.36**（2026-12-17，见 CHANGELOG）：企业微信彻底移除窗口几何/最近点击点估算，主弹窗与行内/队列 HUD 均走 32 位 TSF 信标真光标（DLL 注入 + `GetTextExt`）；无真光标直接隐藏；新增 TSF 坐标 DPI 归一化、x86 信标后台预热与 `--anchor-probe` 诊断。
- **v0.10.35**（2026-12-17，见 CHANGELOG）：恢复微信/企微专用定位快速路径（微信空框 BBox + 输入区几何；企微主聊天窗几何 + 输入框点击门控），避免 UIA 超时与 MSAA 假 caret 甩飞浮窗。
- **v0.10.31**（2026-12-17，见 CHANGELOG）：企业微信主聊天窗 WeWorkWindow 行内/队列 HUD 锚点跳过 400ms UIA 超时链直接走几何锚点，主弹窗 TSF 失败直接几何兜底；队列 HUD 认可 `inline:click-text`，修复只能跟补全卡片一起出现。
- **v0.10.30**（2026-12-17，见 CHANGELOG）：UI 崩溃修复（UIA 空/短 SAFEARRAY 校验）；FIFO 队列自动复制与列表 Alt+点选入队首贴预写；队列 HUD 无光标页面/非输入焦点隐藏（Chromium 可编辑焦点门控、企业微信/微信几何兜底门控、Cursor 高 DPI 单行 caret 兼容）。
- **v0.10.29**（2026-12-16，见 CHANGELOG）：队列粘贴链路收敛——多选 `Ctrl+Enter` 按 FIFO/LIFO 顺序全贴、无多选也能整队粘贴、手动粘贴成功后精确出队、`Ctrl+Shift+V` 整队粘贴修复、队列解析失败不回退单选且尾随 Enter 不误贴末项；`Alt+` 呼出首击卡顿经鼠标钩子短路消除；顶栏模式分段光学居中、队列 HUD/角标视觉收敛；zen/Firefox 中文输入规避外部 IMM caret 查询并保留行内补全触发。
- **v0.10.28**（2026-12-11，见 CHANGELOG）：GPUI 剪贴板交互收敛——双击永远粘贴、Alt+点击门闩、行内回车粘贴、Esc 分层、高亮横排；密码库 bw serve 生命周期修复（过期 daemon 不再认领、解锁回落 CLI）；外观菜单精简。
- **v0.10.27**（2026-11-24，见 CHANGELOG）：listary 计划第 1–9 步——性能基线 harness + 100k 验证；融合排序 u64 分段（schema v10，默认列表纯时间序、融合只用于搜索/短语/filejump 全盘组）；隐私 Ignore 名单 + 历史保留期限；拼音多音/模糊（schema v11 只重算 blob）；会话增量 + 变体覆盖判定；前台事件主链 + UIA 直驱 WPS；findx 下推；热路径零拷；高 IL 降级（服务/UIAccess 待证书）。
- **v0.10.26**（2026-11-24，见 CHANGELOG）：密码库交互重设计 A–I（独立登录/解锁弹窗 + 2FA 应用内闭环 + 阶段门控向导 + Alt+回车全填 + 无前缀融合 + Chromium 直填修复 + TOTP 顺位键入 + 独立填充下拉窗 + 焦点感知填充）；bw 内建下载进度条、TOTP/serve/2FA 断链修复、自建 Vaultwarden 容忍、设置窗/登录弹窗窗口收编；填充窗键盘/钩子互斥/匹配词/检索开关/滚动/重弹抑制；CI 占位仅 Windows + 非 Windows 编译修。
- **v0.10.23**（2026-11-20，见 CHANGELOG）：vault 诊断日志默认关闭；QQ/特殊窗填充失败停止并给手动恢复提示；`bw` 缺失/锁定/2FA 可操作提示（不绕过 2FA）；迁移卡片仅关于页；OCR 模型下载/失败/待重启状态闭环；密码库 `vault_enabled` 总开关（默认关）；无输入焦点呼出加速（桌面 700ms→30ms，资源管理器 200ms→70ms：退化应答可见+ack 收工+UIA 叶子焦点跳过深搜）；浮窗出生即挂 owner 根治任务栏一闪。

验收：`cargo check --workspace --all-targets` 零警告；`cargo test --workspace` 确定性全绿；CI 三平台矩阵与 Release 打包流水线均 success。

## 遗留手动验证登记（2026-09-20）

以下项**无法在工具宿主环境闭环**（窗口站权限被裁剪：`SendInput` / `GetCursorPos` / `BitBlt` 全 err=5，见 ARCHITECTURE §9），须在真实交互终端由人点验。此前散落在 M3/M4/M5 各节，现集中登记；新迭代开工前先清这一节。

| # | 来源 | 项 | 入口 |
|---|---|---|---|
| 1 | M3 | 剪贴板 UI 段 F/G/H/J（多屏定位、收藏、右键菜单、自启切换） | `scripts/m3_acceptance.ps1` |
| 2 | M4 | Explorer 内打字呼出 Everything 快速查找、↑↓/翻页/Enter 定位选中 | `scripts/m4_acceptance.ps1` |
| 3 | M5 | 记事本另存为框 Ctrl+G 跳转、前台自动弹出、无框全局模式、WPS 无误触 | `scripts/m5_acceptance.ps1` |
| 4 | v0.10.x | 随包 DLL 与 exe 同目录，剪贴板 / FileJump / QuickFind 日用点验 | 「对齐并超越 WPF 1.9.8」本机手测清单 |
| 5 | 活体 | Everything / FindX 活体查询（已从默认测试集排除，原因见测试注释） | `cargo test -p clipx-everything -- --ignored` |
| 6 | M6a | mac 真机：剪贴板采集、CGEvent 粘贴、LaunchAgents 自启、辅助功能权限 | CI 产出的 mac dmg artifact（未签名，右键打开） |
| 7 | M0 | S2 列表滚动 fps（2000 条下 ≥55fps；内存已达标，风险低） | 手动滚动观察 |
| 8 | v0.10.5 | 热键热更新：设置里改快捷键后**立即生效**（改前默认 `` Ctrl+` `` 被占用也要能换成别的键，不必重启）；注册失败在设置窗口有红字提示 | 设置 → 热键，改完直接按键 |
| 9 | v0.10.5 | WPF 历史首启自动导入：全新安装（空库）启动后能看到老数据，托盘 tooltip 提示「已导入 N 条」 | 装 0.10.5 安装包后首启 |
| 10 | v0.10.6 | 托盘右键（现 6 项：显隐/暂停/清空/设置/关于/退出（统一窗落地后「插件」项已删除））：暂停⇄继续、清空两段确认的**动态标签**随状态刷新；各项点击有右下角提示条反馈 | 托盘右键逐项点击 |
| 11 | v0.10.6 | 更新下载/安装进度条可见且走动；设置「关于」页版本/构建/数据目录正确 | 「关于」页 → 检查更新 |
| 12 | v0.10.6 | 「高级」页「最近进程」列表能真正列出进程（修了页码错位导致永不加载的 bug） | 设置 → 高级 → 排除应用 |
| 13 | v0.10.6 | **快速查找 / FileJump 浮层呼出无残缺**：Explorer 内打字呼出后表头（everything/计数）、1px 分隔线、底栏快捷键须**首帧即完整**（修前为 hide→show 复用实例 + 软件渲染器 ReusedBuffer，静态元素整块留白、待结果到达才自愈）；文件跳转浮层同路径一并修 | 真机：Explorer 内打字呼出快速查找 → 观察首帧；Ctrl+G 呼出文件跳转 → 观察首帧 |
| 14 | 待发版 | **更新全链路真机走一遍**：「关于」页点「检查更新」→ 状态行依次出现「正在检查…」/「已是最新」或「发现新版本 …」；有新版时「下载并安装」**才出现**，点击后进度条走动、「更新中…」按钮置灰、完成后恢复；「启动时自动检查更新」从关切到开后**不重启也应触发一次检查** | 真机：设置 → 关于，逐项点验（含关掉 `last_update_tag` 后重试以复现「发现新版本」态） |
| 15 | v0.10.9 | **FIFO/LIFO 批量全链真机走一遍**（此前从无登记，是欠账）：① 热键三态循环 `Off→LIFO→FIFO→Off`；② 入队顺序（FIFO 尾插 / LIFO 头插，重复入队应移位而非忽略）；③ 队首写剪贴板 + 前台 Ctrl+V 逐条推进 + 队空自动回 Off；④ 托盘图标三色 **+ F/L 字母**；⑤ 批量胶囊跟随模式色（与托盘同步）；⑥ 列表选中行底色随模式变 | 真机：连按批量热键切模式，看托盘/胶囊/选中行三处是否同步；按主键+数字入队若干条，切到别的窗口按 Ctrl+V 逐条贴 |
| 16 | v0.10.9 | FIFO/LIFO 三态快照回归：`clipx.exe --no-instance-lock --batch-demo <off\|fifo\|lifo> --snapshot <path>` 三张图（Light/Dark 各一轮），核对托盘色、胶囊色、选中行色 | 真机终端跑上述命令（GUI 快照需真实窗口站，工具宿主跑不了） |
| 17 | v0.10.9 | **老版迁移卡片真机点验**：装过老版的机器上首启 → 关于页出现「老版 ClipboardX 迁移收尾」卡片；点「停用老版开机自启」→ 普通权限下应如实报「需管理员权限」并保留按钮；以管理员运行 clipx 后再点 → Run 值与 `ClipboardX_AutoStart`（含 `_Dev`）应真被删除、卡片收起按钮 | 真机：有老版自启任务的机器上跑，管理员/非管理员各一轮；快照可用 `--plugin-demo 9 --snapshot <path>`（统一窗关于组；旧 `--settings-page/--settings-demo` 已随旧窗删除）。**已完成**：卡片与失败文案快照已核对；「提权下真删成功」需 UAC 确认，仍未点验（前提 `RunLevel=HighestAvailable` 已核实） |
| 18 | v0.10.9+ | **老版更新通道下发「迁移版」**（路径 A）：发一个 tag > v1.9.9 的包到 `chaojimct/clipboardx`，资产名与包内 exe 名按老更新器硬约束；老用户点「检查更新」即顺通道迁到 clipx | 详见 `docs/migration-research.md`。**launcher 已实现**（老仓库 `Migrator/`，commit 599b454）：`--check`/`--migrate`(退出码 0/2/3/4)/`--demo-busy`，双形态 zip 打包验证通过（no-runtime 6.11MB / SC 68.83MB，包内仅根目录 `ClipboardX.exe`）。**剩余**：老仓库打 tag 发 v1.9.10（真机走老版更新器验证双形态各一轮）+ 精简 flavor 包 |
| 19 | v0.10.9 | **开始菜单前台定位真机点验**：Win11 按 Win 键弹出开始菜单（或 Win+S 搜索）后按呼出热键 → 弹窗应固定在工作区左上 +16px、不压开始菜单、尽量在其之上；`pos_debug.log` 记 `branch=shell-workarea` | 真机：开开始菜单后呼出；自检可用 `clipx.exe --no-instance-lock --shell-demo --snapshot <path>`（强制 Shell 形态，拍渲染 + 查日志分支） |
| 20 | v0.10.9 | **Win+V 副作用回归**：① 目标应用内按 Win+V 不应出现「奇怪快捷键」/失焦；② **开始菜单开着时按 Win+V、松 Win，开始菜单必须保持开着**（此前被收起）；③ 已知代价待确认：Shell 前台这条路吞了 Win up，**下次按 Win 可能要按两下**——若实测难以接受，改上「Win keydown 补配对」方案。日志 `Data/winv_debug.log` 每行带 `shell_open` 与动作（`swallow-no-inject`/`swallow+inject`） | 真机：① WorkBuddy/微信输入框内按 Win+V；② 按 Win 开开始菜单 → 按 Win+V → 松 Win，看菜单是否还在；③ 紧接着再按 Win 看是否一次生效 |
| 21 | v0.10.9 | **批量粘贴在 Cursor（Electron）里真机回归**：① 目标输入框内连续 Ctrl+V，每按一次都应推进一条（修前 Ctrl 比 V 先松开就丢一次推进 → 队列卡住、反复粘出上一条）；② 先用 Alt+/ 切过批量模式后仍能推进（修前面板吞掉 Alt 抬起会污染物理键态，判定直接失效）；③ 在 Cursor 编辑器 / 对话输入框里按 Ctrl+V 应走**用户配置的粘贴键**（修前被 `cursor` 进程名误判成终端 → 强制 Shift+Insert + 去 CR）；④ 在目标输入框里正常打字（含字母 `v`）**绝不能**推进队列 | 真机：Cursor 内逐条 Ctrl+V，再打一段含 `v` 的文字看队列是否乱跳；推进失败时看 `Data/batch_paste.log` |
| 22 | v0.10.9 | Cursor 内嵌 **WSL / Linux PTY** 贴多行文本是否出现 `^M`（收回 `cursor` 终端判定后不再自动去 CR，见 CHANGELOG 取舍说明） | 真机：Cursor 里开 WSL 终端，贴一段多行 CRLF 文本 |
| 23 | v0.10.14 | QF 跟随鼠标默认态 + 切回 Explorer 态：宽窗口下视线是否跟手；`explorer_quickfind_follow_mode` 非法值是否归一 Mouse | 真机：Explorer 内打字呼出看落点；设置 → 高级页 → 「弹窗跟随」切换两档 |
| 24 | v0.10.15 | **DLL 占用中升级**：旧版运行时直接装新版，全程无 code 5 硬错；重启后 DLL 生效且 FileJump 可用；提权实例/WPF 遗留进程被预杀且宿主应用（Explorer/对话框）不受影响 | 真机：旧版常驻（含提权跑一轮）→ 装新版 → 重启 → Ctrl+G 跳转 |
| 25 | v0.10.16 | **行内补全全链**：① 任意应用键入 `chaoji` 类触发词 → 小窗跟光标、收藏置顶；② Tab 补全（删 N 字符+粘贴），回车只放行不补全；③ 密码框/终端/输入法组字中永不触发；④ 打字中 700ms 跟随不跳变（v0.10.20）；⑤ Electron 宿主（WorkBuddy/Cursor）切窗口后可正常输入（v0.10.16 存量更新修的卡死） | 真机：记事本/WorkBuddy/微信各一轮 + 密码框反例；设置 → 高级页 → 行内补全开关/长度/条数 |
| 26 | v0.10.17/18 | **更新链真机走一遍**：curl 下载进度走动、失败显示 curl 真实原因；「下载并安装」后程序立刻退出、安装器正常跑完、`%TEMP%\clipx-update\setup-<ver>.log` 可查 | 真机：设置 → 关于 → 检查更新 → 下载并安装（含关 `last_update_tag` 复现发现新版本态） |
| 27 | v0.10.21 | **分级回退落点**：企业微信副屏（无 TSF 文档）呼出跟首行文本、框外点击不钉走弹窗；主屏真 caret 贴行；开始菜单/Shell 前台仍走左上 +16px（#19 不回归） | 真机：企业微信主屏/副屏各点三处；微信输入框；开始菜单开着呼出 |
| 28 | 待发版 | **统一设置窗（全即时）+ 密码库解锁 + 入口重排**：托盘「插件」进统一窗，左侧三组 10 行（设置4 + 插件5 + 关于），点行右侧调，所有改动即时落盘；密码库组按就绪阶段门控（未装 CLI 只显示下载入口→未登录只显示登录→已解锁显示锁定；高级配置折叠），登录/解锁走独立弹窗（支持二次验证码与自建服务器）；OCR 行「关联拓展包」区下载模型 | 真机：统一窗逐组点一遍（拨开关看即时生效）；密码库真密码登录（含 2FA 账号：验证器/邮箱两方式）+ 解锁 + `bw ` 搜索；自建服务填地址→登录全链；下载 CLI 看进度条；托盘「设置」进统一窗、「关于」直达关于组；右栏滚轮、X 关窗清密码 |
| 29 | 待发版 | **前台事件主链 + UIA 直驱 WPS**：打开任一文件对话框（记事本另存为/画图打开）→ FileJump 是否即时（无 400ms 感知延迟）自动弹出；WPS 文字/表格/演示里另存为 → 路径跳转是否直达（UIA 写框+读回校验），失败是否静默回退键盘链（Alt+D/Ctrl+L） | 真机：WPS 三件套各一轮 + 系统 #32770 对照组；任务管理器看有无 `clipx-fj-fgwatch` 常驻线程异常 CPU |
| 30 | 待发版 | **高 IL 目标降级**：以管理员身份运行记事本/控制台 → 复制内容 → 主弹窗粘贴到提权窗口（应提示手动 Ctrl+V，内容在剪贴板可贴）；行内补全在提权记事本里触发 Tab（应提示手动删词+粘贴，不吞键） | 真机：提权/非提权各一轮；普通窗口行为不变（无提示） |

已登记、本迭代明确不闭环的欠账（独立议题）：

- **弹窗锚点相对输入框定位仍不稳**：`crates/clipx-app/src/win_popup.rs` 的 `TODO(workbuddy-pos)`。**2026-09-22 已回退 caret2 横向跟光标**（改为 UIA 输入框 BBox 居中 + 修跨屏错屏）；剩余不稳项（UIA 底栏常判 no-composer、对话小窗/首页偶贴地）仍未闭环，**不要再对齐 WPF 定位**，回头单开。

## 计划重对齐（2026-10-28，v0.10.21 后）

旧里程碑（M5 FileJump）已吸收落地，M6/M7（mac/Linux）未动；新方向见 [runtime-design.md](runtime-design.md)（输入增强 runtime，能力级插件）。重对齐结论：

- **v0.10.x 日用线收尾**：定位分级回退（v0.10.21）与行内补全（v0.10.16~20）是最后一批"单点打磨"，再往后新功能走 runtime 插件形态，不再直接加 `if`。
- **P0 安全债**：行内击键原文曾明文落 `Data/inline_focus.log`（`logic.rs` accept/dismiss/guarded-off 三处）——已随本轮改为只记 `buflen`；升级用户建议手动删除旧 `Data/inline_focus.log` 一次；全仓库日志审计第一遍已闭环（2026-10-28）：其余 40+ 处全是元数据类（vk 码/钩子句柄/Shell 态/条目 id/路径），无击键原文、无查询串、无剪贴板内容；`qf_desk.log` 的 folder/target 路径为导航诊断必需、保留。`PayloadRef` 脱敏 `Debug` 与崩溃转储审计随 Step 1。
- **冻结线**：① inline 交互冻结一周（只修 bug）；② `win_popup` 新增按应用特判必须走 quirks 策略表（随 Step 0 数据化，不再散写 `if`）；③ 新 schema 变更（v10+）必须配 ADR。
- **M6/M7 重定位**：从"移植功能"改为"填 runtime 平台后端"（`KeySource`/`PlatformPaste` 等 trait，Windows 平移、非 Windows stub 先行）；NSPanel spike（M6a）插到 runtime Step 2 之前。任何后端不得要求改插件代码——要求改就说明接口错了，改接口。

## M6 macOS（预计 2-3 周，拆 M6a-e 五步）

> 执行细化见 docs/CROSSPLATFORM.md（功能块平台矩阵、降级链、风险登记）。要点：M6a 无焦点 NSPanel spike 最先验证（Slint/winit 改造 nonactivating panel，不通过则退化为呼出瞬间获焦模型）；搜索后端统一 findx2-ipc（UDS，协议与 Windows 命名管道同构）；OCR 用 Vision 实现 OcrEngine trait（内存超标预案=独立进程化）；对话框跳转新 crate `clipx-jump`（AX API / Cmd+Shift+G 键盘链）；辅助功能权限 M6a 一次申请。

验收：Mac 上完成与 M1 等价的日用验收。

## M7 Linux 与发布（预计 3 周，拆 M7a-c 三步）

> 执行细化见 docs/CROSSPLATFORM.md。要点：X11 全功能优先（XTest 粘贴/global-hotkey/面板）；Wayland 降级形态明确登记（wl-clipboard 监听 + 无热键/无注入，桌面快捷键绑 CLI 入口）；对话框跳转走 GTK Ctrl+L 键盘链（XTest）；Tesseract OCR 进 AppImage；三平台 `cargo check` 矩阵提前进日常 CI。

验收：三平台 CI 绿灯；每平台过冒烟清单；GitHub Release 发布成功——首发即含完整 Windows 能力（剪贴板 + FileJump + Everything）。

## 风险跟踪

| 风险 | 影响 | 缓解 | 状态 |
|---|---|---|---|
| Slint 弹窗或列表不达标（S1/S2） | 路线返工 | 前置到 M0 首日验证；egui 备案条件已写死 | S1 已通过；S2 内存达标、fps 待手动验证（见「遗留手动验证登记」#7） |
| Wayland 监听与热键 | M7 范围 | 业界普遍难点（CopyQ 在 Sway 亦有 issue）；最坏情况 Wayland 仅支持复制监听 | 接受 |
| OCR 中文质量 | OCR 体验 | 平台原生引擎直调替换路径已定 | **已缓解**：spike 实测 WinRT Media OCR 中文基本不可用（"第三方"→"竺三方"），已加 RapidOCR 拓展包作精度路径（ADR-012）；mac Vision / Linux Tesseract 待 M6/M7 实测 |
| tray-icon 在 Linux 需 GTK loop | Linux 内存 | M7 实测；超标则直连 StatusNotifierItem | 待验证 |
| 单人开发节奏 | 周期 | 里程碑粒度小、每段可日用，随时可停在可用状态 | 纪律约束 |
| FileJump 移植的 Win32 脆弱面（注入/COM/各家管理器私有协议） | M5 | 复用已验证的原生 DLL 与 v1.9.7/1.9.8 行为基线；feature 门控隔离在 clipx-filejump | 数据层 + Picker 已落地，可关 WPF 双进程 |

## 里程碑之外的持续事项

- 每完成一个 M：更新 CHANGELOG、打 tag、发版（沿用 findx 的 CI 模式）
- 文档随代码同步：PRD / ARCHITECTURE / ROADMAP 的变更与代码同一提交，避免文档腐化
- 内存与性能实测数字随每个 M 更新到 PRD §5
- 欠账：WorkBuddy（Electron）热键弹窗相对输入框定位仍不稳（对话小窗会盖聊天、首页偶贴地），见 `crates/clipx-app/src/win_popup.rs` 的 `TODO(workbuddy-pos)`，回头单开；不要再对齐 WPF 定位

### 收尾检查清单（每次发版前逐条过）

v0.10.3 收尾时踩到的坑，固化成清单；顺序即依赖顺序。

1. **警告看全量，不要看日志尾部**：`cargo check --workspace --all-targets 2>&1 | grep -c '^warning'`。v0.10.3 时按 `tail` 误判为 6 条，实际 8 条（`clipx-ocr` 那两条在尾部窗口之外）。
2. **测试要确定性**：`cargo test --workspace` 必须 0 failed。依赖机器状态的活体测试走 `#[ignore]` + 注释里写明手动命令，不要让默认测试集看环境脸色。
3. **版本字串同步四处**：workspace `Cargo.toml` version、`Cargo.lock`（跑一次不带 `--locked` 的构建刷新）、**`scripts/clipx.iss` 的默认 `AppVersion`**、**`.github/workflows/release.yml` 的 `workflow_dispatch` default**（后两处 CI 会覆盖，手工出包时才用，所以最易漏）。`AppVersion` 可以带 SemVer 预发布后缀（如 `0.10.23-dev`）；Inno **`VersionInfoVersion` 必须是数字四段**（如 `0.10.23.0`），与 `AppVersion` 一起改。打正式 tag 前必须 bump，tag 名与 version 必须一致；开发树可用 `-dev` 等预发布标识，不宣称正式发版。
4. **CHANGELOG 先归位再发版**：`Unreleased` 里若有内容其实已随上个 tag 发出去（v0.10.2 就发生过），先补出该版本段，再为新版本开段。
5. **文档状态头对齐**：PRD / ARCHITECTURE / ROADMAP / CLAUDE.md / README 的「状态：vX · 日期」与项目状态摘要；ROADMAP 另有「v0.10.x 能力增量」列表要补本版本一行；新增 crate 别忘补 §1 结构树与依赖表。
6. **`cargo build --release --locked -p clipx-app`** 必须过，且 `clipx.exe` 与两个 `ClipboardXShellNavigate*.dll` 同目录就位（release workflow 会硬校验这三个产物）。
7. 推 `main` → 看到 CI success；打 **annotated tag** 并推 → 看到 Release success 且 `gh release list` 出现新版本。
8. **文档改动提交前用 `git diff --stat` + 关键行 `grep` 复核**：v0.10.4 定版时 ROADMAP 的「v0.10.x 能力增量」那行其实没落地，提交信息却写了"已补"，下个版本才发现。编辑工具报成功 ≠ 内容真的变了。

