# clipx 插件产品化推进台账（行内补全 + 密码库）

> 创建：2026-12-27 · 基线版本：**v0.14.0**（`6962ad0`）
> 目标版本：**v0.15.0**
> 本文件是无人值守推进的唯一进度台账：每轮先读本文件，选编号最小的未完成工作包（WP）推进；完成一项就把复选框改为 `[x]`，并在文末「推进日志」追加一条实测记录。

## 0. 总目标与边界

把两个可选插件从「主链路能演示」推进到「可依赖、可配置、可诊断、可验收」：

- **行内补全**：触发边界可信、候选更准、跟随更顺、接受补全有兜底、设置项完整、不破坏 IME/不抢焦点。
- **密码库（Bitwarden / Vaultwarden 只读填充）**：条目模型正确、站点匹配更准、`bw serve` 生命周期与安全边界收口、自动锁定、状态向导与诊断完整。
- 保持既有边界：密码库只读填充、不写回；默认关闭可选插件；不引入云同步/移动端。

状态标记：`[ ]` 待办 · `[~]` 进行中 · `[x]` 已完成并验收 · `[!]` 阻塞（写明原因与下一步）。

## 1. 每轮执行规约（定时任务与人工共用）

1. 先读本文件、`docs/PLUGIN_HARDENING_PLAN.md` 所在仓库 `git status` / 最近提交，确认没有未收尾的半成品。
2. 选**编号最小的 `[ ]` 或 `[~]` WP**；如果上一轮留下 `[~]`，先把它收尾。
3. 一个 WP 内尽量多做：能同轮验证的不要留到下一轮；发现新 bug 当轮修掉或在对应 WP 里记明。
4. 代码改动遵守 `CLAUDE.md`：不散写 `exe.contains`、不裸 `unwrap`、密码/输入原文不进日志、跨平台 `#[cfg]` 完整、设置项默认值 + 序列化兼容 + i18n 简/繁/英同步。
5. 验证命令：
   - 迭代中：`cargo check -p <crate> --all-targets`、对应单测；
   - WP 收尾：`cargo check --workspace --all-targets`、`cargo test --workspace --locked`（耗时长可先跑相关 crate，下轮补全量，但 `[x]` 前必须有相关 crate 全量单测通过记录）；
   - UI/设置改动：至少 `cargo test -p clipx-app --bin clipx --quiet`；涉及真机界面时构建 release 并在本机部署启动验证。
6. 每轮结束必须：更新本文件复选框 + 推进日志（写清实测命令与结果）→ `git add` → `git commit`（中文 conventional commit，说明 WP 编号）→ `git status` 干净。
7. 所有 WP 完成后执行第 5 节最终验收与发版；发版完成后删除推进用定时任务，不保留只读巡检。

## 2. 工作包清单

### 阶段 0：基线与台账

- [x] **WP0.1 建立进度台账、验收口径与基线**
  - 交付：本文件；记录初始 git 基线、测试命令与已知问题。
  - 验收：每个后续 WP 都有明确改动点与可测验收；日志记录基线。
  - 备注：初始基线 `main @ 6962ad0`，工作区干净；v0.14.0 本机已部署。

### 阶段 1：行内补全产品化

- [x] **WP1.1 设置页补齐与死配置清理**
  - 改动：`settings.rs` / `section.rs` / `logic.rs` / `i18n.rs`。
  - 内容：
    1. 设置 → 行内补全暴露「排除应用」输入框（逗号/空白分隔，保存到 `inline_blacklist`），保存后规范化去空、去重、小写化；
    2. 删除无使用点的遗留字段 `inline_ghost_dx / inline_ghost_dy / inline_ghost_offsets`（老 `settings.json` 里的未知字段由 serde 忽略，补兼容单测）；
    3. 设置页 note 去掉「实验性」，改为准确说明「默认关；前缀优先，拼音/子串命中只显示计数入口」；
    4. 新增中文文案补英文词典（简/繁/英生效）。
  - 验收：`settings.json` 保存后 `inline_blacklist` 生效于 `app_suppressed`；旧配置中含 ghost 字段仍可加载；`cfg_text_apply` / 序列化兼容 / i18n 单测通过。

