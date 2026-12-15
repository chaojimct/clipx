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

## 9. 无人值守边界说明

阶段二的下标/键盘/粘贴回归无法仅靠单元测试与编译完全覆盖，因此未在无真机确认前
切换默认数据路径；已交付的存储分页 API 与本清单是可直接续作、可回退的稳定增量。
