# xdoc-model

文档格式解析与版式模型。**零 UI 依赖**，可被任何项目复用。

它只回答两个问题：

1. **这个文件里有什么？** — 结构 + 样式 + 文本 + 内嵌图片字节
2. **某个查询词落在哪些字节区间？** — 字面命中 / 拼音对齐命中的精确 `Range<usize>`

结构化文档只产出模型与文本，渲染交给调用方：画成 GPUI、HTML、纯文本都行；
PDF 额外提供跨平台页面光栅（纯 Rust `hayro`），产出 RGBA 像素 / PNG，不绑定任何 UI。

## 为什么单独成库

原先这些解析器散落在 GUI 里（6000+ 行），一边想复用就不得不把整套 GPUI/后端拖进来。
抽出来之后：

- **GUI 只剩渲染**（`rich_view`）和业务编排，解析/命中逻辑一份
- 别的项目 `path = "../xdoc-model"` 或 crates.io 直接引，`default-features = false` 还能只挑需要的格式
- 消灭「同一份格式知识存在两份实现」的隐患。历史上三份拼音字母表各自漂移，
  导致 ü 音节（绿/女/吕…）的拼音搜索和预览高亮全废——同类问题在这个库里不会再出现

## 支持矩阵

| 格式 | 结构化模型 | 文本摘录 | 说明 |
|------|:---:|:---:|------|
| `docx` | ✅ | — | 标题/粗斜体/下划线/字号颜色/对齐缩进/段前后距/表格/列表/内嵌图片 |
| `doc`（legacy） | ✅ | — | rwml 直读，不启动 Word |
| `xlsx` / `xlsm` | ✅ | — | 单元格/公式文本/合并区/首屏快照 + 全量两阶段 |
| `xls` | ✅ | — | calamine |
| `pptx` | ✅ | — | master/layout 继承、绝对坐标形状/图片/表格/组合；`parse_fast(path, max_slides)` 首屏只解析前几页（`Deck::truncated` / `Deck::total_slides`，`FAST_PREVIEW_SLIDES = 3`），`parse` 补全完整 Deck；`pptx_visible_slide_indices/count`、`pptx_total_slide_count` 供虚拟滚动/占位 |
| `ppt`（legacy） | ✅ | — | CFB + 二进制解析 |
| `md` / `markdown` | ✅ | — | 块模型 |
| `csv` / `tsv` | ✅ | — | → 统一成 `Workbook` 表格模型 |
| `odt` / `ott` | ✅ | — | ODF 文本 → `DocxDoc`（标题层级/列表/表格/行内样式） |
| `ods` / `ots` | ✅ | — | ODF 表格 → `Workbook`（合并区、列/行重复夹取） |
| `odp` / `otp` | ✅ | — | ODF 演示 → `Deck`（绝对坐标文本框） |
| `msg` | ✅ | — | Outlook 邮件 → `MailDoc`（主题/发件人/收件人/时间/正文/附件名） |
| `rtf` | — | ✅ | 文本摘录（跳过 `\pict` 等对象） |
| `pdf` | ✅（文本层 `extract_text_lines`） | ✅（文本由内容索引管线） | **跨平台页面光栅**（`hayro`，RGBA + PNG，可缓存 `PdfDocument` 连续翻页）+ **归一化文本层**（`PdfTextLine`/`PdfTextWord`，供预览选词/框选/复制）；未嵌入的 CJK 字体按需回退系统字体 |

本库**不做**：分页/文本绕排、图表/SmartArt/公式/动画、epub、压缩包内嵌（另有 archive 库）、OCR；
邮件的 RTF 压缩正文（LZFu）也只取纯文本/HTML 兜底，不解压。

> 文本摘录层刻意**不收** `docx/xlsx/pptx`：它们已经有结构化模型，
> 再写一套 zip+XML 抽取就是第二实现，两套解析对同一文件可能给出不同文本，
> 造成「预览看得到、搜索搜不到」。所以 `extract::load_text` 现在只做 RTF。

## feature 开关

```toml
[dependencies]
xdoc-model = { version = "*", default-features = false, features = ["docx", "pinyin"] }
```

| feature | 引入的依赖 | 能力 |
|---|---|---|
| `docx`（默认） | rdocx / rdocx-oxml / rwml / zip / image | docx + legacy doc |
| `xlsx`（默认） | calamine / zip | xlsx/xlsm/xls |
| `pptx`（默认） | zip / image / cfb | pptx + legacy ppt |
| `markdown`（默认） | pulldown-cmark | md |
| `csv`（默认） | —（复用 `xlsx` 的模型） | csv/tsv |
| `odf`（默认） | zip | odt/ods/odp（复用三套模型） |
| `msg`（默认） | cfb | Outlook .msg |
| `text`（默认） | — | RTF 文本摘录 |
| `pdf`（默认） | hayro / image(png) | PDF 页面光栅（纯 Rust，无原生动态库） |
| `pinyin`（默认） | findx2-pinyin | 拼音命中定位 |

基础依赖只有 `quick-xml` 和 `encoding_rs`（体积很小）。

## 用法

