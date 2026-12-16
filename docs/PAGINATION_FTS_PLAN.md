# 列表分页与搜索下推重构方案

状态：进行中（任务 #8）
目标：文本历史支持近乎无限保留，而**内存占用、首查/换词耗时不随总条数线性增长**；图片等大 blob 维持独立预算与按需加载。

## 1. 现状（已核对）

- 存储：SQLite `entries`（窄元数据）+ `payloads`（全文/html/图片/拼音/OCR 大字段），FTS5 虚表 `entries_fts(entry_id, text, ocr)`；另有窄表 `payload_search(entry_id, pinyin_blob)` 隔离拼音 LIKE，避免跨图片溢出页扫描。
- 排序索引：
  - `idx_entries_order(pinned DESC, created_ms DESC)`：空查询/最近列表（`handle_search` 空串分支、`handle_list`）。
  - `idx_entries_fusion(pinned DESC, use_count DESC, created_ms DESC)`：融合排序。
  - 两者都**没有 `id` 收尾列**，`created_ms` 同毫秒（批量导入/同 tick 多条）时顺序不稳定，keyset 游标必须补 `id` 做唯一 tiebreak。
- 取数：`Store::search_ex(q, kind, source, deep, limit)` 经 mpsc `Cmd::Search` 一次性返回 `limit` 条 `EntryMeta`；`logic::list_limit` 现与 `MAX_ITEMS_HARD_CAP=100_000` 对齐。
- 内存会话：`logic::SearchSession.rows: Vec<SessionRow{meta,lower,blob}>` 为 limit 内每行缓存小写预览与拼音派生串，用于连续输入的内存增量过滤；结果被 limit 截断时 `complete=false`，扩展查询回 DB。
- 列表 UI：`items: Vec<ListItem>` 已是全量已加载结果；`row_window(first,vis,len)` 只做可见区间切片，GPUI `uniform_list` 仅实例化可见行；缩略图按窗口解码并 LRU 到 `THUMB_CACHE_CAP=320`，原图/全文按需读取。
- 搜索 SQL：英文/数字走 FTS 前缀 `MATCH`；中文与拼音走前导通配 `LIKE`（拼音已在窄表）；深搜才 JOIN `full_text/ocr_text`。
- 实测（约 2.5k 行本机库）：最近 20k 排序取数 ~2.5ms；跨预览+拼音的前导通配 LIKE 为几十 ms 量级，随总行数增长。

## 2. 非目标

- 不改图片/文件条目的容量预算（`max_image_items`、`max_image_bytes`）与按需解码模型。
- 不改采集、粘贴、热键裁决链路。
- 导出 JSON / 统计 / 清理等全量操作继续走独立 SQL 或流式扫描，**不经过 UI 分页 `items`**。

## 3. 阶段一：浏览列表 keyset 分页（无限滚动）

仅覆盖“无搜索词、以时间序浏览”的主列表（含 kind/source 过滤）。搜索结果分页在阶段二随 FTS 一起做，避免两套游标与搜索会话耦合。

### 3.1 游标与排序

- 时间序键固定为 `(pinned DESC, created_ms DESC, id DESC)`；`id` 同时承担唯一性。
- 不透明游标用 JSON + 可选 base64：`{v:1,p:0|1,t:<created_ms>,i:<id>}`，由最后一条返回行生成；首屏 `cursor=None`。
- “取游标之后”的行（DESC 字典序严格更小）：

```sql
(pinned, created_ms, id) < (:cp, :ct, :ci)
```

- **必须用行值比较，不能展开成等价的 OR 形式。** 早期实现写的是
  `pinned < ? OR (pinned = ? AND (created_ms < ? OR (created_ms = ? AND id < ?)))`，
  语义完全一致，但 SQLite 无法把它转成索引 seek，计划是
  `SCAN entries USING INDEX ...`，从索引头逐行过滤，代价随翻页深度线性增长。
  10 万行实测（bundled SQLite）：

  | 深度 | OR 展开式 | 行值比较 |
  | --- | --- | --- |
  | 0 | 0.18 ms | 0.36 ms |
  | 10 000 | 1.25 ms | 0.17 ms |
  | 50 000 | 2.92 ms | 0.18 ms |
  | 99 998 | 6.32 ms | **0.02 ms** |

  行值形式首屏略慢（全表范围无上界），深页恒定 O(log n)，越深收益越大。
  正确性由 `row_value_cursor_matches_legacy_or_predicate` 逐页比对兜底。