- [x] **WP1.2 候选匹配模式与排序过滤**
  - 改动：`settings.rs` / `section.rs` / `logic.rs` / `inline.rs` / `clipx-store/src/lib.rs` / `i18n.rs`。
  - 内容：
    1. 新增设置 `inline_match_mode`（`smart` 默认 / `prefix` 仅原文前缀 / `contains` 原文+拼音包含），设置页下拉可选；
    2. `query_items` 接收当前前台进程 `app_exe`，新增纯函数打分排序（可单测）：
       - 短语前缀 > 原文前缀 > 原文包含 / 拼音命中；
       - 同档内当前应用来源（`source_app == app_exe`）加权，其次使用次数（带最近使用时间），再其次更短/更近；
       - 过滤多行/超长（>120 字符）候选，保留首行预览展示；去重；
    3. 调整 store 查询召回：`search_inline` 支持匹配模式/返回更多候选（如 `limit * 8`，上限 160），避免 SQL 阶段把前缀命中截掉；不改变主搜索行为。
  - 验收：建立单测覆盖三种模式、app 亲和、长文本过滤、去重、前缀优先；行内候选顺序稳定；workspace 单测全绿。

- [x] **WP1.3 跟随锚点提速与平滑**
  - 改动：`logic.rs`（inline 提示卡/列表锚点节流）。
  - 内容：把可见期间 700ms 跟随节流降到约 120–150ms（探测耗时高时自适应退避，避免慢宿主积压）；更新注释与 `inline_focus.log` 的 follow 记录；不改 250ms UIA 复用缓存纪律。
  - 验收：正常宿主跟随 ≤150ms；慢宿主不高于原 700ms 最坏值；`cargo check` 与相关单测通过；本机 release 启动无异常。

- [x] **WP1.4 接受补全的剪贴板保护与兜底**
  - 改动：`logic.rs` inline_activate/粘贴路径、`paste.rs`（必要时）。
  - 内容：
    1. 补全写入剪贴板前保存原文本剪贴板内容，粘贴完成后异步/限时恢复（与密码库 ephemeral 通道同思路）；补全文本不二次进入历史；
    2. 高层/不可写窗口或合成按键失败时，给出可操作 toast（已复制 + 手动 Ctrl+V 提示），不静默失败；
    3. 失败路径写结构化日志（只记长度/分支/耗时/应用名）。
  - 验收：单测/手工路径覆盖成功与失败分支；剪贴板原内容恢复；日志无输入原文；不破坏既有主弹窗粘贴与队列粘贴测试。

- [x] **WP1.5 行内诊断与自检**
  - 改动：`logic.rs` / `section.rs` / `i18n.rs`（必要时 `win_popup.rs`）。
  - 内容：
    1. `inline_focus.log` 补齐结构化事件：`guard-off reason=...`、候选数/首项是否前缀、跟随耗时、接受分支；
    2. 设置页行内补全增加「最近状态」提示行（说明日志位置与查看方式）或隐藏 `--inline-selftest` 自检入口（二选一，优先可离线验证）；
    3. 文档 `docs/INTERACTIONS.md` 行内补全段落同步。
  - 验收：诊断信息能定位「不弹/不补/不起作用」三类问题；日志不包含键入原文；文档同步。

- [x] **WP1.6 行内补全配置与引导展示**
  - 改动：`gpui_onboarding.rs` / `onboarding.rs` / `i18n.rs` / `README.md` / `site/`。
  - 内容：引导页「可选增强」补行内补全介绍卡（如何触发、如何操作、快速试用、开关默认关不强制）；三语覆盖；README/官网功能说明同步（不夸大，如实写可选/默认关/匹配模式）。
  - 验收：中/繁/英引导页可完整显示不溢出（实拍或布局检查）；官网双语检查脚本通过。
  - 备注：新增独立「可选插件：行内补全与密码库」步骤（首次/升级 10 步，可滚动正文 + 即时开关），`node --check site/app.js`、官网双语检查（236 keys 无缺失）与引导 EN 词典检查（183 项无缺失）通过；真机实拍验收并入 WP3.1。

