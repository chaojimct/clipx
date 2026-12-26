/* clipx landing — i18n, reveal effects, mockup animation, live download links */
(function () {
  "use strict";

  /* ---------------- i18n ---------------- */
  var I18N = {
    zh: {
      "meta.title": "clipx — 快、轻、悦目的原生剪贴板与输入增强工具",
      "meta.desc": "clipx 是一个快、轻、悦目的原生剪贴板管理器与输入增强工具：Rust + GPUI 原生渲染，呼出不抢焦点，SQLite 本地存储，支持拼音搜索、批量队列、OCR、富文档预览、文件对话框跳转与密码库只读填充。",
      "nav.features": "特性",
      "nav.interaction": "交互",
      "nav.shortcuts": "快捷键",
      "nav.download": "下载",
      "hero.eyebrow": "Windows · macOS · Linux · 开源 MIT",
      "hero.h1a": "剪贴板，",
      "hero.h1b": "快人一步。",
      "hero.lead": "一个快、轻、悦目的原生剪贴板管理器与输入增强工具。热键呼出不抢焦点，拼音模糊搜索即刻命中，批量队列、文档预览、图片 OCR 一应俱全——全部数据留在本机。",
      "hero.cta1": "下载最新版",
      "hero.cta2": "查看源码",
      "hero.meta1": "纯本地 · 无账号 · 无云同步",
      "hero.meta2": "Rust + GPUI 原生渲染",
      "hero.meta3": "SQLite + FTS5 本地存储",
      "mock.search": "jianTieBan",
      "mock.row1m": "终端 · 12 秒前",
      "mock.row2m": "浏览器 · 3 分钟前",
      "mock.row3t": "设计稿截图.png",
      "mock.row3m": "图片 · 2560×1440 · OCR 可搜索",
      "mock.row4t": "季度复盘纪要.docx",
      "mock.row4m": "文档 · 原生渲染 · 文字可选中",
      "mock.row5m": "编辑器 · 5 分钟前",
      "mock.pvhead": "预览 · 文本",
      "mock.pvpill": "置顶",
      "mock.k2": "Ctrl+Enter 全部粘贴",
      "mock.k3": "Tab 预览",
      "mock.k4": "Ctrl+C 复制",
      "mock.f1": "选择",
      "mock.f2": "粘贴",
      "mock.f3": "呼出 / 隐藏",
      "mock.f4": "队列模式",
      "keys.release": "松开即粘贴",
      "chips.1t": "不抢焦点",
      "chips.1d": "呼出即用，前台应用焦点不丢",
      "chips.2t": "零网络依赖",
      "chips.2d": "纯本地 SQLite，数据随目录迁移",
      "chips.3t": "原生渲染",
      "chips.3d": "Rust + GPUI，无 Electron / WebView",
      "chips.4t": "多语言",
      "chips.4d": "简体中文 · 繁體中文 · English",
      "feat.tag": "核心能力",
      "feat.h2": "一个面板，装下你的整个剪贴板",
      "feat.p": "从「刚复制过什么」到「把十条内容按顺序贴进表单」，clipx 把高频输入动作都做顺了。",
      "feat.1t": "无焦点呼出，即打即搜",
      "feat.1d": "热键唤出置顶面板时不夺走前台应用焦点；支持全拼、首字母、次读音与模糊音（z/zh、an/ang…），中文搜索一次命中。",
      "feat.2t": "文本 · 图片 · 文件，全采集",
      "feat.2d": "文本、HTML 富文本、图片与文件列表统一入库，blake3 去重，键集分页 + FTS5，万条历史依旧流畅。",
      "feat.3t": "文档与图片原生预览",
      "feat.3d": "Word / Excel / PowerPoint / Markdown / PDF 原生渲染、可拖选复制；图片 OCR 行词框选、二维码本地识别。",
      "feat.4t": "批量队列 FIFO / LIFO",
      "feat.4d": "Alt+/ 一键切换队列模式，Ctrl+Enter 按序贴完全部；桌面悬浮队列环显示条数与下一条。",
      "feat.5t": "行内补全与光标跟随",
      "feat.5d": "在输入位置就地补全剪贴板与短语，Tab 上屏；TSF 真实光标定位 + 150ms 平滑跟随，多屏混合 DPI 不跑偏。",
      "feat.6t": "资源管理器深度集成",
      "feat.6d": "空格快速预览、右侧预览窗格插件、Everything / FindX 快速查找，以及 Ctrl+G 文件对话框跳转。",
      "feat.7t": "密码库只读填充",
      "feat.7d": "可选接入 Bitwarden / Vaultwarden：主密码与会话只在内存，Windows Hello / Touch ID 快速解锁，不建库不落盘。",
      "feat.8t": "多语言与新手引导",
      "feat.8d": "简体中文 / 繁體中文 / English 随时切换；首次安装与升级后分步引导功能，并当场帮你选好关键配置。",
      "inter.tag": "新交互 · R2 延伸",
      "inter.h2": "按住功能键，方向键选起来",
      "inter.p": "面板呼出后不用离开手位：按住呼出时的功能键，上下选、左右翻，松开直接粘贴——带功能键的方向键被面板整体吞掉，绝不会穿透给系统。",
      "inter.s1t": "呼出面板",
      "inter.s1d": "Alt + ` / Ctrl + ` / Win + V，呼出时的功能键继续按住",
      "inter.s2t": "方向键导航",
      "inter.s2d": "↑↓ 上下选择 · ←→ 左右翻页（多文件预览逐文件切换）",
      "inter.s3t": "松开功能键 = 粘贴",
      "inter.s3d": "导航即算轮选过，松开功能键直接粘贴当前条并关窗",
      "inter.release": "松开 = 粘贴",
      "inter.link": "查看交互规格 →",
      "sc.tag": "快捷键",
      "sc.h2": "记住这几个，就够了",
      "sc.p": "全部键位都可以在设置里重新录制；完整路由规则见 docs/KEYMAP.md。",
      "sc.1t": "呼出 / 隐藏主面板",
      "sc.1d": "可改 Alt+` 或接管 Win+V",
      "sc.2t": "上下选择条目",
      "sc.2d": "Enter 粘贴并关窗",
      "sc.3t": "多文件预览切文件 / 翻页",
      "sc.3d": "或 PgUp / PgDn",
      "sc.4t": "按住功能键 + 方向键",
      "sc.4d": "松开功能键直接粘贴",
      "sc.4k": "Alt + ↑↓←→",
      "sc.5t": "连点呼出键轮选，松手粘贴",
      "sc.5d": "Alt / Ctrl / Win 呼出均适用",
      "sc.5k": "连点 ` + 松手",
      "sc.6t": "批量粘贴全部并清空队列",
      "sc.6d": "按当前队列顺序",
      "sc.7t": "全局切换 普通 / FIFO / LIFO",
      "sc.7d": "实时显示队列 HUD",
      "sc.8t": "全局批量粘贴队列",
      "sc.8d": "任何应用里都能触发",
      "sc.9t": "文件对话框跳转",
      "sc.9d": "收藏 / 最近文件夹 + 模糊搜索",
      "sc.10t": "资源管理器空格预览",
      "sc.10d": "再按空格或 Esc 关闭",
      "sc.10k": "Space",
      "dl.tag": "下载",
      "dl.h2": "选择你的平台，三十秒开始使用",
      "dl.p": "全部产物由 GitHub Actions 从源码构建；当前最新版本 v{ver}，完整历史见 Release 页面。",
      "dl.win": "主力平台，全部功能可用。推荐安装版；也可选免安装的便携版。",
      "dl.win1": "安装版",
      "dl.win2": "便携版（解压即用）",
      "dl.mac": "核心链路可用（ad-hoc 签名，未公证）。首次需右键打开并在系统设置里授予辅助功能权限。",
      "dl.mac1": "磁盘映像",
      "dl.linux": "目前为构建骨架：纯 Rust 部分三平台通过编译与测试，桌面后端待落地。",
      "dl.linux1": "压缩包",
      "dl.linux2": "Debian 包",
      "dl.foot": "首次启动即进入新手引导：选语言、定热键、配粘贴方式与主题，几步搞定。",
      "dl.more": "全部版本与更新日志 →",
      "foot.tagline": "快、轻、悦目的原生剪贴板管理器与输入增强工具。用 Rust + GPUI 写得又快又好看。",
      "foot.releases": "版本发布",
      "foot.changelog": "更新日志",
      "foot.arch": "架构文档",
      "foot.issues": "问题反馈",
      "foot.built": "Built with Rust & GPUI · Windows · macOS · Linux"
    },
    en: {
      "meta.title": "clipx — a fast, light, native clipboard manager & input enhancer",
      "meta.desc": "clipx is a fast, lightweight native clipboard manager and input enhancer built with Rust + GPUI. A focus-stealing-free popup, fuzzy pinyin search, batch queues, OCR and rich document previews — all stored locally.",
      "nav.features": "Features",
      "nav.interaction": "Interaction",
      "nav.shortcuts": "Shortcuts",
      "nav.download": "Download",
      "hero.eyebrow": "Windows · macOS · Linux · MIT",
      "hero.h1a": "Clipboard,",
      "hero.h1b": "at the speed of thought.",
      "hero.lead": "A fast, lightweight and handsome native clipboard manager & input enhancer. Summon it with a hotkey without stealing focus, search with fuzzy pinyin, queue batches, preview documents and OCR images — everything stays on your machine.",
      "hero.cta1": "Download latest",
      "hero.cta2": "View source",
      "hero.meta1": "Local-first · no account · no cloud",
      "hero.meta2": "Rust + GPUI native rendering",
      "hero.meta3": "SQLite + FTS5 storage",
      "mock.search": "jiantieban",
      "mock.row1m": "Terminal · 12s ago",
      "mock.row2m": "Browser · 3m ago",
      "mock.row3t": "design-shot.png",
      "mock.row3m": "Image · 2560×1440 · OCR searchable",
      "mock.row4t": "Q4-retro-notes.docx",
      "mock.row4m": "Document · native preview · selectable",
      "mock.row5m": "Editor · 5m ago",
      "mock.pvhead": "Preview · Text",
      "mock.pvpill": "Pinned",
      "mock.k2": "Ctrl+Enter paste all",
      "mock.k3": "Tab preview",
      "mock.k4": "Ctrl+C copy",
      "mock.f1": "Select",
      "mock.f2": "Paste",
      "mock.f3": "Show / hide",
      "mock.f4": "Queue mode",
      "keys.release": "Release to paste",
      "chips.1t": "Never steals focus",
      "chips.1d": "Summon, type, paste — your app stays focused",
      "chips.2t": "Zero network",
      "chips.2d": "Local SQLite; move data with the folder",
      "chips.3t": "Native rendering",
      "chips.3d": "Rust + GPUI, no Electron / WebView",
      "chips.4t": "Multilingual",
      "chips.4d": "简体中文 · 繁體中文 · English",
      "feat.tag": "Capabilities",
      "feat.h2": "One panel for your entire clipboard",
      "feat.p": "From “what did I just copy?” to pasting ten items into a form in order — clipx makes everyday input work feel effortless.",
      "feat.1t": "Summon without stealing focus",
      "feat.1d": "The hotkey opens an always-on-top panel while the foreground app keeps focus. Full pinyin, initials, secondary readings and fuzzy sounds (z/zh, an/ang…) are built in.",
      "feat.2t": "Text, images and files — all captured",
      "feat.2d": "Plain text, rich HTML, images and file lists go into one store with blake3 dedup, keyset pagination and FTS5 — smooth even with 10,000+ items.",
      "feat.3t": "Native document & image preview",
      "feat.3d": "Word, Excel, PowerPoint, Markdown and PDF rendered natively with selectable text; OCR line/word boxes and offline QR decoding for images.",
      "feat.4t": "Batch queues: FIFO / LIFO",
      "feat.4d": "Alt+/ toggles queue mode; Ctrl+Enter pastes everything in order. The floating queue ring shows the count and what's next.",
      "feat.5t": "Inline completion & caret following",
      "feat.5d": "Inline suggestions right at the caret, Tab to accept. True TSF caret location with 150ms smooth following across mixed-DPI monitors.",
      "feat.6t": "Deep Explorer integration",
      "feat.6d": "Space quick-look preview, a preview-pane plugin, Everything / FindX quick find, and Ctrl+G file-dialog jump.",
      "feat.7t": "Read-only vault fill",
      "feat.7d": "Optional Bitwarden / Vaultwarden integration: master password and session stay in memory only, with Windows Hello / Touch ID unlock. No database, no plaintext on disk.",
      "feat.8t": "Multilingual & onboarding",
      "feat.8d": "简体中文 / 繁體中文 / English switchable anytime. First-run and post-upgrade onboarding walks through key features and key settings.",
      "inter.tag": "New interaction · R2 extension",
      "inter.h2": "Hold the modifier, steer with arrow keys",
      "inter.p": "Once the panel is open your hand never leaves home row: hold the modifier you summoned with, pick up/down or page left/right, then release to paste. Arrow keys pressed with the modifier are swallowed by the panel — they never leak to the system.",
      "inter.s1t": "Summon the panel",
      "inter.s1d": "Alt + ` / Ctrl + ` / Win + V — keep the modifier held",
      "inter.s2t": "Arrow-key navigation",
      "inter.s2d": "↑↓ moves selection · ←→ pages (or switches files in multi-file preview)",
      "inter.s3t": "Release the modifier = paste",
      "inter.s3d": "Navigating counts as cycling, so releasing the modifier pastes the current item and closes the panel",
      "inter.release": "Release = paste",
      "inter.link": "Read the interaction spec →",
      "sc.tag": "Shortcuts",
      "sc.h2": "Remember these and you're set",
      "sc.p": "Every shortcut can be re-recorded in Settings; see docs/KEYMAP.md for the full routing rules.",
      "sc.1t": "Show / hide the main panel",
      "sc.1d": "Remappable to Alt+` or take over Win+V",
      "sc.2t": "Select items up / down",
      "sc.2d": "Enter pastes and closes",
      "sc.3t": "Multi-file preview: switch file / page",
      "sc.3d": "Or PgUp / PgDn",
      "sc.4t": "Hold modifier + arrow keys",
      "sc.4d": "Release the modifier to paste",
      "sc.4k": "Alt + ↑↓←→",
      "sc.5t": "Tap the summon key to cycle, release to paste",
      "sc.5d": "Works with Alt / Ctrl / Win summon",
      "sc.5k": "tap ` + release",
      "sc.6t": "Paste the whole queue and clear it",
      "sc.6d": "In current queue order",
      "sc.7t": "Global toggle Normal / FIFO / LIFO",
      "sc.7d": "Shows the queue HUD instantly",
      "sc.8t": "Global paste-queue-All",
      "sc.8d": "Works in any application",
      "sc.9t": "File dialog jump",
      "sc.9d": "Favourite / recent folders + fuzzy search",
      "sc.10t": "Explorer Space preview",
      "sc.10d": "Press Space or Esc again to close",
      "sc.10k": "Space",
      "dl.tag": "Download",
      "dl.h2": "Pick your platform, start in 30 seconds",
      "dl.p": "Every artifact is built from source by GitHub Actions. Latest version is v{ver}; full history lives on the Releases page.",
      "dl.win": "Primary platform with every feature. Installer recommended; the portable zip is also available.",
      "dl.win1": "Installer",
      "dl.win2": "Portable (unzip & run)",
      "dl.mac": "Core features available (ad-hoc signed, not notarized). Right-click → Open the first time and grant Accessibility permission in System Settings.",
      "dl.mac1": "Disk image",
      "dl.linux": "Build skeleton for now: the pure-Rust parts compile and pass CI on all three platforms; desktop backends are pending.",
      "dl.linux1": "Tarball",
      "dl.linux2": "Debian package",
      "dl.foot": "First launch opens the onboarding wizard: pick language, hotkey, paste behaviour and theme in a few steps.",
      "dl.more": "All releases & changelog →",
      "foot.tagline": "A fast, light and handsome native clipboard manager & input enhancer, built with Rust + GPUI.",
      "foot.releases": "Releases",
      "foot.changelog": "Changelog",
      "foot.arch": "Architecture",
      "foot.issues": "Issues",
      "foot.built": "Built with Rust & GPUI · Windows · macOS · Linux"
    }
  };

  var state = {
    lang: "zh",
    version: "0.10.50",
    assets: []
  };

  function dict() { return I18N[state.lang] || I18N.zh; }

  function t(key) {
    var v = dict()[key];
    if (v == null) v = I18N.zh[key];
    if (v == null) return null;
    return v.replace("{ver}", state.version);
  }

  function applyLang(lang) {
    state.lang = lang === "en" ? "en" : "zh";
    document.documentElement.lang = state.lang === "en" ? "en" : "zh-CN";
    try { localStorage.setItem("clipx.lang", state.lang); } catch (e) {}
    var d = dict();
    document.querySelectorAll("[data-i18n]").forEach(function (el) {
      var key = el.getAttribute("data-i18n");
      var val = d[key];
      if (val == null) val = I18N.zh[key];
      if (val == null) return;
      el.textContent = val.replace("{ver}", state.version);
    });
    var titleEl = document.querySelector('meta[name="description"]');
    if (titleEl && d["meta.desc"]) titleEl.setAttribute("content", d["meta.desc"]);
    if (d["meta.title"]) document.title = d["meta.title"];
    document.querySelectorAll(".lang-switch button").forEach(function (b) {
      b.classList.toggle("active", b.getAttribute("data-lang") === state.lang);
    });
  }

  function initLang() {
    var saved = null;
    try { saved = localStorage.getItem("clipx.lang"); } catch (e) {}
    if (!saved) {
      var nav = (navigator.language || "zh").toLowerCase();
      saved = nav.indexOf("zh") === 0 ? "zh" : "en";
    }
    applyLang(saved);
    document.querySelectorAll(".lang-switch button").forEach(function (b) {
      b.addEventListener("click", function () { applyLang(b.getAttribute("data-lang")); });
    });
  }

  /* ---------------- reveal on scroll ---------------- */
  function initReveal() {
    var els = document.querySelectorAll(".reveal");
    if (!("IntersectionObserver" in window)) {
      els.forEach(function (el) { el.classList.add("in"); });
      return;
    }
    var io = new IntersectionObserver(function (entries) {
      entries.forEach(function (en) {
        if (en.isIntersecting) {
          en.target.classList.add("in");
          io.unobserve(en.target);
        }
      });
    }, { threshold: 0.12 });
    els.forEach(function (el) { io.observe(el); });
  }

  /* ---------------- card spotlight ---------------- */
  function initCards() {
    document.querySelectorAll(".card").forEach(function (c) {
      c.addEventListener("mousemove", function (e) {
        var r = c.getBoundingClientRect();
        c.style.setProperty("--mx", (e.clientX - r.left) + "px");
        c.style.setProperty("--my", (e.clientY - r.top) + "px");
      });
    });
  }

  /* ---------------- mockup: cycle selected row ---------------- */
  function initMockup() {
    var rows = Array.prototype.slice.call(document.querySelectorAll(".win-list .row"));
    if (rows.length < 2) return;
    if (window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    var idx = 0;
    setInterval(function () {
      rows[idx].classList.remove("active");
      idx = (idx + 1) % rows.length;
      rows[idx].classList.add("active");
    }, 2200);
  }

  /* ---------------- keypad demo ---------------- */
  function initKeypad() {
    var pad = document.querySelector(".keys-pad");
    if (!pad) return;
    if (window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    var mod = pad.querySelector('[data-key="mod"]');
    var release = pad.querySelector('[data-key="release"]');
    var arrows = Array.prototype.slice.call(pad.querySelectorAll(".key:not(.mod):not([data-key='release'])"));
    var step = 0;
    var seq = [0, 1, 2, 3, 1, 2, 0, 3]; // arrow indices
    function tick() {
      mod.classList.remove("lit-mod");
      arrows.forEach(function (a) { a.classList.remove("lit"); });
      release.classList.remove("lit");
      var phase = step % (seq.length + 2);
      if (phase === 0) {
        mod.classList.add("lit-mod");
      } else if (phase <= seq.length) {
        mod.classList.add("lit-mod");
        arrows[seq[phase - 1]].classList.add("lit");
      } else {
        release.classList.add("lit");
      }
      step++;
    }
    tick();
    setInterval(tick, 680);
  }

  /* ---------------- live release assets ---------------- */
  function pickAsset(assets, suffix) {
    for (var i = 0; i < assets.length; i++) {
      if (assets[i].name.toLowerCase().indexOf(suffix) >= 0) return assets[i];
    }
    return null;
  }

  function wireAssets(assets, version) {
    var map = {
      setup: ["dl-win-setup", "-setup.exe"],
      portable: ["dl-win-portable", "portable.zip"],
      macos: ["dl-mac-dmg", ".dmg"],
      linux: ["dl-linux-tar", "linux-x64.tar.gz"],
      deb: ["dl-linux-deb", ".deb"]
    };
    Object.keys(map).forEach(function (key) {
      var hit = pickAsset(assets, map[key][1]);
      if (!hit) return;
      var link = document.getElementById(map[key][0]);
      if (link) link.setAttribute("href", hit.browser_download_url);
      document.querySelectorAll('[data-asset="' + key + '"]').forEach(function (el) {
        el.textContent = hit.name;
      });
    });
    if (version) {
      state.version = version;
      document.querySelectorAll(".eyebrow b").forEach(function (el) { el.textContent = "v" + version; });
      applyLang(state.lang);
    }
  }

  function initLatestRelease() {
    if (!window.fetch) return;
    fetch("https://api.github.com/repos/chaojimct/clipx/releases/latest", { headers: { Accept: "application/vnd.github+json" } })
      .then(function (r) { return r.ok ? r.json() : null; })
      .then(function (rel) {
        if (!rel || !rel.assets) return;
        var ver = (rel.tag_name || "").replace(/^v/, "");
        wireAssets(rel.assets, ver || null);
      })
      .catch(function () { /* keep static fallbacks */ });
  }

  document.addEventListener("DOMContentLoaded", function () {
    initLang();
    initReveal();
    initCards();
    initMockup();
    initKeypad();
    initLatestRelease();
  });
})();