- 每页 `PAGE_SIZE`（建议 200，约 20+ 屏，减少往返），SQL `LIMIT PAGE_SIZE+1` 判 `has_more`；多取的一条不返回，仅用于生成下一页游标。
- 过滤条件（kind/source）与空查询分支保持完全一致；置顶分区天然由 `pinned DESC` 覆盖，翻页跨置顶/非置顶边界由同一谓词处理。

### 3.2 排序模式

- 标准时间序（含 LIFO=新→旧）走 DESC 游标。
- FIFO（旧→新）使用镜像 ASC 游标（`created_ms ASC, id ASC` 与反向比较），或在该模式下暂用较大页/禁用增量加载并在 UI 明示；优先实现 ASC 游标，不做内存反转全量加载。
- 融合排序（按使用频次）键不稳定（`use_count/last_used_ms` 会因粘贴改变），阶段一不做游标续页：该模式保留一次性上限或后续改为稳定快照/排名游标。**不得用时间游标冒充融合序。**

### 3.3 实时写入与变更的稳定性

- 新复制产生的插入/置顶/删除/粘贴计数变化会改变首页排序。分页采用“首页可刷新、历史页不中途重排”的策略：
  - 新条目到达且用户位于顶部（`first_visible` 接近 0、未在回看深页）时，刷新第一页并按 id 去重合并。
  - 用户已加载深页（存在非空游标）时，不把新条目插入到已加载页中间，避免行号/选中与滚动位置跳动；仅提示“有新内容”或在回到顶部时重置分页。
  - 删除/置顶导致的缺行：按 id 移除；不立即补位拉取，避免滚动中高度突变，停手或下次翻页时对齐。
- 选中身份始终用稳定 `entry_id`，不依赖 `items` 下标跨异步页返回保持。

### 3.4 logic / UI 适配

- 新增分页状态：`pages: Vec<Vec<ListItem>>` 或扁平 `items` + `next_cursor`、`has_more`、`loading_more`、`epoch`（过滤/查询/模式切换时作废旧页）。
- 触发加载下一页的两个来源：
  1. 滚动接近尾部（可见区间末项距 `items.len()` 小于 overscan）；
  2. 键盘选择/翻页逼近当前已加载末尾（`move_selection`、PageDown）时同步请求，加载完成后再移动，避免选中越界。
- `row_window`、缩略图窗口、预览占位、Alt 轮选、批量队列等继续基于扁平 `items`，尽量不改其下标语义；只把“`items` 来自一次性 limit”改为“多页拼接”。
- `ensure_selection_visible` / `follow_selection` 的滚动对齐逻辑保持现状；程序化选中尚未加载的旧条目（如跨日定位、搜索跳转）时，用 `created_ms/id` 游标把目标页及其前序页补齐，或退化为按目标 id 的定向查询。
- 加载态：底部轻量 skeleton/细进度，不显示大 spinner；失败可重试当前游标。

### 3.5 存储通道

- `Cmd::ListPage { kind, source, order, cursor, limit, reply }` 与 `Store::list_page(..) -> ListPage<EntryMeta>`。
- 旧 `list_recent/search_ex("")` 保留到 logic 切换完成并验证后再删除，降低一次性回滚成本。
- 迁移：`SCHEMA_VERSION 11 -> 12`，补 `idx_entries_time_id(pinned DESC, created_ms DESC, id DESC)`（SQLite 可直接以 `id` 收尾扩展；旧索引保留给融合排序）。

  **v12 已完成**（`feat(store)` 系列提交）。实测注意点：光加索引不够。只有把游标谓词改成行值比较后，
  计划才从 `SCAN ... FOR LAST TERM OF ORDER BY + TEMP B-TREE` 变成
  `SEARCH ... USING INDEX idx_entries_time_id`；单加索引仍是顺序扫描（10 万行深页 6.15ms，与无索引的 7.52ms 差别不大）。
  在真实库副本（2481 条 / 109.6MB）上 `CREATE INDEX` 耗时 4.2 ms，可放心放在 `Store::open` 的同步迁移路径。