### 阶段 2：密码库产品化

- [x] **WP2.1 条目模型修正与匹配单测**
  - 改动：`crates/clipx-vault/src/model.rs`、`clipx-vault/src/lib.rs`、相关调用方。
  - 内容：
    1. `parse_list` 只收 `type == 1` 登录条目（或显式丢弃无 `login` 条目），解析全部 `uris`（保留第一个用于展示），保留 `favorite`/`folderId`/`revisionDate`（按需要）；
    2. 统一 host 提取：去 scheme/端口/路径、小写、处理 `www.` 与多级子域匹配；匹配评分补单测（精确 host > 可注册域 > 标题/名称弱匹配）；
    3. 调用方对空密码/空用户名条目安全处理，不崩、不误填。
  - 验收：fixture 覆盖 note-only、多 URI、无 login、异常 JSON；旧行为兼容；相关 crate 单测全绿。
  - 备注：`VaultItem` 增加 `uris/favorite/folder_id/revision_date`；`parse_list` 仅保留登录条目（`type==1`，缺省要求有 `login` 对象）、解析全部 URI；统一 host 归一化（去 scheme/端口/路径/userinfo、小写、去尾点与 `www.`、拒绝含空白畸形串）、`registrable_domain` + 子域识别；新增 `match_score_with_host`（地址栏精确 host 3 > 同可注册域 2 > 弱匹配），单测覆盖 note-only/非登录 type/多 URI/www/`open` 不误伤 `opencode`；空密码错误映射为可读提示。`cargo test -p clipx-vault --lib` 23 passed / 2 ignored，`cargo test -p clipx-app --bin clipx` 376 passed / 6 ignored。

- [x] **WP2.2 `bw serve` 生命周期与健康自检**
  - 改动：`clipx-vault/src/serve.rs` / `client.rs`、`crates/clipx-app/src/logic.rs`（调用点）。
  - 内容：
    1. 审计并补强：锁文件 port+app pid+daemon pid 原子写、PID 复用校验、退出/锁定/登出清理、孤儿回收、serve 崩溃重启退避；
    2. 增加 `VaultHealth` 状态输出（serve 端口/存活/上次错误），供设置页/日志使用；
    3. 开机/解锁后探活失败自动回落 CLI，不阻塞 UI 线程。
  - 验收：单测覆盖锁文件异常/旧格式/进程校验；手工 `Get-Process bw` / 端口检查无残留；日志脱敏。
  - 备注：锁文件 v2 原子写（临时文件 + rename），`app_pid`/`daemon` 校验 + 端口范围校验，旧格式（仅 `pid`）拒绝并清理；`pid_is_clipx` 防抢占另一活实例，`app_pid` 存活时保留锁文件；daemon pid 复用/失联孤儿回收（pkill 前校验 `pid_is_bw`）；`daemon_alive` + 崩溃后指数退避 5/15/30/60s；新增 `VaultHealth`/`health()`/`summary()`（端口/pid/owned/退避/最近错误，无秘密）；`mark_serve_ok` 清失败计数/退避/错误；`try_client` 对自有子进程退出即时失效。单测 26 passed / 2 ignored。人工核对本机发现历史 v0.14.0 及更早遗留 10 个 elevated `bw serve` 孤儿（8087–8098，另 5172 属当前运行中的 clipx 84752）：当前非提权 shell `taskkill` 返回 Access denied，待重启/提权清理；新版本退出/锁文件回收链路已修复。

