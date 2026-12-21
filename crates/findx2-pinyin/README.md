# findx2-pinyin

拼音字母表（**全仓唯一实现**）。

把 CJK 字符换算成 **纯 ASCII** 拼音，并提供音节切分与模糊音——内容索引、命中定位、
GUI 预览三处共用同一份口径，避免"同一份字母表多个副本各自漂移"。

## 为什么需要它

`pinyin` crate 的 `plain()` 对 ü 返回 **`lü`**（U+00FC），而用户键盘打不出 ü，
查询输入是 ASCII 的 `lv`（`split_pinyin_query("lvzheng") → ["lv","zheng"]`）。
两边口径不一致时：

- 索引里存 `lü zheng`，查询找 `lv` → **绿/女/吕/律/率/旅/铝/略 全族拼音搜不到**
- 命中定位拿不到区间 → 摘要没有热标记、文档预览没有高亮
- 而 `马/春/田` 这类纯 ASCII 拼音却正常 → 表现为"有的拼音能用有的不能"

所以归一化收敛到**唯一出口**：`pinyin_of()` → `plain_ascii()`，
把 `plain()` 里带 ü 的四个音节映射成 ASCII：

| plain() | 归一化 |
|---|---|
| `lü` | `lv` |
| `lüe` | `lve` |
| `nü` | `nv` |
| `nüe` | `nve` |

## API

```rust
use findx2_pinyin::{pinyin_of, pinyin_texts, split_pinyin_query, plain_ascii};

pinyin_of('绿');                        // Some(("lv", 'l'))
pinyin_texts("绿证");                   // ("lz", "lv zheng")
split_pinyin_query("lvzheng");          // Some((["lv","zheng"], ""))
plain_ascii("lü");                      // "lv"
```

| 函数 | 说明 |
|---|---|
| `pinyin_of(ch)` | 单字 → `(全拼, 首字母)`；非 CJK 返回 `None` |
| `pinyin_texts(text)` | 文本 → `(首字母全文, 全拼全文)` |
| `full_text(chars)` / `initials_text(chars)` | 按字序序列生成索引文本（分块直连首字母） |
| `split_pinyin_query(q)` | 连写全拼 → `(音节头, 尾音节前缀)`，用于短语查询与命中对齐 |
| `is_pinyin_syllable` / `fuzzy_variants` | 音节判定与模糊音扩展 |
| `plain_ascii` | **归一化唯一出口**（索引与查询都必须经过它） |

## 依赖

只依赖 `pinyin` crate。无 IO、无索引、无 UI 依赖，所以内容索引与 GUI 都能用。

## 测试锁定的契约

- `umlaut_syllables_are_ascii`：ü 族音节必须是 ASCII
- `index_tokens_match_query_syllables`：索引写入的 token 必须等于查询切分结果
- `initials_ignore_umlaut`：首字母不受 ü 影响

改动这套映射 = 全仓行为变更，务必跑一遍 `findx2-content` 与 `xdoc-model` 的测试。