```rust
use xdoc_model::{parse_structured, ParsedDoc, extract};

// 一行拿到结构化模型（按扩展名自动分派）
if let Some(doc) = parse_structured(std::path::Path::new("report.docx")) {
    match doc {
        ParsedDoc::Docx(docx) => {
            for block in &docx.blocks { /* 画你的 UI */ }
            // 命中定位：返回文档 plain 文本里的字节区间
            let hits = xdoc_model::docx::match_hits_multi(&docx.plain, &["季度".into()]);
            for range in hits { /* 高亮 docx.plain[range] */ }
        }
        ParsedDoc::Xlsx(book) => { /* sheets → rows → cells */ }
        ParsedDoc::Pptx(deck)  => { /* slides → shapes */ }
        ParsedDoc::Markdown(md) => { /* blocks */ }
        ParsedDoc::Mail(mail)     => { /* 主题/发件人/正文；mail.to_docx() 可复用块渲染 */ }
    }
}

// 只想要文本（RTF 等无结构化模型的格式）
let text = extract::load_text(std::path::Path::new("letter.rtf"), "rtf")?;

// PDF 页面光栅与文本层（跨平台，无原生依赖；连续翻页时先建 PdfDocument 复用解析结果）
use xdoc_model::pdf::{PdfDocument, DEFAULT_MAX_EDGE};
let pdf = PdfDocument::load(std::path::Path::new("report.pdf"))?;
let page = pdf.render_page(0, DEFAULT_MAX_EDGE)?; // RGBA8，白底
let png: Vec<u8> = page.to_png()?;                // worker / IPC 场景可直接传 PNG
let lines = pdf.extract_text_lines(0)?;           // 归一化文本行/词框（x/y/w/h ∈ 0..=1）
// 兼容旧调用方：extract::pdf_page(path, page, max_edge) -> (png, count, w_pt, h_pt)
```

### PDF 光栅说明

- 后端为纯 Rust [`hayro`](https://crates.io/crates/hayro)（Apache-2.0 / MIT），Windows / macOS / Linux 同一份代码，不再需要随包分发 `pdfium.dll` / `.dylib` / `.so`。
- `PdfDocument` 只读一次文件并解析页树，可跨线程 `Send + Sync`，适合宿主在预览 worker 里缓存后连续渲染多页；`render_page(path, idx, edge)` 是单页便捷入口。
- 渲染长边夹在 `200..=3072`（默认 1600），限制单页像素上限，损坏/加密/异常 PDF 返回 `Err` 而不是 panic。
- 内嵌字体会被直接解析；未嵌入的 CJK 字体（如 `STSong-Light`）按需加载系统回退字体（Windows 优先微软雅黑，macOS PingFang，Linux Noto CJK / WenQuanYi），也可用环境变量 `XDOC_PDF_FALLBACK_FONT=/path/to/font.ttc#0` 指定。
- **文本层**：`PdfDocument::extract_text_lines(page_index) -> Result<Vec<PdfTextLine>, String>` 复用 `hayro` 的文本绘制回调收集字形位置，按页宽高归一化到 `0..=1`，行内按阅读序合并为 `PdfTextWord { text, x, y, w, h }`，行结构为 `PdfTextLine { text, x, y, w, h, words }`；损坏/异常 PDF 返回 `Err` 不 panic。宿主（clipx / FindX）用它实现 PDF 预览双击选词、框选按阅读序高亮与「复制选区」，无需另接 OCR 或 `pdf-extract` 坐标。
- 命令行验证：`cargo run -p xdoc-model --example pdf_render -- input.pdf out.png [page=0] [max_edge=1600]`。

### 命中定位为什么在库里

预览高亮、搜索结果摘要、PDF 框选都需要「查询词 → 文档字节区间」，
而且必须和索引侧**同一套字母表**（尤其拼音：`lvzheng` ↔ 绿证）。
这条链路放在库里，两边就不可能漂移。

## 线程与隔离

解析/光栅是**同步 CPU 活**（docx 约 90ms，大 xlsx 整表十几秒，大 pptx 完整解析约 1s 量级但 `parse_fast` 只解析前几页立即返回，PDF 单页光栅约 50–200ms）。
调用方自行决定放哪个线程 / 是否放进子进程；渐进预览先用 `parse_fast` 出首屏，再在后台调用完整
`parse_full` / `parse` 补全。FindX 把 RTF+PDF 放进独立 worker 进程，
是为了解析卡死时不冻 UI——那层壳属于宿主，不属于本库；`hayro` 本身无原生状态，
不会像旧 `pdfium` 那样存在进程级线程安全/多线程挂起问题。

## 还原度边界

各模块文档里写明了实测口径（什么还原、什么降级）。改动解析器时请同步更新那一段，
并在 `tests/` 里留公开 fixture——否则「看起来支持」会变成长期错觉。
## 发布

本 crate 是发布链的中间环节：`findx2-pinyin → xdoc-model → xdoc-gpui`。
发布请用仓库根目录的脚本（含静态校验与顺序保障）：

```powershell
powershell -ExecutionPolicy Bypass -File scripts/publish-xdoc.ps1 -DryRun
```

细节见 `crates/xdoc-gpui/README.md` 的「发布流程」一节。