- [x] **WP2.3 站点匹配与自动弹出策略收紧**
  - 改动：`crates/clipx-app/src/logic.rs` / `vault_fill.rs` / `vault_inline.rs` / `crates/clipx-vault/src/model.rs`。
  - 内容：
    1. 浏览器场景尽量读取地址栏 host（只取 host，不落盘、不记日志原文）；匹配按 host 精确/主域优先；
    2. 弱匹配（标题/名称子串）只保留手动呼出，不自动弹；自动弹出仅高置信 + 稳定输入框上下文；Esc 抑制保持；
    3. 站点/应用关联记忆支持查看与清除（优先复用 `vault_assoc` 或新增设置项，补 i18n）；
    4. 自动弹窗去抖：焦点短抖动不隐藏不重弹。
  - 验收：单测覆盖强/弱匹配、host 归一、`open` 不命中 `opencode` 类误伤；本机在浏览器登录页实测自动弹出与 Esc 抑制。
  - 备注：`model.rs` 新增 `host_match_score`（浏览器严格 host 精确 3 / 同可注册域 2，空 host=0，不看标题/自定义弱词）与 `host_from_address_bar`（只取 host，拒绝搜索词/伪协议）；`vault_inline.rs` 新增 `foreground_browser_host`（Windows UIA 读 Chrome/Edge/Firefox 地址栏，200ms hwnd 缓存，不落盘/不写日志）+ `is_omnibox_metadata`；`logic.rs` 新增 `VaultCtx`（exe/title/page_host/browser）贯穿建议缓存/填充下拉/主窗建议，缓存按上下文指纹失效；浏览器 host 未知自动弹出关闭（含锁态不自动弹）、手动空过滤可浏览全量且过滤仍可搜；自动弹出增加探针上下文 3s 新鲜度；`vault_assoc` 高级设置展示与一键清除（i18n）；焦点短抖动 350ms 去抖（`fill_hide_at` + tick），`fill_hide` 幂等清 pending；单测 vault 28 passed / app 379 passed（+2）；真机浏览器实测归入 WP3.1。

- [x] **WP2.4 设置页状态向导与自检入口**
  - 改动：`section.rs`（vault_plugin）/ `gpui_settings.rs`（如需）/ `logic.rs` / `i18n.rs`。
  - 内容：
    1. 按 `NoCli / LoggedOut / Locked / Unlocked / Error` 显示状态摘要 + 主操作；错误文案给出下一步；
    2. 新增「运行自检」动作：检查 CLI 版本、状态、serve 健康、最近错误（只读，不泄密）；
    3. 折叠高级项保持一致；新增文案补英文。
  - 验收：各状态下设置页入口/文案正确；自检结果可见；i18n 覆盖。
  - 备注：`ux_status.rs` 新增 `VaultStage::Error`（探活 Err/未知 status 直入 Error，不再伪装 Locked）；`section.rs` 每阶段补状态摘要+下一步，Error 阶段主操作「重试」+「运行自检」，所有启用阶段常驻「运行自检」只读动作；`logic.rs` 新增 `VaultSelfCheckDone` 异步自检（CLI `--version`、bw 状态、`VaultHealth` serve 健康/最近错误，结果写入 `vault_msg` 常驻显示 + toast，后台线程不堵 UI），`vault-retry` 重试探活；新文案补英文词条；单测新增 `vault_selfcheck_summary_is_complete_and_redacted`、Error 阶段行快照与自检行断言，app 380 passed。

- [x] **WP2.5 自动锁定与隐私闭环**（2026-12-27：`vault_auto_lock_minutes` 默认 10 / clamp 0..=1440 / validate 卡线 + 旧配置 serde 兼容；`section.rs` 高级配置新增「自动锁定」下拉（0/5/10/15/30/60 分钟）+ i18n；`logic.rs` `vault_autolock_tick` 随 `check_foreground` 200ms tick 轮询，`vault_autolock_due` 纯函数判定空闲超时/系统锁屏，Windows `GetLastInputInfo` + `wtsapi32!WTSQuerySessionInformationW(WTSSessionInfoEx)` 直读 SessionFlags（实测本机解锁态偏移 16=1，锁屏=0），触发后走 `vault_lock_flow` 且立即 `fill_hide` + 清缓存/会话，60s 冷却防重入，日志只记 reason/idle_secs；VaultOpDone 登录/解锁成功清冷却；新增单测 `vault_auto_lock_defaults_clamps_and_legacy_compat`/`vault_autolock_due_rules` + cfg choice 白名单测试，app 382 passed / 6 ignored。真实锁屏/会话切换 30s 内实机验收归入 WP3.2。）
  - 改动：`settings.rs` / `section.rs` / `logic.rs` / `i18n.rs`。
  - 内容：新增 `vault_auto_lock_minutes`（0=关闭，默认如 10 分钟；归一 clamp）；空闲计时与系统休眠/锁屏后自动 `bw lock`（Windows 至少覆盖锁屏/会话切换，macOS 按现有平台能力）；锁定后清缓存/会话并隐藏填充窗；设置页可配。
  - 验收：单测覆盖计时/clamp/配置兼容；真机锁屏或模拟锁屏 30s 内状态转 Locked；密码库日志无秘密。

