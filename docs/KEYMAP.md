# 键路由（keymap）

> 状态：v2.3 · 2026-12-26 · 对应 **v0.10.49**（未发布增补：按住功能键 + 方向键导航）。
>
> 这份文档回答一个问题：**用户按下一个键/鼠标点击，程序是怎么决定「它归谁」的。**
> 行为规格（呼出、轮选、松手粘贴、入队、HUD/卡片）在 `docs/INTERACTIONS.md`；
> 这里讲**结构**：绑定写在哪儿、优先级怎么定、新增一个键要改哪些地方。

## 0. 为什么键盘要自己实现

面板是 `WS_EX_NOACTIVATE` 的置顶浮窗（`gpui_float.rs`），**永远拿不到键盘焦点**——
这是产品决定（不抢前台焦点，粘完就能继续用）。代价是它收不到任何 `WM_KEYDOWN`，
所以「打字进搜索框」这件事只能由 `WH_KEYBOARD_LL` 钩子替它完成：

```text
物理按键 → 低级键盘钩子（keyboard_hook.rs）
         → 路由判定（keymap.rs）──吞掉？→ 翻译成 KeyEvt → 逻辑线程 → 界面
                              └─放行？→ CallNextHookEx → 前台应用
```

**结论：钩子不是「事件监听器」，它是这个程序的输入系统。** 任何一条键盘行为
（全局热键、搜索框打字、翻页、编辑、快捷键）都必须在这里有明确的归属；
「没归属」等于「这个键不存在」。

## 1. 决策只在两处

| 层 | 文件 | 职责 | 纪律 |
| --- | --- | --- | --- |
| 路由 | `keymap.rs` | 有哪几条绑定、谁先谁后、命中后吞还是放 | **纯函数**，不读全局原子，可单测 |
| 落地 | `keyboard_hook.rs` | 拼快照、执行副作用（轮选记账、注入、吞键）、跑尾巴（导航键/字符翻译） | 不判断优先级 |

`keyboard_hook::translate()` 现在是薄适配层：拼 `Keys` / `Flags` → `keymap::route()` →
呼出热键落地副作用 → `Fallback` 时跑导航键与 `ToUnicodeEx` 字符翻译。
**以前那 174 行 if 链已经删掉**，加绑定不再需要「插在谁前面」的推理。

### 1.1 钩子里的两段：接管与路由

`hook_proc` 只做两件事，代码里也这么分开：

| 段 | 函数 | 干什么 | 纪律 |
| --- | --- | --- | --- |
| 接管 | `take_phases` | 这个键**归谁**：呼出键自动重复、轮选记账、Win+V 接管、呼出修饰键断链、批量推进 | 改账本，成立即吞键结束；五段先后是硬的 |
| 路由 | `decide_down` / `handle_keyup` | 归我们的键**做什么** | 只读快照，不再回头读现场 |

路由的输入是 `Snap`：一次按键的现场**只取一次**（可见性、各浮层、各通道开关）。
以前九个阶段各 `load` 一遍，同一次按键里前后半段可能看到不同的世界，这类
「读两次」本身就是一类顺序 bug，也让这段逻辑永远没法脱离钩子测试。

输出是 `Act`，落地只有 `apply` 一处：`Pass`（放行）/ `Swallow`（吞）/
`Emit`（投递并吞）/ `EmitNoSwallow`（投递并放行，Ctrl+C 用）/ `Notify`（只投递，
重置类事件）。**吞不吞由变体表达，不由调用点决定**——这是把「观测」和「干预」
分开的唯一办法。

「按什么顺序判」写在两张数组里，顺序即优先级，有断言守着：

- `VISIBLE_RUNGS`：FJ 输入框穿透 → FJ 面板 → Explorer/桌面 → 前台声明 → 编辑键吞 →
  编辑浮层穿透 → 裸 Alt → 绑定表 → 兜底（修饰键/截图键/系统组合放行，其余吞）；
- `HIDDEN_RUNGS`：呼出热键 → 三个观察者（填充 → 快查 → 行内，**独立 if 不互斥**）→
  Alt 组合清行内 buffer。

加一条 rung = 写一个 `fn(&Snap, &KBDLLHOOKSTRUCT) -> Option<Act>` 并插进数组。
`platform::route_tests` 里有 12 条断言，顺序错了会红。

## 2. 优先级（表即优先级）

`keymap::route` 从上到下，第一个命中的说了算：

1. **三主热键**（呼出 / 文件跳转 / 批量）——任何上下文都不能被吃；
2. **密码库**：`Alt+1/2/3`、`Alt+Enter`（仅裸 Alt 且功能开启）、vault 热键；
3. **Ctrl 家族**：`Ctrl+P` 置顶、`Ctrl+Space` 预览、`Ctrl+C`（上报但不吞）、
   `Ctrl+Enter` 连贴（队列模式无多选标记时贴整个队列，按 FIFO/LIFO 消费序，贴后出队）、`Ctrl+Shift+V` 队列批量粘贴并出队；
