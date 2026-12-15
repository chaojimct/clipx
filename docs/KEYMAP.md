# 键路由（keymap）

> 这份文档回答一个问题：**用户按下一个键，程序是怎么决定「它归谁」的。**
> 行为规格（呼出、轮选、松手粘贴、入队）在 `docs/INTERACTIONS.md`；
> 这里只讲**结构**：绑定写在哪儿、优先级怎么定、新增一个键要改哪些地方。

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

## 2. 优先级（表即优先级）

`keymap::route` 从上到下，第一个命中的说了算：

1. **三主热键**（呼出 / 文件跳转 / 批量）——任何上下文都不能被吃；
2. **密码库**：`Alt+1/2/3`、`Alt+Enter`（仅裸 Alt 且功能开启）、vault 热键；
3. **Ctrl 家族**：`Ctrl+P` 置顶、`Ctrl+Space` 预览、`Ctrl+C`（上报但不吞）、
   `Ctrl+Enter` 连贴、`Ctrl+Shift+V` 队列合并粘贴；
4. **面板主键**：主键+数字快贴、主键+Tab 短语过滤；
5. **自定义翻页**：默认 `Ctrl+-` / `Ctrl+=`；
6. **裸 Shift**：`Shift+Enter`、`Shift+↑/↓`；
7. 其余 → `Fallback`（尾巴：`Backspace/Enter/Esc/Delete/Home/End/PgUp/PgDn/↑↓←→/Tab/Space/Menu` → 字符翻译）。

两条口径要注意：

- `ctrl_only` / `alt_only` **不把 Shift 算进「别的修饰键」**（Shift 是加料，
  `Ctrl+Shift+P` 仍归 Ctrl 家族）——这是历史口径，改动会影响真实习惯，别随手收紧；
- `mods` 用 `hotkey_modifiers()`（**不盖**忽略窗口），因为呼出键必须能在手指
  还没松开时被认出来；打字门才用 `current_modifiers()`。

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
（`gpui_popup::sync_search`），但因为窗口 `NOACTIVATE` **它一个键都收不到**，
现在只被当显示控件：每帧 `set_value(frame.search_text)` 覆盖一遍。

`←/→` 是列表翻页、`Home/End` 是列表首尾（对齐 WPF `ScrollPage`），所以**没有逐字符光标**。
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

## 6. 别再做这些

- ✗ 在 `translate` 里再插 `if`（回退到「顺序靠人记」的老路）；
- ✗ 在逻辑层重算「功能键按没按着」（规格在 `modifier.rs`，见 `INTERACTIONS.md` §4）；
- ✗ 让路由读 `static`（单测会互相污染，线上与单测结论还会不一致）。