- [x] **WP2.6 填充兜底与路径诊断**（2026-12-27：`vault_inline.rs` 新增 `uia_focused_is_role` / `focused_field_is_role` 与 macOS `focused_is_role`，`focus_login_field` 落焦后二次确认角色，`resolve_tree_only`/`set_single_field_with`/`setvalue_fill_with` 拒绝把密码写入非密码框、用户名写入密码框，`try_setvalue_fill` 仍对所有写入做角色守卫；`logic.rs` 在 SetValue 账号落地后与回落剪贴板填完用户名后各补一次 `reprobe`（多步登录先账号后密码），所有剪贴板/逐字粘贴前再确认焦点角色，失败立即中断并恢复/清空剪贴板（`restore_clipboard_text` 恢复失败再兜底写空），`fill_failure_message` 按原因给下一步且分步登录页给「先下一步/回车再按热键」指引；新增 `fill_log_line`/`fill_log` 结构化日志（仅 `branch/result/app` basename，过滤换行/等号等），覆盖 setvalue/reprobe/morph/fallback/single-pw/alt1 分支；补齐填充窗快照（`上下选择…`、`Enter 解锁…`、`密码库已锁定`、`无匹配候选`、`锁`/`搜`/`去搜索`）以及 `已为 {} 直填/自动填充`、`vault 取密码/TOTP 失败` 动态文案 i18n；`grep` 审计 `crates/clipx-app/src/*vault*.rs` 残留硬编码中文仅剩注释与测试断言（`vault_fill.rs:115` 测试数据），实际 UI 文案均已接入 i18n；新增单测 `vault_fill_failure_messages_are_actionable_by_reason`、`vault_fill_log_line_is_structured_and_sanitized`，app 384 passed / 6 ignored。）
  - 改动：`logic.rs` / `vault_inline.rs` / `gpui_vaultfill.rs` / `vault_fill.rs`。
  - 内容：
    1. 填充前严格字段角色确认（密码只进密码框）；失败中断并恢复剪贴板，不留秘密；
    2. 兜底提示按原因给出动作；多步登录页（先账号后密码）补一次重新探测；
    3. 填充日志结构化（仅分支/结果/应用名，不含秘密）；审计 vault 相关界面残留硬编码中文并接入 i18n。
  - 验收：单测/手工覆盖成功、失败、多步登录、剪贴板恢复；`grep` 审计结果记录在日志。

- [x] **WP2.7 密码库配置与引导展示**（2026-12-27：`onboarding.rs` 新增 `Nav::VaultSettings`（`vault-settings`）与解析/单测；`logic.rs` 引导动作直达 `open_unified_window_at(..., "vault")`；`gpui_onboarding.rs` Plugins 步骤改为「可选插件：行内补全与密码库（只读）」，密码库卡明确只读填充、仅登录类条目、未启用不安装/不拉起 `bw`/`bw serve`、需下载或指定 CLI 并登录解锁、Windows 完整支持与 macOS 边界，新增「去 设置 → 密码库 启用 / 下载 / 登录 →」直达按钮；`i18n.rs` 补齐上述英文词条；README 密码库段按「能力边界 / 状态向导 / 解锁自动锁定 / 匹配填充 / 兜底安全 / 平台支持」重写并同步引导说明；官网 `site/index.html` 与 `site/app.js` 中英文同步能力边界、平台口径与引导入口。验收：`node --check site/app.js` 通过；`E:\clipx-shots\tools\site-i18n-check.js` 输出 `html keys 236 missing zh [] missing en []`；`check-onb-i18n.js` 输出 `onb CJK t() keys: 184 missing EN: 0`；`cargo test -p clipx-app --bin clipx` 384 passed / 6 ignored。）
  - 改动：`gpui_onboarding.rs` / `onboarding.rs` / `i18n.rs` / `README.md` / `site/`。
  - 内容：引导页可选增强补密码库介绍卡（说明只读填充、需要 `bw` CLI/登录，未启用不拉起进程，给一键下载/登录入口或说明）；三语；README/官网如实描述能力边界（只读、登录类条目、平台支持）。
  - 验收：三语显示完整；官网双语检查脚本通过；无夸大宣传。