4. **面板主键**：主键+数字快贴、主键+Tab 短语过滤；
5. **自定义翻页**：默认 `Ctrl+-` / `Ctrl+=`；
6. **裸 Shift**：`Shift+Enter`、`Shift+↑/↓`；
7. **按住功能键 + 方向键**（R2 延伸，`Flags::summon_mod_held`）：`↑/↓` → `CycleStep(-1/+1)`（上下选择，到头即停）、`←/→` → `CyclePage(-1/+1)`（左右翻页，多文件预览时逐文件切换）。命中即 `Emit`（**吞键**）：带功能键的方向键绝不掉进 `Fallback` 漏给系统（`Win+↑/↓/←/→` 贴靠/最大化/最小化、`Alt+←/→` 前进/后退）。`summon_mod_held` 由 `keyboard_hook::cycle_nav_mod_held()`（`modifier::held_any(CLIP_MOD | MOD_WIN, …)`）提供，路由不读静态键态；排在裸 Shift 之后：Shift 被设成呼出功能键时 `Shift+↑/↓` 仍归扩选；
8. 其余 → `Fallback`（尾巴：`Backspace/Enter/Esc/Delete/Home/End/PgUp/PgDn/↑↓←→/Tab/Space/Menu` → 字符翻译）。

两条口径要注意：

- `ctrl_only` / `alt_only` **不把 Shift 算进「别的修饰键」**（Shift 是加料，
  `Ctrl+Shift+P` 仍归 Ctrl 家族）——这是历史口径，改动会影响真实习惯，别随手收紧；
- `mods` 用 `hotkey_modifiers()`（**不盖**忽略窗口），因为呼出键必须能在手指
  还没松开时被认出来；打字门才用 `current_modifiers()`。

- 隐藏态另有独立 rung：**空格预览**（`rung_hidden_space_preview`，位于通道/行内补全之前）——仅启用插件、裸 Space、前台为资源管理器但焦点不在编辑框时打开；只有预览已打开时才吞 Space 自动重复，按下位超过 1.2s 未刷新视为陈旧以容忍钩子重装漏 keyup。打开态下 Space/Esc 关闭并吞掉抬起，其它键先关预览再继续正常路由；关闭预览时若前台误落本进程窗口，会先把前台还给原资源管理器窗口并用最近目标兜底快速查找，密码库/文件跳转热键处理前先收起空格预览。

## 3. 未绑定的键怎么办

- 面板**可见** + 带 `Ctrl/Alt/Win` + 没有绑定 → **吞掉**（不能漏给前台，
  否则字打进别人窗口），并写一行 `mode_debug.log`：
  `unhandled-combo mods=0x2 vk=0x5A（无绑定 → 面板可见时被吞）`（去重，每组合一行）。
- 面板**可见** + 无修饰 + 可翻译 → 字符/导航事件。
- 面板**隐藏** → 只认主热键，其余交给前台/快查/行内通道。

## 4. 加一条新绑定

1. 在 `keymap.rs` 的表里按优先级插一行；
2. 在 `KeyEvt` 里加事件（`keyboard_hook.rs` 顶部，变体要写清语义）；
3. 在 `logic.rs` 的事件分派里实现；
4. 在 `keymap.rs` 的 `tests` 里加一条**顺序断言**（「这条不得被上一条抢」也算断言）。

## 5. 面板内的文本编辑

搜索框的文字模型是 `State::query: String`，界面上那个框是 `gpui-component` 的 `Input`
（`gpui_popup::sync_search`），但因为浮窗不抢焦点（Windows `NOACTIVATE` / macOS AppKit 浮层）**它一个键都收不到**，
现在只被当显示控件：每帧 `set_value(frame.search_text)` 覆盖一遍。

`←/→` 是列表翻页、`Home/End` 是列表首尾（列表滚动翻页语义），所以**没有逐字符光标**。
当前已实现的是不依赖光标位置的语义（`edit.rs`，5 条单测）：

| 键 | 语义 |
| --- | --- |
| `Ctrl+A` | 整串选中（之后的输入/退格替换整串） |
| `Ctrl+Z` / `Ctrl+Y` | 撤销 / 重做（栈深 64，程序化改写查询时清空） |
| `Ctrl+Backspace` | 删掉尾部一个词（中文无空格 → 整串删掉） |
| `Ctrl+X` | 复制整串并清空 |
| `Ctrl+V` | 剪贴板文本压成一行**替换**整串（多行折叠，上限 64 字符） |

同一批组合只在 `Flags::input_active`（面板可见、不是文件跳转/条目编辑浮层）时才认，
`Ctrl+Shift+V`（队列合并粘贴）优先于 `Ctrl+V`。