## 4. 阶段二：搜索下推与搜索会话瘦身

- 目标：搜索结果同样分页，且中文/拼音不再依赖“全量行载入内存后 LIKE”。
- 候选方案（先在存储层用真实库 benchmark 再定）：
  1. SQLite FTS5 `trigram` 分词器（bundled 版本需验证 ≥ 3.34）对 `preview/full_text/pinyin` 建索引，支持中文子串；注意 trigram 对 <3 字符词的限制，短词回退窄表 LIKE。
  2. 或维护拼音分词/首字母 FTS 列（现有 `payload_search.pinyin_blob` 是归一全串，可新增按音节切分的 FTS 列与同步触发器）。
- `SearchSession` 从“缓存全部命中行”降级为“当前页 + 少量最近页 LRU”；连续输入的会话复用仅在结果集确有界（如命中数 < 页上限）时保留，否则把过滤下推 SQL 并使用搜索游标分页。
- 深搜（`full_text/ocr`）维持显式开关与独立查询，不进入浏览分页热路径。
- 搜索、过滤、source、模式切换都会递增 `epoch` 并重置游标/选中/滚动到顶部。

## 5. 测试计划

- store：同毫秒批量、pinned 穿插、kind/source 过滤、ASC/DESC 游标、跨页不重不漏、`has_more` 与末页游标、删除/置顶后游标行为、迁移建索引与 FTS。
- logic：页拼接与去重、滚到底/键盘到底触发加载、过滤切换作废旧页、选中 id 在异步加载后保持、首页实时插入不打断深页回看。
- 回归：`cargo test -p clipx-app --bin clipx` 与 `cargo test -p clipx-store`；真机验证滚轮吸附、点击防跳、Alt+`` 轮选、Win+V、键盘上下/PageUp/Down、搜索连续输入。

## 6. 提交切片

1. store：游标/分页 SQL/索引迁移/单测（暂不接 UI）。
2. logic+UI：浏览分页接入与加载触发（feature 可回退到旧一次性加载）。
3. 搜索分页 + FTS/拼音索引下推 + SearchSession 瘦身。
4. CHANGELOG 与设置项文案（若暴露页大小/无限滚动开关）。

## 7. 阶段二接线锚点（续作清单，按当前 main 行号，会漂移，以符号为准）

存储侧已就绪：`Store::list_page(page_size, kind, source, cursor) -> ListPage`
（`ListPage{items,next_cursor,has_more}`，游标 `ListCursor=(pinned,created_ms,id)`），
含 `Cmd::ListPage` 分发与单测；旧 `list_recent/search_ex` 未改。

app 侧改造必须覆盖的耦合点（grep 符号定位）：

- 状态：`State.items`（`Vec<ListItem>`）、`first_visible: usize`、`selected`、
  `row_base`；新增仅用于“空查询 + 时间序”浏览态的分页游标/`has_more/loading/epoch`。
  融合排序（`idx_entries_fusion`，按 use_count）与 FIFO ASC 不要复用 DESC 游标，
  按 §3.2 单独处理或暂时回退全量。
- 首屏与刷新：列表组行函数（`search_rows`/`rebuild` 一带，内部调
  `list_limit` + `store.search_ex`，空查询即浏览）。浏览首页改 `list_page`；
  搜索/过滤/source/深搜/短语仍走 `search_ex`，切换即 `epoch+1` 并清空分页状态。