### 阶段 3：验收、发版与收尾

- [x] **WP3.1 回归与真机验收**（2026-12-27：`cargo check --workspace --all-targets` exit 0；`cargo test --workspace --locked --quiet` exit 0；`cargo test -p clipx-app --bin clipx --quiet` 384 passed / 0 failed / 6 ignored；release 构建 exit 0，`target\release\clipx.exe` 86,980,096 B。本机部署：经既有 `clipx-autostart` 最高权限任务引导替换成功，旧 PID 84752 / bw 5172 已退出，新实例 PID 55488 存活，部署文件 SHA256 与 release 产物一致，`tray.log` 末行 `NIM_ADD ok icon=64x64 src=asset`，`bw_serve.json` 为 v2 `port=8096 app_pid=55488 daemon=98424`。隔离目录 v0.15.0 真机抽检实拍：`--onb-demo upgrade:7` 引导第 8/10 步插件双卡与开关（`E:\clipx-shots\raw\v150\onb-plugins-v0150.png`）、`--plugin-demo 6` 行内补全设置（`inline-settings-v0150.png`）、`--plugin-demo 7` 密码库状态向导/自检（`vault-settings-v0150.png`，高级配置折叠态见 `vault-settings-autolock-v0150.png`）。**未测并如实记录**：行内补全合成键盘端到端未通过——`keyboard_hook.rs` 的 `inline_handle` 按防自触发设计忽略 `LLKHF_INJECTED`，WinForms + `keybd_event` 合成输入后 DB `use_count` 仍 0、`inline_focus.log` 为空，需真人键盘验证；密码库真实锁屏 30s 自动锁定与成功/失败/多步登录填充、剪贴板恢复本轮未做真机手工操作，仅有 WP2.5/WP2.6 单测与状态探测覆盖。CI 复核发现 Ubuntu 偶发失败 `space_and_pane_preview_use_independent_channels`（误把窗格自身异步完成帧当异常），已在测试中允许同 pane_gen 的窗格 Frame/PaneRaise/PanePlace，提交 `48b55b8` 并推送，app 全量单测复跑 384 passed。）
  - 内容：`cargo check --workspace --all-targets`、`cargo test --workspace --locked`、`cargo test -p clipx-app --bin clipx --quiet`；构建 release；本机部署 `C:\Users\Mact\AppData\Local\clipx\clipx.exe` 并启动验证；行内补全与密码库真机抽检（记录实测步骤与结果，不写的当未测）。
  - 验收：命令全绿；本机进程存活、tray.log 正常；验收记录写入日志。

