# MCP 服务（面向 Agent 的只读剪贴板接口）

clipx 可以把**本机剪贴板历史**以 [Model Context Protocol](https://modelcontextprotocol.io/)（MCP）开放给 Claude Desktop、Cursor、VS Code、Windsurf、Claude Code 等 Agent 客户端。默认关闭；开启后仅监听回环地址，所有工具**只读**——不写剪贴板、不写数据库、不联网。

> 对应设置入口：**设置 → MCP 服务**；托盘右键菜单也有「MCP 服务」直达。界面中英繁三语。

---

## 1. 快速开始

1. 打开 **设置 → MCP 服务**，开启「启用 MCP 服务」。
2. 首次开启会自动生成 32 位十六进制 Bearer 令牌（`mcp_token`）；服务随主进程启动，监听 `127.0.0.1:52888`（端口可改，1024–65535）。
3. 在「一键添加」分组点击目标客户端：
   - **Claude Desktop / Cursor / VS Code / Windsurf**：配置目录存在时写入或合并客户端配置，保留已有其他 MCP 服务；重启客户端后生效。
   - **Claude Code**：复制 `claude mcp add --transport http clipx http://127.0.0.1:52888/mcp --header "Authorization: Bearer <token>"` 命令到剪贴板，粘贴到终端执行。
   - **复制 HTTP / stdio 配置**：复制通用 JSON 片段，手动粘贴到任意客户端配置。
4. 若客户端目录不存在、或现有 JSON 无法安全合并，clipx **不会改动原文件**，而是把对应配置片段（或 Claude Code 命令）复制到剪贴板并提示；复制内容不会写入剪贴板历史。
5. 在客户端里直接让 Agent 搜索或读取，例如：「搜索我剪贴板里最近和发布日志有关的内容」。

命令行 / 其他只读场景也可使用 **stdio 模式**：`clipx.exe --mcp-stdio`。它不启动 GUI、不抢单实例锁、不触发保留期清理，stdout 只输出 JSON-RPC 协议行。

---

## 2. 协议与端点

| 项目 | 说明 |
|---|---|
| 传输 | Streamable HTTP（`POST /mcp`），单请求/响应，`Connection: close`，不支持 chunked 请求体 |
| 地址 | `http://127.0.0.1:<port>/mcp`（仅回环 `127.0.0.1`，不暴露局域网） |
| 认证 | `Authorization: Bearer <mcp_token>`；未带/错误返回 `401` + `WWW-Authenticate` |
| 协议版本 | 协商 `2025-06-18` / `2025-03-26` / `2024-11-05`，默认返回 `2025-06-18` |
| 会话标识 | `initialize` 响应头返回 `Mcp-Session-Id`；`DELETE /mcp` 返回 `204`（当前服务端无状态，session 标识仅用于标识会话） |
| 其他方法与路径 | `ping`、`tools/list`、`tools/call`、`notifications/initialized`（`202` 无响应体）、`resources/list`、`prompts/list`、`logging/setLevel`；`GET /mcp` 返回 `405`；`GET /` 与 `GET /health` 返回服务信息（不含令牌） |
| 限制 | 请求体上限 2 MiB、请求头上限 64 KiB；未知方法 `-32601`；参数错误 `-32602`；工具运行期错误 `isError: true` 且 `-32000` |
| CORS | 仅允许 `localhost` / `127.0.0.1` / `[::1]` Origin，支持 `OPTIONS /mcp` |

健康检查示例：

```powershell
curl.exe -s http://127.0.0.1:52888/health
```

初始化示例（`curl.exe`）：

```powershell
$token = "<自动生成的 mcp_token，可在 Data/settings.json 查看；一键添加 / 复制配置时会自动携带>"
'{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"verify","version":"1.0"}}}' |
  Set-Content -Path init.json -Encoding ascii
curl.exe -s -X POST http://127.0.0.1:52888/mcp `
  -H "Content-Type: application/json" `
  -H "Authorization: Bearer $token" `
  --data-binary "@init.json"
```

---

## 3. 只读工具

全部工具标注 `readOnlyHint: true`、`destructiveHint: false`、`idempotentHint: true`、`openWorldHint: false`。

| 工具 | 参数 | 作用 |
|---|---|---|
| `list_recent_clipboard` | `limit`（1–100，默认 20）、`kind`（`text` / `image` / `files` / `rich_text`）、`pinned_only`、`cursor` | 按置顶优先、时间倒序列出最近条目元数据（id、类型、预览摘要、来源应用、时间、置顶与使用统计）；返回 `has_more` / `next_cursor` 分页游标 |
| `search_clipboard` | `query`（必填，非空）、`limit`（1–50，默认 10）、`kind`、`pinned_only`、`source_app` | 深度搜索（`deep=true`）：正文、富文本、文件名、全文与 **OCR 识别文字**；支持中文、拼音与模糊音；`text` 按列表语义包含 `rich_text` |
| `get_clipboard_item` | `id`（必填整数）、`max_chars`（1–50000，默认 8000） | 读取单条完整内容：文本（截断并给出 `truncated` / `total_chars`）、富文本（纯文本 + HTML）、文件路径列表、图片尺寸/MIME/字节数 + OCR 文本；**不返回图片原始字节**；条目不存在或类型不可读时返回 `isError` |
| `get_clipboard_stats` | 无 | 返回总数、置顶数、按类型计数（`text` / `image` / `files` / `rich_text`）与来源应用数 |
| `list_clipboard_sources` | 无 | 返回历史记录中出现过的来源应用名列表 |

设计约束：

- 所有查询走 `clipx-store` 的只读接口（`list_page` / `search_ex` / `get_meta` / `get_text` / `get_html` / `get_files` / `get_image` / `get_ocr_text` / `list_sources`），不会触发写入、保留期清理、置顶、删除或粘贴。
- 图片不返回二进制内容，只返回尺寸/MIME/字节数及 OCR 文本，避免把大图塞进模型上下文。
- `max_chars` 同时作用于文本、富文本、文件名与 OCR 文本字段。

---

## 4. 各客户端一键接入

配置写入规则：保留其他顶层字段与其他 MCP 服务条目，仅新增或更新名为 `clipx` 的条目，格式化后写回；配置目录不存在或 JSON 非法时只复制片段，不覆盖原文件。

| 客户端 | 配置文件 | 条目格式 |
|---|---|---|
| Claude Desktop | Windows `%APPDATA%\Claude\claude_desktop_config.json`；macOS `~/Library/Application Support/Claude/claude_desktop_config.json`；Linux `~/.config/Claude/claude_desktop_config.json` | `mcpServers.clipx = { command: <clipx 可执行路径>, args: ["--mcp-stdio"] }`（stdio，无需令牌） |
| Cursor | `~/.cursor/mcp.json` | `mcpServers.clipx = { url, headers: { Authorization: "Bearer <token>" } }` |
| VS Code | Windows `%APPDATA%\Code\User\mcp.json`；macOS `~/Library/Application Support/Code/User/mcp.json`；Linux `~/.config/Code/User/mcp.json` | `servers.clipx = { type: "http", url, headers }` |
| Windsurf | `~/.codeium/windsurf/mcp_config.json` | `mcpServers.clipx = { serverUrl, headers }` |
| Claude Code | —（复制 CLI 命令） | `claude mcp add --transport http clipx http://127.0.0.1:<port>/mcp --header "Authorization: Bearer <token>"` |

写入或粘贴片段后请**重启对应客户端**。Claude Desktop 使用 stdio（由客户端按需拉起 `clipx.exe --mcp-stdio`），不依赖 HTTP 开关，但读取的是同一份本地数据库。

---

## 5. 运行态与信息展示

设置 → MCP 服务页面分为三组：

- **服务状态**：启用开关、端口输入（1024–65535，非法值拒绝保存）、运行状态（运行中/未启用/启动失败原因）、端点、重启服务按钮；运行中显示请求数、工具调用数、会话数、最近请求时间。令牌自动生成并保存在本机 `Data/settings.json`，**不在界面明文展示**；一键添加或复制配置片段时自动带上，复制动作走历史门控不进入剪贴板历史。
- **工具一览**：列出 5 个只读工具及说明，并明确「全部只读，不写剪贴板与数据库」。
- **一键添加**：Claude Desktop、Cursor、VS Code、Windsurf、Claude Code、复制 HTTP 配置、复制 stdio 配置。

托盘右键菜单提供「MCP 服务」，点击直达该设置页。新版本首次引导的「可选插件」步骤介绍 MCP 服务（如何触发 / 如何操作 / 快速试用），可当场开关并直达设置页。

设置字段（写入 `Data/settings.json`，旧配置缺失自动补默认值）：

| 字段 | 默认 | 说明 |
|---|---|---|
| `mcp_enabled` | `false` | 是否启用本机 HTTP MCP 服务 |
| `mcp_port` | `52888` | 监听端口；`<1024` 归一化回默认，界面拒绝保存非法端口 |
| `mcp_token` | `""` | 首次开启自动生成 32 位十六进制令牌；关闭再开启沿用同一令牌，保证已写入的客户端配置继续有效；最长 128 字符 |

---

## 6. 安全边界

- 默认关闭，未开启不监听任何端口。
- 仅绑定 `127.0.0.1`，不接受局域网/公网连接；CORS 仅放行本机 Origin。
- 所有 `/mcp` 工具调用（除 `OPTIONS` 与健康检查外）必须携带 Bearer 令牌；健康检查不返回令牌。
- 令牌输入框与「复制配置」均不把令牌写入剪贴板历史（复制动作走 history gate）；界面不明文展示令牌，配置片段仅在用户主动复制时携带。
- 工具全部只读；不提供写剪贴板、删除、置顶、修改设置等动作。
- 令牌落盘在 `Data/settings.json`，只在本机可访问；不要把含令牌的配置片段分享给他人。

---

## 7. 故障排查

| 现象 | 排查 |
|---|---|
| 设置页显示启动失败 | 查看错误（如端口被占用 / 被系统保留）；换一个 1024–65535 端口并保存，或点「重启服务」 |
| 401 unauthorized | 确认请求头是 `Authorization: Bearer <当前令牌>`；关闭再开启沿用令牌，但手工改过 settings 后以页面显示为准 |
| 客户端一键添加后提示「已复制片段」 | 客户端目录不存在或现有 JSON 无法安全合并；按页面提示把片段粘贴到对应配置文件，或修复原 JSON 后重试（原文件未被修改） |
| Claude Desktop 连不上 | Claude Desktop 使用 stdio；确认配置里的 `command` 指向当前 clipx 可执行文件，重启 Claude Desktop |
| PowerShell `Invoke-WebRequest` 命中代理 | 用 `curl.exe --noproxy '*'` 或系统代理绕过本地地址 |
| 需要看请求统计 | 设置 → MCP 服务「服务状态」显示请求数、工具调用数、会话数与最近请求时间 |

---

## 8. 验证记录

`cargo test -p clipx-app --bin clipx mcp -- --test-threads=1` 覆盖：

- 令牌生成（32 位十六进制、唯一）；
- 工具清单固定为 5 个只读工具与 schema；
- `initialize` 版本协商、未知方法 `-32601`；
- HTTP 401 → `initialize`（200 + `Mcp-Session-Id`）→ `notifications/initialized`（202）→ `search_clipboard` → 未知工具 `-32602` → `GET /mcp` 405 → `/health`；
- 只读保证：连续调用后数据库条目数/置顶数不变，正文、富文本、文件、图片 OCR 均能命中与读取；
- 配置合并：保留其他 MCP 服务与顶层字段；非法 JSON 不改动原文件；
- 客户端条目格式与跨平台配置路径。

真实进程验收（隔离数据目录，release 构建）：`--mcp-stdio` 逐行 JSON-RPC 返回 `initialize` / `tools/list` / `tools/call`；GUI 实例开启后 `http://127.0.0.1:<port>/health` 返回服务信息，无令牌返回 401，带令牌 `initialize` 返回会话头，`search_clipboard` 命中真实剪贴板记录。

---

## 9. 发布与验收（v0.16.0）

| 项目 | 结果 |
|---|---|
| 单元测试 | `cargo test -p clipx-app --bin clipx --quiet` → 396 passed / 0 failed / 6 ignored |
| 编译检查 | `cargo check --workspace --all-targets` exit 0 |
| release 构建 | `target\release\clipx.exe` 87,342,592 B，SHA256 `C96A7A52BAE702F37856AC656E3487F4922EF10CEF40E565844AF96AAC1B1332` |
| 本机部署 | 经既有 `clipx-autostart` 计划任务热替换安装目录二进制，逐字节与 release 产物一致；托盘 `NIM_ADD ok icon=64x64 src=asset`；默认不监听（`mcp_enabled=false`） |
| 引导页实拍 | 升级引导第 1 步「版本亮点」为 MCP 四条（入口 / 5 工具 / 一键添加 / 状态与安全），见 `E:\clipx-shots\raw\v160\onb-whatsnew-mcp-0.png` |
| CI | main CI run `52104886896` success（Windows / macOS / Ubuntu 测试 + 两个 cross-check 全绿） |
| Release | run `52104892178` success；GitHub Release `v0.16.0` 非草稿，5 个资产齐全：`clipx-0.16.0-setup.exe` 38,125,672 B、`clipx-0.16.0-win-x64-portable.zip` 51,245,344 B、`clipx-0.16.0-macos.dmg` 30,161,033 B、`clipx_0.16.0_amd64.deb` 28,901,566 B、`clipx-0.16.0-linux-x64.tar.gz` 38,123,524 B |
| 官网 | Pages run `52104886884` success，线上 `https://chaojimct.github.io/clipx/` 已显示 v0.16.0 与 MCP 章节 / 组图 |