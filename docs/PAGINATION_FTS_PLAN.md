# 列表分页与搜索下推重构记录

> 状态：**已完成** · v2.2 · 2026-12-25 · 分页/FTS 设计基于 schema **v12** · 对应 **v0.10.48**（当前 schema v13）。
>
> 结论：浏览态已切换为 keyset 分页 + 总量占位窗口；搜索/排序下推 store SQL（FTS5 前缀 + `payload_search` 窄表拼音 LIKE）；UI 下标语义保持不变，旧一次性整取路径仅在搜索/队列视图等场景保留。

## 1. 目标与边界

- 目标：历史文本接近无限保留时，**首屏/换词/翻页耗时不随总条数线性增长**，内存只保留轻量元数据与当前/已取页；图片等大 blob 维持独立预算与按需加载。
- 非目标：不改图片/文件容量预算（`max_image_items` / `max_image_bytes`）；不改采集、粘贴、热键裁决链路；导出/统计/清理走独立 SQL 或流式扫描，不经过 UI 分页 `items`。

## 2. 存储层（schema v12）

### 2.1 浏览分页

- 排序键：`(pinned DESC, created_ms DESC, id DESC)`，`id` 作为同毫秒唯一 tiebreak。
- 索引：新增 `idx_entries_time_id(pinned DESC, created_ms DESC, id DESC)`；旧 `idx_entries_order` / `idx_entries_fusion` 保留。
- 游标：`ListCursor = (pinned, created_ms, id)`，下一页条件用**行值比较** `(pinned, created_ms, id) < (:cp, :ct, :ci)`；不能用等价 OR 展开（SQLite 会退化为索引顺序扫描，深页随深度线性劣化）。
- Store API：
  - `Store::list_page(page_size, kind, source, cursor) -> ListPage`（滚动续页）；
  - `Store::list_page_at(offset, page_size, ...)`（绝对偏移取页，供占位窗口跳读）；
  - `Store::list_page_before(...)`、`Store::list_count(...)`（总数/置顶数）；
  - 迁移 v11 → v12 在 `Store::open` 同步 `CREATE INDEX`（真库副本 4.2ms，无需异步）。
- 实测（10 万行）：行值游标深页 99,998 处 **0.02 ms**，OR 展开式 6.32 ms；首屏 0.36ms 略慢于 OR 的 0.18ms，越深收益越大。
- 单测：同毫秒批量、pinned 穿插、kind/source 过滤、跨页不重不漏、末页 `has_more`、迁移建索引、`row_value_cursor_matches_legacy_or_predicate`。

### 2.2 搜索下推与索引

- 浏览态空查询：走 keyset 分页（`list_page` / `list_page_at`）。
- 非空搜索：`Store::search_ex(q, kind, source, deep, limit)` 在 SQL 内完成过滤/排序/取数——文本/富文本/OCR 子串 LIKE、`payload_search` 窄表拼音 LIKE（不扫含图片的 `payloads` 溢出页）、英文/数字 FTS5 词前缀 `MATCH`；深搜才 JOIN `full_text/ocr_text`。
- 拼音 blob v2：主/次读音全拼 + 首字母四段，音节级模糊归一（`zh/ch/sh→z/c/s`、`ang/eng/ing→an/en/in`、`ü→v`）；查询侧在分歧点展开最多 4 个变体。
- `SearchSession` 保留用于同一搜索内的增量过滤（limit 内的小写预览/拼音派生缓存，`complete=false` 时回 DB 扩展），不再承载浏览态全量历史。
- FTS5 trigram 评估（2026-12-16，bundled SQLite 3.53.2）：可用，但 3 字符切词导致两字中文词（如「贴板」）召回为 0，**不单独替代 LIKE**；当前方案保持窄表 LIKE + FTS 前缀混合召回。

## 3. 应用层（logic / UI）

### 3.1 浏览态分页

- `BROWSE_PAGE_SIZE = 200`；`browse_paging_wanted(...)` 仅在「空查询 + 无软过滤 + 无队列视图 + 批量队列空」时启用。非空搜索（融合排序 + 会话增量）、软过滤、队列视图仍走整取，避免漏行/语义错位。
- **总量占位窗口**：`state.items` 长度恒为真实总行数 = vault 建议行 + `min(库总, max_items)` + 短语行；前 200 槽实、其余为占位行（`ItemId::Ext("ph", slot)`，UI 显示 `…`）。列表高度、滚动条、`first_visible`、`selected`、序号 1–9、`End`、Alt 轮选全部使用绝对坐标，UI 下标语义不变。
- `fill_browse_range(state, deps, from, to)`：把落在未取区间的槽位按整页 `list_page_at` 取实，只写占位槽位不覆盖已有行；按 `db_start/db_end` 管理历史段区间，短语/密码库建议行保持在历史段之外。
- 触发取实：`ListScrolled`（视口 + overscan）、`move_selection` 落点、`scroll_page` 落点、`KeyEvt::End`、点击行 / 双击 / 带修饰键点击 / 中键预览、`refresh(reset=false)` 重建后重取原屏与选中行。
- 深度保持：`refresh(reset=false)` 记住刷新前窗口与选中，重建首页后按需补页；`show_popup` / `refresh(reset=true)` / 清空返回首页。
- `max_items` 语义不变：总数窗口最多 `max_items` 行；页头显示真实总量/固定数。

### 3.2 已知取舍

- 跳读会留下中间占位空档，滚到该处再填充；`loaded()` 只记连续高水位。
- 旧页不回收：已取页留在 `state.items`（上限仍受 `max_items` 节流）。若未来调大上限或 meta 变重，再按“保留视口 + overscan + 选中/预览，其余重置占位”的窗口方案处理（会牵动选中、预览、多选与队列保活，需单独真机回归）。
- 融合排序键不稳定（`use_count/last_used_ms` 随粘贴变化），搜索/融合态仍一次性取数，不用时间游标冒充融合序。

### 3.3 自动化覆盖（摘要）

- `browse_paging_wanted` 四种排除条件；`browse_tail_reached` 边界。
- `splice_browse_page`：去重、历史段末尾、短语行保持最后、越界夹紧。
- `browse_window_total_height_includes_placeholders`、`fill_browse_range_only_touches_placeholders`。
- `browse_paging_end_to_end_with_real_store`：真实 Store 450 条 → 首屏 200 → 滚动续页 400 → 450 且 `has_more=false` → id 无重无漏 → `refresh(false)` 保深度与选中 → `refresh(true)` 回单页。
- `browse_paging_stops_at_max_items_cap`、`keyboard_crosses_page_boundary_and_page_down_prefetches`（含 End）、`cycle_advance_crosses_page_and_wraps_full_window`、`paged_browse_keeps_deep_batch_queue_ids`。

## 4. 仍需真机抽检

滚轮/触控板在占位填充瞬间的手感、半行点选防跳、Alt 轮选在边界、粘贴目标与点选一致；这些无法由单测完全覆盖，发版后按 [INTERACTIONS.md](INTERACTIONS.md) §6 回归。