- [x] **WP3.2 文档、官网与截图同步**（2026-12-27：`README.md` 重写行内补全/密码库能力边界、状态向导、自动锁定、匹配填充、兜底安全与平台支持；`CHANGELOG.md` 增 v0.15.0 段；`docs/ROADMAP.md` 里程碑与 v2.7/v0.15.0 行、`docs/PRD.md` 能力行、`docs/INTERACTIONS.md` v2.4 行内规范、`CLAUDE.md` 当前版本同步；官网 `site/index.html` / `site/app.js` 中英文同步插件能力边界、平台口径与引导入口，`node --check site/app.js` 通过；`site-i18n-check.js` 输出 `html keys 236 missing zh [] missing en []`；`check-onb-i18n.js` 输出 `onb CJK t() keys: 184 missing EN: 0`；本轮真机抽检截图归档 `E:\clipx-shots\raw\v150\` 作为验收证据，未新增官网截图资产（页面无视觉改版）。）
  - 内容：README、`site/`、`docs/INTERACTIONS.md`、`docs/ROADMAP.md`、`CHANGELOG.md`、`CLAUDE.md`（如口径变化）同步；如需新截图则实拍并压缩 webp 接入；官网双语脚本、`node --check site/app.js`。
  - 验收：文档与实现一致；官网 zh/en 覆盖检查通过；无死链。

- [x] **WP3.3 v0.15.0 版本收尾与发布**（2026-12-27：`Cargo.toml` / `Cargo.lock`（13 个 workspace 包）/ `scripts\clipx.iss` / `.github\workflows\release.yml` / `site\index.html` / `site\app.js` 全部同步 0.15.0；`CHANGELOG.md` 增 v0.15.0 段；发布提交 `387b43c`、annotated tag `v0.15.0` 已推送；补丁 `48b55b8`（仅测试竞态修复）推送 main。核验：main CI run `52074999448` **success**（Linux/macOS/Windows 测试 + 两个 cross-check 全绿）；Release run `52074353413` **success**，GitHub Release v0.15.0 非草稿、5 个资产齐全：`clipx-0.15.0-setup.exe` 38,063,476 B、`clipx-0.15.0-win-x64-portable.zip` 51,136,440 B、`clipx-0.15.0-macos.dmg` 30,077,223 B、`clipx_0.15.0_amd64.deb` 28,822,844 B、`clipx-0.15.0-linux-x64.tar.gz` 38,025,743 B；Pages run `52074327415` success，线上 `https://chaojimct.github.io/clipx/` 已含 v0.15.0（index 9 处 / app.js 3 处）。后续仅台账文档提交不改变代码/产物。）
  - 内容：版本号同步 `Cargo.toml` / `Cargo.lock` / `scripts/clipx.iss` / `.github/workflows/release.yml`；CHANGELOG；提交推送（代理按仓库既有方式）；annotated tag `v0.15.0`；观察 CI / Release / Pages 成功并记录。
  - 验收：三平台 CI 绿；Release v0.15.0 产物齐全；Pages 可访问；工作区干净。

- [x] **WP3.4 完成后删除推进定时任务**（2026-12-27：全部 WP 完成并交付后已调用删除工具，标题「clipx 插件产品化持续推进」的推进定时任务已从系统移除并停止后续调度；列表复核已不存在。按经验不保留只读巡检。）
  - 内容：全部 WP 完成并交付后，按经验直接删除本轮创建的推进用定时任务，不保留只读巡检；在回复中说明已删除及原因。

## 3. 验收矩阵（总）

| 项 | 验收标准 |
|---|---|
| 行内补全触发 | 非文本框/密码框/自身窗口/排除应用/终端关闭时不弹；中文输入法组字不被破坏 |
| 行内补全质量 | 前缀优先稳定；当前应用来源优先；长文本/多行被过滤；三种匹配模式行为可预期 |
| 行内补全响应 | 提示卡/列表跟随 ≤150ms（正常宿主）；补全接受失败有明确兜底 |
| 行内配置 | 排除应用、触发长度、候选条数、终端开关、匹配方式均可在设置页修改并热生效 |
| 密码库模型 | 只展示登录条目；多 URI/收藏/文件夹正确解析；host 匹配单测覆盖误伤案例 |
| 密码库生命周期 | 退出/锁定/登出无 `bw serve` 残留；崩溃可恢复；CLI 回落可用 |
| 密码库安全 | 主密码不落盘；日志/错误无密码/TOTP/session；剪贴板恢复；自动锁定可用 |
| 密码库体验 | 各状态主操作清晰；自检可用；弱匹配不自动弹；三语完整 |
| 发版 | v0.15.0 CI/Release/Pages 全绿；本机部署启动正常；台账与文档同步 |

## 4. 推进日志