- 触底加载两个来源：
  1. `AppEvt::ListScrolled(approx)`（约 `logic.rs:4397`）更新 `first_visible` 后，
     用 `row_window` 同口径判断 `end >= items.len()-OVERSCAN` 且 `has_more && !loading`，
     同步拉下一页并按 `id` 去重 append；append 不改变既有下标与 `first_visible`。
  2. `move_selection`（约 `5286`）/PageDown（约 `9430` 的 page 滚动）逼近末尾时
     先加载再移动，避免选中越界。
- 变更失效：删除、清空、置顶、`Touch/MarkUsed`、新插入实时到达、`refresh`（约 `7472`）、
  模式/过滤切换都会改变排序或长度；深页浏览时按 §3.3 不中间插入，回顶或主动刷新时
  用当前过滤条件重置到首页。
- 选中身份：异步/追加返回后一律以稳定 `entry_id` 校正 `selected`，不要用追加前缓存的
  显示下标跨 await/跨页定位；`follow_selection` 的鼠标点选抑制窗口保持不变。
- 缩略图：`request_window_thumbs/ensure_window_thumbs` 已按 `row_window` 懒加载且
  LRU 320，append 后自然覆盖新窗口，无需预取整页 blob。
- frame 边界：`Frame` 仍可携带当前已加载 `items` 与 `first_visible`；UI
  （`gpui_popup.rs` uniform_list）长度随 append 增长即可，滚轮量化/吸附基于实测 pitch，
  与条目总数无关。若后续做旧页回收（真窗口化），则必须额外引入顶部占位高度与
  “稳定 id→窗口偏移”映射，并重新核对 `row_base`、显示序号 1–9、点击 `pos→id`、
  Alt 轮选与批量队列——这是风险最高的一步，建议独立 PR 并人工真机回归。

建议顺序：先只做“浏览态触底 append（不回收旧页）”并保持 `list_limit` 大上限作为
回退开关；验证键盘/滚轮/点选/Alt 轮选/删除无回归后，再评估是否需要旧页回收。
当前真实库约 2.5k 条、预览均长几十字节、最近查询毫秒级，append 方案足以把首屏与
首查成本降到单页；旧页回收仅在十万级且常驻内存敏感时才有必要。

## 8. 阶段三搜索下推的前置验证

- 先在 `clipx-store` 用 `examples/perf_suite.rs` 或只读真实库 benchmark：
  `payload_search` 窄表 LIKE（现状，2~3ms/数千行）在 10 万行的耗时；
  bundled SQLite 是否提供 FTS5 `trigram` tokenizer（`SELECT sqlite_version()` 与
  `CREATE VIRTUAL TABLE ... USING fts5(..., tokenize='trigram')` 探针）。
- 拼音归一/多 token 交集/英文前缀/深搜语义必须与 `handle_search` 现有实现逐条等价，
  并用现有搜索测试集兜底后再替换；`SearchSession` 瘦身与搜索分页同 PR，避免两套缓存。

### 8.1 实测结论（2026-12-16，Py3.13 sqlite 3.53.1 / bundled 3.53.2）

**探针 `probe_fts5_trigram_support`（`#[ignore]`）**：bundled SQLite 3.53.2，FTS5 已编入，
`tokenize='trigram'` 可用；但 trigram 按 3 字符切词，**两字中文词 `MATCH '贴板'` 召回为 0**
（`MATCH '剪贴板'` 命中正常）。结论：trigram 不能单独替代 LIKE，必须做
「≥3 字符 token 走 FTS、1~2 字符 token 回退 LIKE」的混合召回，否则中文两字搜索会静默漏条。

**LIKE 全扫耗时（与 `handle_search` 同形 SQL：preview/pinyin_blob/(深搜 full_text/ocr) OR + LIMIT 600）：**

| 库规模 | lite（仅 payload_search） | deep（join payloads） |
| --- | --- | --- |
| 真库 2490 条 | 1.1~1.4 ms | 2.2~2.5 ms |
| 合成 10 万条（49.7 MB，全文本） | ~31 ms | ~85~101 ms |