**仍未做**：`Ctrl+←/→` 按词移动、`Shift+←/→/Home/End` 选区、`Ctrl+Home/End` 光标到首尾。
它们需要在 `logic` 侧建 caret + 选区模型，并把 caret 回写给 `Input` 才画得出光标——
只做一半会出现「选中了但看不见」的错觉，所以留作下一阶段整体做。

## 5.1 鼠标路由（摘要）

| 手势 | 路由/语义 |
|---|---|
| 单击列表行 | 按 `paste_double_click` 选中或粘贴；队列模式下按列表交互入队，不改变列表顺序 |
| `Alt/Win + 点击行` | 入队 / 出队（由 `keyboard_hook::row_click_enqueues()` 判定功能键按着；逻辑层不重算） |
| 双击列表行 | 粘贴（`paste_double_click=false` 时同单击） |
| 右键列表行 | 上下文菜单（粘贴 / 复制 / 置顶 / 删除 / 入队等） |
| 点击队列 HUD | 打开主面板并直达队列视图 |
| 面板外点击 | 隐藏面板（清理选区 HUD 会话） |
| 拖选（≥4px）或双击选词 | 记录选区手势到 `mouse_hook`；随后文本复制且同前台窗口时建立只读选区 HUD 锚点（`last_selection_gesture_in_foreground`） |

## 5.2 macOS 键位差异

macOS 复用同一张 `keymap.rs` 路由表与同一套 `KeyEvt` 语义，差异只在采集层（`keyboard_hook_mac.rs` 的会话级主动 `CGEventTap`）：

- 按键码映射为 Windows VK 物理等价，字符用 `CGEventKeyboardGetUnicodeString`；需要辅助功能授权，未授权时每 2s 重试并弹授权框，期间不接管键盘。
- 普通键吞 down 必吞 up；修饰键 `flagsChanged` 只记账并放行（不存在 Windows 单按 Alt 进菜单的断链问题，也不伪造按键）。
- **Cmd 当 Ctrl 用**：`Cmd` 组合先按系统语义原样路由，未命中时映射为 `Ctrl` 再路由（`Cmd+C/V/A/Z` 等在面板内按 Ctrl 家族生效）；`Control/Cmd` 未命中绑定放行给系统。
- 鼠标 `mouse_hook_mac.rs` 为 listen-only tap，用 `CGWindowListCopyWindowInfo` 枚举本进程在屏窗口判断点击内外，语义同「面板外点击隐藏」。

### 5.3 Windows 接管段的三个硬约束

- **Win+V 替换（`intercept_win_v`）**：真实 `Win↓` 被接管后，非 V 的 Win 组合不得 `ReplayDownThenPass`（放行物理键 + 异步补 `Win↓` 有竞态，物理键先到时 `Win+E/Win+I` 全部失效）；必须吞键并经串行 `clipx-win-inject` 队列一次 `SendInput` 合成 `Win↓ + 键↓ + 键↑ + Win↑`。Shift/Ctrl/Alt 放行让系统自行成组，物理 keyup 按 `WIN_CONSUMED_KEYS` 成对吞掉；单按 Win 仍补 tap，Win+V 路径不变。
- **Win 会话里的方向键归面板（`WIN_CYCLE_NAV`）**：本轮 Win+V 把面板呼出（`SwallowAsHotkey` 非 repeat 且面板此前不可见）或面板已可见时重新按下 Win（`Swallow` 的 Win↓、`!taken`）→ 置位；`Win↑`、单按 Win 补 tap、`set_visible(false)`、`set_replace_win_v(false)`、接管超时过期 → 清零。置位期间 `intercept_win_v` 在 `win_take_action` **之前**把 `Win+↑/↓/←/→` 直接转成 `CycleStep/CyclePage`（`WIN_CONSUMED_KEYS` 吞抬起、`note_cycle_nav_armed()` 武装松手粘贴）——否则 `win_take_action` 会把非 V 键判成 `SwallowAsChord`，合成 `Win+方向键` 触发系统贴靠/最大化/最小化（穿透）。
- **Alt/Win 呼出断链（`chord_cleanup_should_fire`）**：隐藏态钩子吞掉呼出组合时宿主已经收到修饰键↓，因此无论 `RegisterHotKey` 是否注册成功（`CLIP_HOTKEY_REGISTERED`）都必须吞掉呼出修饰键↑并补 `Ctrl↓ Ctrl↑ + 修饰键↑`；武装在 `rung_hidden_hotkey` 匹配时立即完成，不依赖 show 线程。

## 6. 别再做这些

- ✗ 在 `translate` 里再插 `if`（回退到「顺序靠人记」的老路）；
- ✗ 在逻辑层重算「功能键按没按着」（规格在 `modifier.rs`，见 `INTERACTIONS.md` §4）；
- ✗ 让路由读 `static`（单测会互相污染，线上与单测结论还会不一致）。