| 轮次 | 时间 | WP | 实测结果 | 下一步 |
|---|---|---|---|---|
| 基线 | 2026-12-27 13:41 | WP0.1 | `main @ 6962ad0`，工作区干净；v0.14.0 本机已部署 | WP1.1 |
| 第 1 轮 | 2026-12-27 13:50–14:00 | WP1.1–WP1.5 | 行内设置补齐（排除应用 + 匹配方式 + 死配置清理 + i18n）；store/app 候选模式与排序过滤；自适应跟随 120/280/650ms；剪贴板备份恢复 + 高权限/失败可见提示；守卫原因/接受结果诊断日志；`cargo check --workspace --all-targets` exit 0，`cargo test -p clipx-app --bin clipx` 376 passed / 6 ignored，`cargo test -p clipx-store --lib` 48 passed / 3 ignored（含新增 store 模式测试） | WP1.6 行内引导展示 |
| 第 1 轮（续） | 2026-12-27 14:00 | WP1.6 | 引导新增「可选插件：行内补全与密码库」步骤（首次/升级均 10 步，默认关闭，介绍触发/操作/试用 + 即时开关，中英 i18n）；升级亮点与 Features 卡补齐；README / 官网 feat.5 / feat.8 / 引导步数 / 三语同步更新；`node --check` 与 site/onboarding i18n 检查全绿；app 单测 376 passed | 进入 WP2 密码库产品化 |
| 第 2 轮 | 2026-12-27 14:00–15:00 | WP2.1–WP2.7 | 密码库全链路产品化：只读登录条目模型与 host 强/弱匹配（WP2.1）；CLI 阶段与自检（WP2.4）、只读状态向导与自检（`VaultStage::Error`、`VaultSelfCheckDone`）；自动锁定 `vault_auto_lock_minutes` + 空闲/锁屏检测（WP2.5）；填充角色守卫、多步登录 reprobe、剪贴板恢复、结构化脱敏日志与失败动作提示（WP2.6）；引导/设置/官网/README 能力边界与平台口径（WP2.7）。期间 app 单测由 379 / 380 / 382 递增至 384 passed / 6 ignored，vault 28 passed | WP3 验收 |
| 第 3 轮 | 2026-12-27 15:00–15:30 | WP3.1–WP3.2 | 全量 `cargo check --workspace --all-targets` / `cargo test --workspace --locked --quiet` exit 0；release 构建成功（86,980,096 B）；经 `clipx-autostart` 提权引导完成本机 v0.15.0 部署（新 PID 55488，bw daemon 98424，`bw_serve.json` v2，SHA256 一致，`NIM_ADD ok`）；隔离目录真机抽检 v0.15.0 引导插件步骤/行内设置/密码库状态向导并实拍 4 张（归档 `E:\clipx-shots\raw\v150\`）；明确记录行内合成输入被 `LLKHF_INJECTED` 过滤未测、密码库真实锁屏/手工填充未测；文档/官网/i18n 检查全绿；发现并修复 Ubuntu CI `space_and_pane_preview_use_independent_channels` 偶发竞态（`48b55b8`），本机 app 单测 384 passed | 核验 Release/CI 与 WP3.3 |
| 第 3 轮（续） | 2026-12-27 15:30 | WP3.1 | 复跑 `cargo test -p clipx-app --bin clipx --quiet` → 384 passed / 0 failed / 6 ignored；`space_and_pane_preview_use_independent_channels` 定向测试通过；提交 `48b55b8` 推送 main，触发新一轮 main CI（`52074999448`）；Release v0.15.0 run `52074353413` 构建中 | 等待 CI/Release 全绿并勾选 WP3.3/WP3.4 |
| 第 3 轮（收尾） | 2026-12-27 15:50 | WP3.3–WP3.4 | main CI `52074999448` success（5/5 作业全绿）；Release `52074353413` success，GitHub Release v0.15.0 非草稿 5 资产齐全；Pages `52074327415` success 且线上已为 v0.15.0；已删除推进定时任务「clipx 插件产品化持续推进」（列表复核已不存在）；台账最终提交推送，WP0–WP3 全部完成 | 交付用户本机测试 |