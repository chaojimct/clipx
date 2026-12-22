# xdoc-gpui

用 [GPUI](https://crates.io/crates/gpui-kit) 渲染文档：`docx` / `markdown` / `pptx` / `xlsx` / `pdf`（单页光栅图），正文文字支持窗口级选区（拖选高亮、双击选词、跨块按阅读序复制）。
结构化数据与命中区间来自 [`xdoc-model`](../xdoc-model)，PDF 页面像素与文本行来自 `xdoc_model::pdf`，本库只负责**画**与**文本选区注册**。

零业务依赖 —— 不碰 IPC、搜索、会话、设置。宿主要提供的只有两样：

1. **配色**：[`DocTheme`]（10 个颜色）
2. **图片解码**：[`ImageProvider`]（三态：Ready / Pending / Failed；PDF 光栅图由本库直接转 `RenderImage`，不需要该接口）

其余排版（字号、行高、缩进、表格网格尺寸、幻灯片标题条）都是组件自身的视觉设计，内置常量。

## 快速开始

```bash
# 打开一个 docx（不需要 FindX，也不需要任何业务后端）
cargo run -p xdoc-gpui --example docx_view -- D:\docs\报告.docx
```

```rust
use xdoc_gpui::{render_docx, DocTheme, NoImages};

let theme = DocTheme::default();
let elements = render_docx(&doc, &hit_ranges, None, &theme, &NoImages);
// elements: Vec<AnyElement>，塞进任意滚动容器
```

## 作为依赖使用（三种方式都支持）

```toml
# 1) 同仓 path 依赖（FindX 自己就是这么用的）
xdoc-gpui = { path = "../xdoc-gpui" }

# 2) git 依赖（跨仓库、不发布也能用）
xdoc-gpui = { git = "https://github.com/chaojimct/findx", rev = "<commit>" }

# 3) crates.io（需要 xdoc-model 与 xdoc-gpui 同时发布）
xdoc-gpui = "0.2"
```

> 版本约束与升级流程见下方 **兼容矩阵与升级流程**。

## GitHub 直接复用（无需发布，现在就能用）

仓库是公开的，所以**别人现在就能用 git 依赖拉这两个 crate**，不需要等 crates.io：

```toml
[dependencies]
# 按 tag 固定（推荐）：可复现，不受 main 后续改动影响
xdoc-model = { git = "https://github.com/chaojimct/findx", tag = "xdoc-v0.2.0", package = "xdoc-model" }
xdoc-gpui  = { git = "https://github.com/chaojimct/findx", tag = "xdoc-v0.2.0", package = "xdoc-gpui" }
```

```toml
# 或者按 commit 固定（最严格）
xdoc-gpui = { git = "https://github.com/chaojimct/findx", rev = "<commit-sha>", package = "xdoc-gpui" }
```

Cargo 会在该仓库的 workspace 里按名字找到这两个成员；`xdoc-gpui` 对 `xdoc-model`、
`findx2-pinyin` 的 path 依赖会在**同一个 checkout 内**解析，所以照常工作。

> 注意：git 依赖会拉取整个仓库快照（含 FindX 应用本体），首次构建会稍慢；
> 这也是最终建议发 crates.io 的原因——发布后用户只下载两个 crate。
> 两种方式可以并存，互不影响。
## 兼容矩阵与升级流程

| xdoc-gpui | gpui-kit | xdoc-model | 使用方 |
|---|---|---|---|
| `0.2.0` | **`=0.9.1`** | `0.2.0` | FindX 2.8.7（App 与库版本**独立**）；新增 PPTX 版式渲染/渐进预览、xlsx 渐进预览与单元格浮层选区、hayro PDF 与文档选区；crates.io + GitHub tag `xdoc-v0.2.0` |
| `0.1.0` | **`=0.9.1`** | `0.1.0` | 早期版本；GitHub tag `xdoc-v0.1.0` |

### 版本策略：库版本独立于 App 版本

可复用库按**自己的语义版本**发布，从 `0.1.0` 起步，不跟 FindX App 的版本号绑定：

| | 版本 | 说明 |
|---|---|---|
| FindX App | `2.8.7` | 安装包/服务版本，bump 频率高 |
| `xdoc-*` / `findx2-pinyin` | `0.2.0` | 库的公共 API 版本；`0.x` 期间 minor 变更可能有破坏性 |

为什么要分开：App 每次发版都会 bump 版本，但库的公共 API 没变；
混在一起会让下游每次无意义地升级依赖，也让"库是否兼容"无从判断。
bump 库版本时同步改三个 manifest（内部依赖的 `version` 也要跟着改，
`check_xdoc_publish.py` 会拦版本漂移）。
### 为什么精确锁版本

公开 API 直接暴露 gpui 类型（`Hsla` / `RenderImage` / `ScrollHandle` /
`UniformListScrollHandle` / `App`）。Rust 把不同版本的同一个类型视为不同类型，
所以版本错开不是"运行期怪问题"，而是**编译错误**：

```
error[E0308]: mismatched types
  expected `Hsla` (gpui-kit 0.9.1)，found `Hsla` (gpui-kit 0.10.0)
```

这是有意设计的 **fail-fast**——比静默画错强。

### 单点适配（升级只改一处）

用到的 gpui 类型集中在 `src/lib.rs` 的 `gpui_compat` 模块里再导出，
渲染器与宿主都只认这一层。宿主的两种写法都安全：

```rust
use xdoc_gpui::gpui_kit::*;            // 直接拿到同一个 gpui-kit crate 实例
use xdoc_gpui::gpui_compat::{Hsla, RenderImage};
assert_eq!(xdoc_gpui::GPUI_KIT_VERSION, "0.9.1");   // 启动时可自检/打日志
```

### 升级 gpui-kit 的清单

1. 改 `crates/xdoc-gpui/Cargo.toml` 的 `gpui-kit = "=X.Y.Z"`（继续精确 pin）
2. 只动 `src/lib.rs::gpui_compat`——类型改名/新增/签名变化都收口在这里
3. `cargo check -p xdoc-gpui --examples`；渲染器内部若有 API 变更（滚动、图片、
   文本高亮）再逐处修
4. **视觉回归**：docx 长文 / 表格 / 幻灯片 / markdown 各截一张图比对新旧
5. bump `xdoc-gpui` 版本（gpui 类型变了就算 breaking，记 major/minor），
   更新上表，通知下游 FindX 同步升级

> 下游想换版本（比如升 0.10）时：`xdoc-gpui` 需跟着发一版；两边的 pin 必须落到同一个
> 版本，否则类型不互通。
## API

| 函数 | 说明 |
|---|---|
| `render_docx(doc, hits, focus, theme, images) -> Vec<AnyElement>` | 整篇 docx（长文建议按块） |
| `render_docx_block(doc, index, hits, theme, images) -> AnyElement` | 单块（配合虚拟滚动） |
| `render_pptx_deck(deck, hits, theme, width, images) -> Vec<AnyElement>` | 幻灯片版式预览：按预览宽 `width` 等比缩放每页卡片，渲染背景/母版装饰/绝对定位形状/图片（裁切/90°旋转/翻转）/表格/组合/文本占位符；文本可选中；备注显示在卡片下方独立块；无 layout 的旧 `.ppt` 页自动回退文字流 |
| `render_pptx_slide(deck, visible_idx, hits, theme, width, images) -> Option<AnyElement>` | 单张可见幻灯片渲染（虚拟滚动用）：`visible_idx` 是 `xdoc_model::pptx::pptx_visible_slide_indices` 下标；`para_idx`/阅读序按页计算，文本 id 以页号高位移，滚动回收后选区顺序稳定；未解析页由宿主用 `pptx_visible_slide_count`/`pptx_total_slide_count` 画占位 |
| `render_pptx(deck, hits, theme) -> Vec<AnyElement>` | 兼容入口：幻灯片按页标题条 + 段落流（无版式回退） |
| `render_sheet(book, theme, selected, vscroll, hscroll, hit_words, popup_close, popup_max_h, on_select_cell) -> AnyElement` | 表格：虚拟滚动 + 选中格 + 命中格子 + 列头菜单；`on_select_cell: Option<Rc<dyn Fn(usize, usize, &mut Window, &mut App)>>` 在单击非拖选时回调（可配合 `TextSelection::has_selection(window, cx)` 避免拖选/已有选区时弹格浮层）；格浮层已 `.occlude()` 不穿透，正文使用 `SelectableStyledText` 独立文档序，可拖选复制并保留命中高亮；单元格渲染前按估算宽度预截断（`fit_sheet_cell_text`）以对齐文本选区索引与可见文本；滚动范围只覆盖 `sheet.rows` 已加载行 |
| `render_sheet_progressive(...)` | 参数同 `render_sheet`；渐进式预览用，滚动范围按 `sheet.total_rows` 展开，首屏未加载行显示「…（未加载行）」占位，后台整表补全并替换 Workbook 后同一滚动位置直接显示真实数据（CSV/TSV 带 `header` 时仍按 `rows.len()` 计算） |
| `render_md(doc, hits, theme) -> Vec<AnyElement>` | 整篇 markdown |
| `render_md_block(doc, ix, hits, theme) -> AnyElement` | 单个 markdown 块 |
| `pdf_page_image(&PdfPage) -> Option<Arc<RenderImage>>` | RGBA 光栅页 → GPUI `RenderImage`（BGRA 转换；宿主缓存它可避免逐帧重编码） |
| `render_pdf_image(image, page_w, page_h, max_w, theme) -> AnyElement` | 用已缓存 `RenderImage` 渲染单页纸张样式（按 `max_w` 等比缩放，放进宿主滚动容器） |
| `render_pdf_page(&PdfPage, max_w, theme) -> AnyElement` | 便捷入口：内部 `pdf_page_image` + `render_pdf_image`（每次调用会转一次 RGBA） |
| `SelectableStyledText::new(id, text, highlights, document_order)` | 可选中、可复制的富文本元素：在 `StyledText` + `HighlightStyle` 行内样式之上注册窗口级 `gpui_kit::base::TextSelection` 参与者；相邻块用 `document_order` 排阅读序，宿主用 `TextSelection::selected_text(window, cx)` / `selected_texts(window, cx)` 取选区文本。docx / Markdown / pptx / xlsx 正文已全部改用它渲染；xlsx 单元格预截断保证选区索引与可见文本一致 |

`hits` 是 `xdoc_model` 的 `plain` 字节区间（`&[Range<usize>]`），由宿主的搜索引擎给出；
本库负责把它映射到块/段落内的文本范围并高亮。

PDF 支持由 `xdoc-gpui` 的默认 feature `pdf` 开启（转发 `xdoc-model/pdf`）；不需要 PDF 时可用
`default-features = false` 裁掉 `hayro` 编译开销。PDF 的翻页按钮、页码、缩放、首页预热属于宿主外壳（如 clipx 的 `PreviewFloat`、FindX 的预览 worker），本库只画单页。

**布局常量**：`SHEET_CELL_W` / `SHEET_GUTTER_W`（表格列宽、行号槽宽）导出，
宿主做"滚动到命中格"时要用它算横向偏移。

## DocTheme 字段

| 字段 | 用途 |
|---|---|
| `text_primary` / `text_secondary` / `text_tertiary` | 正文 / 次要 / 弱化文字 |
| `border` / `border_soft` | 表格外框 / 细分隔线 |
| `surface_raised` | 卡片底（单元格、图片占位背景） |
| `accent` | 链接、列表标记 |
| `hit_bg` / `hit_fg` | 命中底色 / 命中字色 |
| `row_selected` | 表格选中行底色 |

`DocTheme::default()` 是中性的浅色值，方便一行跑起来。

## ImageProvider

```rust
pub enum ImageState {
    Ready(Arc<RenderImage>),  // 已解码，直接贴
    Pending,                  // 后台解码中：画同尺寸占位（避免滚动被大图卡住）
    Failed,                   // 失败/超预算：画占位 + alt 文本
}
pub trait ImageProvider {
    fn image(&self, key: u64, bytes: &[u8]) -> ImageState;

    /// 可选：带裁切/旋转/翻转的图片请求（PPT 图片支持 crop/flipH/flipV/rot）。
    /// 默认忽略变换直接回退 `image`，宿主可覆写以接入真变换。
    fn image_box(
        &self,
        key: u64,
        bytes: &[u8],
        crop: [f32; 4],
        rot_deg: f32,
        flip_h: bool,
        flip_v: bool,
    ) -> ImageState {
        let _ = (crop, rot_deg, flip_h, flip_v);
        self.image(key, bytes)
    }
}
```

`bytes` 是文档里内嵌的原始图片字节（PNG/JPEG/WMF/EMF…），`key` 是解析期算好的内容指纹。
**解码与缓存属于宿主资产**：FindX 有自己的异步解码器、像素预算和 Windows 图元栅格化，
所以这层做成 trait 而不是内置。只想先看排版的话用 [`NoImages`]（全部占位）。

## 不在本库范围

- 预览外壳：文件头、系统版式切换、PDF 翻页/页码/缩放/首页预热、命中编号列表（与宿主搜索/IPC 强耦合）
- 图片解码调度、缓存、EMF→PNG 栅格化（PDF 光栅由 `xdoc-model::pdf` 完成）
- 搜索结果联动、滚动同步到选中行
- 流式文档的分页渲染、文本绕排、图表/SmartArt/公式/动画（`xdoc-model` 也不支持）

## 还原度

渲染口径与 `xdoc-model` 的解析边界一致，详见各模块文档。要点：

- **docx**：标题/粗斜体/下划线/字号颜色/对齐缩进/段前后距/表格/列表/内嵌图片 ✓；分页、文本绕排 ✗
- **markdown**：标题/段落/列表/引用/代码块/表格 ✓
- **pptx**：绝对坐标版式渲染（背景/母版装饰/形状/图片裁切旋转翻转/表格/组合/文本占位符/备注）✓；单页渲染 `render_pptx_slide` 供 `gpui_kit::list` 虚拟滚动（首屏未解析页显示占位卡片）✓；文本可选中 ✓；图表/SmartArt/动画 ✗；无版式的旧 `.ppt` 回退按页文字流
- **xlsx**：虚拟滚动表格 + 命中格 + 合并区 ✓（列头/行号固定）
- **pdf**：按页光栅图（白底纸张 + 细边框，`max_w` 等比缩放，保真还原字体/表格/底色/图片）✓；翻页、缩放与文本层选词/框选高亮由宿主控制（`xdoc_model::pdf::extract_text_lines` 提供归一化文本行/词框）

## 迁移历史

渲染器原在 FindX 的 `findx2-gui-native/src/ui/rich_view.rs`（1055 行）。
抽出时**一行布局代码都没改**，只把两个宿主依赖换成注入：`FindxTokens → DocTheme`、
`async_image → ImageProvider`。FindX 侧现在只剩 130 行薄壳（主题映射 + 图片转发），
对外签名保持不变，调用点零改动。

## 发布流程（crates.io）

三个可复用 crate 构成**发布链**，必须按依赖顺序发：

```text
findx2-pinyin  →  xdoc-model  →  xdoc-gpui
```

`crates.io` 只按 `version` 解析依赖，被依赖方必须先存在。一条命令：

```powershell
powershell -File scripts/publish-xdoc.ps1 -DryRun   # 演练
powershell -File scripts/publish-xdoc.ps1           # 真发（按序 + 自动等索引）
```

**完整发版手册（步骤 / 版本策略 / 失败处置 / gpui-kit 升级 / 验收）见
[`docs/XDOC-RELEASE-RUNBOOK.md`](../../docs/XDOC-RELEASE-RUNBOOK.md)。**
那是对 AI 与维护者都适用的唯一权威流程，本 README 只保留摘要。

要点：库版本独立于 App（当前库 `0.2.0`、App `2.8.7`）；bump 时三个 manifest
的 `version` 与内部依赖 `version` 必须同步；发完打 tag `xdoc-v<libversion>`。