`EXPLAIN QUERY PLAN` 为 `SCAN e` + 两条 PK LEFT-JOIN + `USE TEMP B-TREE FOR ORDER BY`——
FTS 分支是 `OR ... IN (SELECT ... MATCH)`，**不能缩小扫描范围**，只增加召回通道。
10 万条时深搜每键 ~90ms，是阶段三要解决的对象；数千条量级（当前真库）不是瓶颈。
benchmark 脚本在 agent 工作区 `bench_search_100k.py` / `bench_search_real.py`。

## 9. 无人值守边界说明

阶段二的下标/键盘/粘贴回归无法仅靠单元测试与编译完全覆盖，因此未在无真机确认前
切换默认数据路径；已交付的存储分页 API 与本清单是可直接续作、可回退的稳定增量。

## 10. 阶段二落地（浏览态分页已接入 logic）

已按 §7 建议实现「只追加、不回收旧页」的浏览分页，**未改动 UI 与任何下标语义**。

### 10.1 状态与开关

- `BrowsePaging { active, next_cursor, has_more, db_start, db_end }`，挂在 `State.browse`。
- `BROWSE_PAGE_SIZE = 200`。
- 开关 `browse_paging_wanted(query, soft_filter, queue_view, batch_empty)`：
  仅「空查询 + 无软过滤 + 无队列视图 + 批量队列空」走分页。以下仍走旧整取路径：
  非空查询（融合排序 + 会话增量，语义不同）、软过滤（结果上再筛，分页会漏行）、
  队列视图/批量队列非空（队列元素可能指着深页，必须整取）。
- 每次 `merge_list_items` 入口先把 `state.browse` 归零：密码库前缀 / 短语视图 / 搜索
  这些早退分支绝不能带着上一次的 `active`，否则续页会把历史行插进不相关的列表。
- 空查询的列表布局：`[vault 建议行][历史 DB 行][快捷短语行]`。`db_start/db_end`
  记录历史段区间，续页 `splice` 到 `db_end`（**不是** `push` 到末尾，否则短语行会
  夹在历史中间）。vault 建议行是在 `out.insert(0, ..)` 插进去的，计数取自
  `out.len()` 增量。

### 10.2 触发点

| 来源 | 位置 | 行为 |
| --- | --- | --- |
| 滚动 | `AppEvt::ListScrolled` | 更新 `first_visible` 后，若 `browse_tail_reached(first_visible, vis, len)` 则 `load_more_browse`；真的变长才 `push_ui` |
| 键盘 ↓/Shift+↓ | `move_selection` | `selected + delta >= len - 1` 且非 wrap → 先 `load_more_browse` 再算落点；`loaded_more` 时强制 `push_ui`（否则预览开启走 `push_selection_only`，rows 不刷新） |
| PageDown | `scroll_page` | 落点贴尾时先补页，再按新 `n` 计算 `first_visible`/选中 |
| 深度保持 | `refresh(reset=false)` | 记住刷新前 `items.len()`，重建首页后循环补页到同一深度；否则深页按 Del 会退回第一页 |
| 重置 | `show_popup` / `refresh(reset=true)` / `tray_clear_flow` | 走 `merge_list_items` 重建，回到第 1 页 |

`browse_tail_reached` 用与 `row_window` 同口径的 overscan（`ROW_OVERSCAN = 16`）。

### 10.3 max_items 语义

`load_more_browse` 每次只请求 `min(max_items - 已加载, 200)` 行；补到上限立即把
`has_more/next_cursor` 清掉。因此「最多显示 max_items 条」与旧版一致，
只是从「一次读满」变成「按滚动逐页读」。

页头 `item_count` 在 `active && has_more` 时显示 `共 N+ 项`，避免把已加载的 200
说成总数。

### 10.4 明确的已知行为差异（2026-12-16 更新）

1. **Alt+`` 轮选（wrap）** 已按总量窗口循环：落点经过 `fill_browse_range`，
   跨页会同步取实，到达全库末槽后回到第 0 槽；由
   `cycle_advance_crosses_page_and_wraps_full_window` 锁定。
2. **End 键**跳到总量窗口的最后一槽，并先把末页取实；由
   `keyboard_crosses_page_boundary_and_page_down_prefetches` 锁定。
3. **FIFO/LIFO 队列非空不再逼普通列表整取**：队列成员是 ID 集合，普通浏览仍走分页；
   分页态不能按“当前已加载行”清理队列，否则深页 ID 会被误删。只有显式队列视图
   （按入队顺序组装）仍走整取/ID 映射；由 `paged_browse_keeps_deep_batch_queue_ids` 锁定。
4. 未做旧页回收：滚过的页留在 `state.items` 里（上限仍是 `max_items`）。当前默认
   上限约数千条轻量 meta，占位槽已解决总高/滚动条问题；在没有内存实测压力前，
   滑动回收会牵动选中、预览、多选和队列保活，暂不引入。若调大 `max_items` 或
   meta 变重，再按“保留视口+overscan+选中/预览，其余重置为占位”的窗口方案做。

### 10.5 自动化验证覆盖（`logic.rs::tests`）

- `browse_paging_wanted` 四种排除条件。
- `browse_tail_reached` 边界（含短列表 / 空列表）。
- `splice_browse_page`：去重、插在历史段末尾、短语行保持最后、cut 越界夹紧。
- `browse_paging_end_to_end_with_real_store`：真 Store 临时库 450 条 →
  `refresh` 首屏 200 → `ListScrolled(190)` 400 → `ListScrolled(390)` 450 且
  `has_more=false` → id 无重无漏 → `refresh(false)` 保深度与选中 → `refresh(true)` 回单页。
- `browse_paging_stops_at_max_items_cap`：`max_items=250` 时第二页只补到 250 并收尾。
- `keyboard_crosses_page_boundary_and_page_down_prefetches`：↓ 跨页落点 200、PageDown
  贴尾续页。

**仍需真机确认**：滚轮/触控板在续页瞬间的手感（append 后 `rows` 变长是否引起跳动）、
半行点选防跳是否仍生效、Alt 轮选在边界的行为、粘贴目标是否就是点中的那条。

## 11. 阶段二补：总量占位窗口（滚动条按总量 + 拖动跳页）

§10 的「只追加」模型有两个体验问题：每补一页总高 +200 → 滚动条滑块当场变长变位；
拖到底也只能到已加载末尾。改为**总量占位窗口**：

- `state.items` 长度恒为总行数 = vault 建议行 + `min(库总行数, max_items)` + 短语行；
  前 200 槽实、其余是占位行（`ItemId::Ext("ph", slot)`，行渲染成 `…`）。列表高度 / 滚动条 /
  `first_visible` / `selected` / 序号 1–9 / `End` / Alt 轮选全部是绝对坐标，下标语义不变。
- `fill_browse_range(state, deps, from, to)` 把落在未取区间的槽位取实：按绝对偏移
  `Store::list_page_at(offset, 200)` 一次取整页，只写占位槽位不覆盖真实行。
  触发点：`ListScrolled`（视口 + overscan）、`move_selection` 落点、`scroll_page` 落点、
  `KeyEvt::End`、`handle_row_click`、`RowDoubleClicked`、带修饰键点击、中键预览、
  `refresh(reset=false)` 重建后重取原屏与选中行。
- 页头 `共 N 项` 是真实总数（不再有 `+`）；`固定 N 项` 由 `Store::list_count -> ListCounts{total,pinned}` 同口径查出。
- 已知取舍：跳读会留下中间的占位空档（滚到那里再填），`loaded()` 只记连续高水位；
  占位行在 UI 上就是一个 `…` 行（gpui 零改动）。旧页不回收。
- 测试：`browse_window_total_height_includes_placeholders`、`fill_browse_range_only_touches_placeholders`、
  `browse_paging_end_to_end_with_real_store`、`browse_paging_stops_at_max_items_cap`、
  `keyboard_crosses_page_boundary_and_page_down_prefetches`（含 End）。
