#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod bw_pack;
mod explorer_quickfind;
mod explorer_shell;
mod filejump;
mod hello;
mod inline;
mod keyboard_hook;
mod legacy_wpf;
mod link_meta;
mod sys_notify;
mod logic;
mod mouse_hook;
#[cfg(feature = "ocr-rapid")]
mod ocr_pack;
mod paste;
mod plugin;
mod plugin_win;
mod policy;
mod preview_rendition;
mod settings;
mod settings_win;
mod section;
#[cfg(windows)]
mod system_history;
#[cfg(windows)]
mod tsf_activate;
#[cfg(windows)]
mod tsf_caret;
#[cfg(windows)]
mod tsf_inject;
mod update;
mod ux_status;
mod vault_dialog;
mod vault_fill;
mod vault_inline;
mod gpui_popup;
mod win_popup;
#[cfg(windows)]
mod wic;
mod wpf_import;

use std::sync::mpsc;

use anyhow::{Context, Result};

use clipx_core::event::ClipEvent;
use clipx_core::{ClipboardGate, EntryKind, NewEntry};
use clipx_ocr::OcrQueue;
use clipx_store::{InsertOutcome, Store, StoreLimits};

use logic::{AppEvt, MenuAction};
use settings::{Hotkey, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};

slint::include_modules!();

/// 热键目标（WPF 三组全局热键 + 可选 Win+V 替换 + 批量切换 + Vault 自动填充）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyKind {
    Clip,
    FileJump,
    Batch,
    Vault,
}

/// 一组待注册热键（设置保存后经通道热更新）。
#[derive(Debug, Clone)]
pub struct HotkeySet {
    pub entries: Vec<(Hotkey, HotkeyKind)>,
}

pub fn hotkeys_from_settings(s: &settings::Settings) -> HotkeySet {
    let mut entries = vec![
        (s.hotkey, HotkeyKind::Clip),
        (s.filejump_hotkey, HotkeyKind::FileJump),
        (s.batch_hotkey, HotkeyKind::Batch),
    ];
    // 密码库默认关闭：关则不注册 Ctrl+Alt+L（热键留给别的程序，误按也无反应）。
    if s.vault_enabled {
        entries.push((s.vault_hotkey, HotkeyKind::Vault));
    }
    if s.replace_win_v {
        // Win+V 由键盘钩子拦截并注入 Win KeyUp，不再 RegisterHotKey（避免闪开始菜单）
    }
    HotkeySet { entries }
}

/// 虚键码 → global-hotkey Code（常用全集；Caps 修饰/生僻键返回 None 跳过）。
pub fn vk_to_code(vk: u32) -> Option<global_hotkey::hotkey::Code> {
    use global_hotkey::hotkey::Code::*;
    Some(match vk {
        0x08 => Backspace,
        0x09 => Tab,
        0x0D => Enter,
        0x1B => Escape,
        0x20 => Space,
        0x21 => PageUp,
        0x22 => PageDown,
        0x23 => End,
        0x24 => Home,
        0x25 => ArrowLeft,
        0x26 => ArrowUp,
        0x27 => ArrowRight,
        0x28 => ArrowDown,
        0x2C => PrintScreen,
        0x2D => Insert,
        0x2E => Delete,
        0x30 => Digit0,
        0x31 => Digit1,
        0x32 => Digit2,
        0x33 => Digit3,
        0x34 => Digit4,
        0x35 => Digit5,
        0x36 => Digit6,
        0x37 => Digit7,
        0x38 => Digit8,
        0x39 => Digit9,
        0x41 => KeyA,
        0x42 => KeyB,
        0x43 => KeyC,
        0x44 => KeyD,
        0x45 => KeyE,
        0x46 => KeyF,
        0x47 => KeyG,
        0x48 => KeyH,
        0x49 => KeyI,
        0x4A => KeyJ,
        0x4B => KeyK,
        0x4C => KeyL,
        0x4D => KeyM,
        0x4E => KeyN,
        0x4F => KeyO,
        0x50 => KeyP,
        0x51 => KeyQ,
        0x52 => KeyR,
        0x53 => KeyS,
        0x54 => KeyT,
        0x55 => KeyU,
        0x56 => KeyV,
        0x57 => KeyW,
        0x58 => KeyX,
        0x59 => KeyY,
        0x5A => KeyZ,
        0x60 => Numpad0,
        0x61 => Numpad1,
        0x62 => Numpad2,
        0x63 => Numpad3,
        0x64 => Numpad4,
        0x65 => Numpad5,
        0x66 => Numpad6,
        0x67 => Numpad7,
        0x68 => Numpad8,
        0x69 => Numpad9,
        0x70 => F1,
        0x71 => F2,
        0x72 => F3,
        0x73 => F4,
        0x74 => F5,
        0x75 => F6,
        0x76 => F7,
        0x77 => F8,
        0x78 => F9,
        0x79 => F10,
        0x7A => F11,
        0x7B => F12,
        0xBA => Semicolon,
        0xBB => Equal,
        0xBC => Comma,
        0xBD => Minus,
        0xBE => Period,
        0xBF => Slash,
        0xC0 => Backquote,
        0xDB => BracketLeft,
        0xDC => Backslash,
        0xDD => BracketRight,
        0xDE => Quote,
        _ => return None,
    })
}

fn hotkey_modifiers(m: u32) -> Option<global_hotkey::hotkey::Modifiers> {
    use global_hotkey::hotkey::Modifiers;
    // CapsLock 不是 RegisterHotKey 修饰键（WPF 同样只认四键），含则跳过。
    if m & settings::MOD_CAPS != 0 {
        return None;
    }
    let mut out = Modifiers::empty();
    if m & MOD_CONTROL != 0 {
        out |= Modifiers::CONTROL;
    }
    if m & MOD_ALT != 0 {
        out |= Modifiers::ALT;
    }
    if m & MOD_SHIFT != 0 {
        out |= Modifiers::SHIFT;
    }
    if m & MOD_WIN != 0 {
        out |= Modifiers::SUPER;
    }
    if out.is_empty() {
        return None;
    }
    Some(out)
}

fn main() -> Result<()> {
    // panic 钩子：把崩溃现场写到 Data/panic.log（闪退排查用）。
    // 不装 hook 的话 Rust panic 直接 abort，什么线索都不留。
    std::panic::set_hook(Box::new(|info| {
        let path = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("Data").join("panic.log")));
        if let Some(path) = path {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                let _ = writeln!(
                    f,
                    "[{}] {}\n{}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0),
                    info,
                    std::backtrace::Backtrace::force_capture()
                );
            }
        }
        // 仍走默认输出，方便调试器/JIT 捕获。
        eprintln!("PANIC: {info}");
    }));

    let seed = parse_seed_arg();
    let db_path = default_db_path()?;
    let settings_path = default_settings_path()?;
    let settings = settings::load(&settings_path);

    if std::env::args().any(|a| a == "--bench") {
        return bench();
    }

    // TSF 光标信标自检入口（早于 GUI 初始化，纯命令行）。
    //   --beacon-activate：激活信标 profile（FORSESSION，不切换用户输入法）
    //   --beacon-status  ：打印活动 profile + 共享内存里的最新 caret 测量
    #[cfg(windows)]
    {
        if std::env::args().any(|a| a == "--beacon-activate") {
            return beacon_activate_cli();
        }
        if std::env::args().any(|a| a == "--beacon-status") {
            return beacon_status_cli();
        }
        if std::env::args().any(|a| a == "--beacon-probe-cycle") {
            return beacon_probe_cycle_cli();
        }
        if std::env::args().any(|a| a == "--beacon-inject") {
            return beacon_inject_cli();
        }
        // 定位链路诊断：并列打印每条分支的原始候选点（不弹窗、不改状态）。
        if std::env::args().any(|a| a == "--caret-probe") {
            for (name, p, ok) in crate::win_popup::caret_branch_probe() {
                match p {
                    Some((x, y)) => println!("{name:<44} -> ({x},{y}) usable={ok}"),
                    None => println!("{name:<44} -> <none>"),
                }
            }
            return Ok(());
        }
        // Vault 钥匙按钮诊断：前台上下文 + 焦点元素 + 附近密码框（只读元数据，
        // 不读文本值、不碰剪贴板；输出留终端不写日志）。用法：先跑命令，
        // `--vault-probe 5` 会等 5 秒——趁这几秒点进目标输入框并保持焦点。
        if std::env::args().any(|a| a == "--vault-probe") {
            let secs: u64 = std::env::args()
                .skip_while(|a| a != "--vault-probe")
                .nth(1)
                .and_then(|v| v.parse().ok())
                .unwrap_or(3)
                .min(30);
            if secs > 0 {
                println!("{secs} 秒内点进目标输入框（保持焦点不要动）…");
                std::thread::sleep(std::time::Duration::from_secs(secs));
            }
            println!("{}", crate::vault_inline::probe_report());
            return Ok(());
        }
        // --setvalue-spike [等待秒]：UIA SetValue 直填链路的独立诊断（M3 快路）。
        //   等 N 秒让人点进目标输入框 → 按真实路径 try_setvalue_fill("SpikeUser",
        //   "SpikePw123") → 打印成败。密码框写值 UIA 不给读回，验证靠页面侧
        //   （测试页 oninput 把长度回显到 document.title）。
        if std::env::args().any(|a| a == "--setvalue-spike") {
            let secs: u64 = std::env::args()
                .skip_while(|a| a != "--setvalue-spike")
                .nth(1)
                .and_then(|v| v.parse().ok())
                .unwrap_or(3)
                .min(30);
            if secs > 0 {
                println!("{secs} 秒内点进目标输入框（保持焦点不要动）…");
                std::thread::sleep(std::time::Duration::from_secs(secs));
            }
            let pw = zeroize::Zeroizing::new("SpikePw123".to_string());
            let otp = zeroize::Zeroizing::new("654321".to_string());
            let r = crate::vault_inline::try_setvalue_fill("SpikeUser", &pw, Some(&otp));
            println!(
                "setvalue_fill => user={:?} pw={:?} totp={}",
                r.user,
                r.pw,
                if r.totp { "OK（已键入验证码框）" } else { "未落地（回落续拷剪贴板）" }
            );
            return Ok(());
        }
    }

    if let Some(expr) = parse_everything_query_arg() {
        return everything_query_cli(&expr);
    }

    // 库容上限来自设置（WPF 版 MaxItems / MaxImageItems 语义）
    let limits = StoreLimits {
        max_items: settings.max_items,
        max_image_items: settings.max_image_items,
    };
    let store = Store::open(&db_path, limits).context("打开数据库失败")?;
    // 历史保留期限：启动时清一次（0 = 不限制）。
    let pruned = store.enforce_retention(settings.retention_days);
    if pruned > 0 {
        eprintln!("clipx: 历史保留期限清理 {pruned} 条");
    }
    if let Some(n) = seed {
        store.seed(n).context("写入压测数据失败")?;
        println!("已写入 {n} 条压测数据");
        return Ok(());
    }
    if let Some(wpf_db) = parse_import_wpf_arg() {
        import_wpf(
            &store,
            std::path::PathBuf::from(wpf_db),
            &settings_path,
            &settings,
        )?;
        return Ok(());
    }

    if autostart::should_auto_elevate() && settings.run_as_admin && !autostart::is_elevated() {
        let restarting = std::env::args().any(|a| a == "--restart");
        if !restarting && autostart::restart_elevated() {
            return Ok(());
        }
    }

    // `--no-instance-lock`：UI 回归自检专用。桌面上通常正开着一个日用实例，
    // 单实例锁会把 `--uitest --snapshot` 挡在门外（以前只能先杀掉用户的进程，不该）。
    // 自检只渲染窗口、不改业务数据，且用各自的数据目录，冲突面可控。
    let skip_instance_lock = std::env::args().any(|a| a == "--no-instance-lock");
    if !skip_instance_lock && !ensure_single_instance() {
        eprintln!("clipx 已在运行，退出本实例");
        return Ok(());
    }

    let gate = ClipboardGate::new();

    #[cfg(windows)]
    {
        // 浮窗出生即挂 message-only owner：任务栏从头到尾看不见它们，
        // 根治 show→apply_style race 造成的一闪（winit show 会重置 EXSTYLE，
        // 事后补 TOOLWINDOW 永远慢一帧，见 win_popup::ensure_owner_window）。
        // renderer 显式 pin 软件渲染（与默认后端选择一致，见 slint features）。
        let owner = win_popup::ensure_owner_window();
        let backend = i_slint_backend_winit::Backend::builder()
            .with_renderer_name("renderer-software")
            .with_window_attributes_hook(move |attrs| {
                use i_slint_backend_winit::winit::platform::windows::WindowAttributesExtWindows;
                if owner == 0 {
                    attrs
                } else {
                    attrs.with_owner_window(owner)
                }
            })
            .build()
            .context("初始化 Slint 后端失败")?;
        slint::platform::set_platform(Box::new(backend))?;
    }

    let (evt_tx, evt_rx) = mpsc::channel::<AppEvt>();

    let ui = PopupWindow::new().context("创建窗口失败")?;
    win_popup::apply_style(ui.window());
    win_popup::ensure_resize_hook(ui.window());
    ui.window().hide().ok();

    // 快速查找浮层（M4）：常驻实例 Hide/Show 复用（对齐 WPF EnsureWindow）
    let qf_ui = QuickFindWindow::new().context("创建快速查找窗口失败")?;
    win_popup::apply_style(qf_ui.window());
    qf_ui.window().hide().ok();
    // 文件夹跳转浮层（M5d）：同上常驻复用
    let fj_ui = FileJumpWindow::new().context("创建跳转窗口失败")?;
    win_popup::apply_style(fj_ui.window());
    fj_ui.window().hide().ok();
    {
        let tx = evt_tx.clone();
        fj_ui.on_row_activated(move |i| {
            let _ = tx.send(AppEvt::PluginEvt {
                plugin: crate::plugin::FILEJUMP_ID,
                payload: crate::plugin::PluginPayload::FjRowActivated(i),
            });
        });
    }
    {
        let tx = evt_tx.clone();
        fj_ui.on_drag_by(move |dx, dy| {
            let _ = tx.send(AppEvt::PluginEvt {
                plugin: crate::plugin::FILEJUMP_ID,
                payload: crate::plugin::PluginPayload::FjDragged(dx, dy),
            });
        });
    }
    {
        let tx = evt_tx.clone();
        qf_ui.on_row_activated(move |i| {
            let _ = tx.send(AppEvt::PluginEvt {
                plugin: crate::explorer_quickfind::QfPlugin::ID,
                payload: crate::plugin::PluginPayload::QfRowActivated(i),
            });
        });
    }
    // 右下角提示条：托盘动作 / 更新进度唯一的可见反馈落点（见 logic::toast）。
    // 常驻单实例，每次弹出前 logic 侧会按当前主题重新上色。
    let toast_ui = ToastWindow::new().context("创建提示条窗口失败")?;
    win_popup::apply_style(toast_ui.window());
    toast_ui.window().hide().ok();
    {
        let tx = evt_tx.clone();
        toast_ui.on_dismissed(move || {
            let _ = tx.send(AppEvt::ToastDismiss);
        });
    }

    // 行内补全小窗（实验性）：常驻实例 Hide/Show 复用，跟随输入光标。
    let inline_ui = InlineWindow::new().context("创建行内补全窗口失败")?;    win_popup::apply_style(inline_ui.window());
    inline_ui.window().hide().ok();
    {
        let tx = evt_tx.clone();
        inline_ui.on_row_activated(move |i| {
            let _ = tx.send(AppEvt::PluginEvt {
                plugin: crate::plugin::INLINE_ID,
                payload: crate::plugin::PluginPayload::InlineActivate(i),
            });
        });
    }
    {
        let tx = evt_tx.clone();
        inline_ui.on_dismissed(move || {
            let _ = tx.send(AppEvt::PluginEvt {
                plugin: crate::plugin::INLINE_ID,
                payload: crate::plugin::PluginPayload::InlineDismissed,
            });
        });
    }

    // Vault 行内钥匙按钮（M2）：常驻实例 Hide/Show 复用，UIA 探针定位显隐。
    let vaultkey_ui = VaultKeyWindow::new().context("创建钥匙按钮窗口失败")?;
    win_popup::apply_style(vaultkey_ui.window());
    vaultkey_ui.window().hide().ok();
    {
        let tx = evt_tx.clone();
        vaultkey_ui.on_clicked(move || {
            // 钥匙点击直达填充下拉窗（独立于主弹窗；无锚点/daemon 不热时
            // 逻辑层回落大窗快选，不丢功能）。
            let _ = tx.send(AppEvt::VaultFillOpen);
        });
    }

    // 账号填充下拉窗（独立于剪贴板主弹窗）：常驻实例 Hide/Show 复用，
    // 贴输入框下沿展开，对标 Bitwarden 浏览器插件候选下拉。
    let vaultfill_ui = VaultFillWindow::new().context("创建填充下拉窗口失败")?;
    win_popup::apply_style(vaultfill_ui.window());
    vaultfill_ui.window().hide().ok();
    crate::vault_fill::remember(vaultfill_ui.as_weak());
    {
        let tx = evt_tx.clone();
        vaultfill_ui.on_row_picked(move |i| {
            let _ = tx.send(AppEvt::VaultFillPick(i));
        });
    }
    {
        let tx = evt_tx.clone();
        vaultfill_ui.on_dismissed(move || {
            let _ = tx.send(AppEvt::VaultFillHide);
        });
    }

    let tray = match TrayIcon::new() {
        Ok(tray) => Some(tray),
        Err(e) => {
            eprintln!("系统托盘不可用: {e}");
            None
        }
    };

    // OCR 队列：启动回填（迁移图片补做）由 worker 自驱批量拉取；
    // 新图片实时入队，完成/失败一个条目即通知刷新
    let ocr_queue = spawn_ocr(
        store.clone(),
        evt_tx.clone(),
        settings.image_ocr_enabled,
        clipx_ocr::OcrEngineMode::parse(&settings.ocr_engine),
        &settings_path,
    )?;
    #[cfg(feature = "ocr-rapid")]
    if settings.image_ocr_enabled
        && matches!(
            clipx_ocr::OcrEngineMode::parse(&settings.ocr_engine),
            clipx_ocr::OcrEngineMode::Auto | clipx_ocr::OcrEngineMode::Rapid
        )
    {
        // 拓展包模型首启自动下载（后台；就绪无事不打扰，缺模型时任务走系统引擎）。
        ocr_pack::ensure_async(
            ocr_pack::models_dir(&settings_path),
            evt_tx.clone(),
        );
    }

    // 预览渲染图（Tier2）：入库后异步生成 1280 JPEG，预览秒开；旧文件启动时清上限
    let rendition_dir = preview_rendition::dir_for(&settings_path);
    {
        let d = rendition_dir.clone();
        let _ = std::thread::Builder::new()
            .name("clipx-rendition-prune".into())
            .spawn(move || preview_rendition::prune(&d));
    }
    let rendition_queue =
        preview_rendition::RenditionQueue::spawn(store.clone(), rendition_dir.clone())?;

    // 剪贴板监听（事件直发处理器；Gate 防自环）
    let (clip_tx, clip_rx) = mpsc::channel::<ClipEvent>();
    clipx_monitor::spawn(clip_tx, gate.clone()).context("启动剪贴板监听失败")?;

    // 全局策略快照（热键排除名单 + 面板主键 + watcher 配置）
    policy::set_exclusions(&settings.exclusion_apps);
    policy::set_ignore_rules(
        &settings.ignore_title_keywords,
        &settings.ignore_content_keywords,
    );
    policy::set_panel_key(&settings.panel_key);
    policy::set_ocr_enabled(settings.image_ocr_enabled);
    policy::apply_win_v_replace(settings.replace_win_v);
    keyboard_hook::set_replace_win_v(settings.replace_win_v);
    clipx_monitor::set_max_image_bytes(settings.max_image_bytes);
    {
        let custom_path = settings_path
            .parent()
            .unwrap_or(&settings_path)
            .join("custom_file_dialogs.json");
        clipx_filejump::custom::set_runtime_rules(
            clipx_filejump::custom::CustomStore::load(&custom_path).rules,
        );
    }
    keyboard_hook::set_page_hotkeys(settings.page_up, settings.page_down);
    keyboard_hook::set_app_hotkeys(settings.hotkey, settings.batch_hotkey, settings.filejump_hotkey);
    keyboard_hook::set_vault_hotkey(settings.vault_hotkey);
    keyboard_hook::set_passthrough(
        settings.passthrough_enabled,
        settings.passthrough_mask,
        settings.passthrough_keep_panel_keys,
        &settings.passthrough_rules,
    );
    filejump::set_follow_mouse(settings.filejump_follow_mode == "Mouse");
    filejump::watch_set(
        settings.filejump_enabled,
        settings.filejump_auto_popup,
        settings.filejump_show_delay_ms,
    );
    // 批次模式主色参与列表 hover/selected 取色，先登记再上色。
    settings_win::set_last_mode(&settings.batch_mode);
    settings_win::apply_theme(&settings.theme, &ui.as_weak());
    win_popup::warmup_caret_uia();
    // 预热按用户选的引擎走：把 Everything 布局协商（可能要一次全库探测）
    // 在启动时做掉，别让第一个字符去等协商。
    let warm_engine = clipx_everything::Engine::parse(&settings.filejump_search_engine);
    let _ = std::thread::Builder::new()
        .name("clipx-ev-warmup".into())
        .spawn(move || clipx_everything::warmup_engine(warm_engine));

    // 热键：独立线程自泵消息（Slint 主循环不派发他人 HWND 的 WM_HOTKEY）
    let (hotkey_tx, hotkey_rx) = mpsc::channel::<HotkeySet>();
    spawn_hotkey(evt_tx.clone(), hotkeys_from_settings(&settings), hotkey_rx)?;

    // Vault 钥匙按钮 UIA 探针（M2）：500ms 轮询，决策变化才回投 VaultKey。
    vault_inline::spawn_poller(evt_tx.clone());

    // 首启自动导入 WPF 版历史（PRD「数据迁移」）：装了就能看到老数据，不必敲命令行。
    // 后台分批进行；检测不到源库或已导入过则静默返回。
    if let Some(data_dir) = db_path.parent() {
        wpf_import::spawn_auto_import(
            store.clone(),
            evt_tx.clone(),
            data_dir.to_path_buf(),
            settings_path.clone(),
            settings.clone(),
        );
    }

    // 方案 B：系统剪贴板历史回补（Win+V 历史里有、库里没有的文本）。
    // 旧版本“替换 Win+V”会写死 EnableClipboardHistory=0，先一次性治愈；
    // 新版本只拦截热键不再动开关。开了“退出清空”则跳过（别复活用户刚清的库）。
    #[cfg(windows)]
    if let Some(data_dir) = db_path.parent() {
        system_history::heal_history_switch_once(data_dir);
        if !settings.clear_history_on_exit {
            system_history::spawn_backfill(store.clone(), evt_tx.clone());
        }
    }

    // 迁移收尾：老版程序可能还在自启/运行（双份剪贴板监听、热键相撞、数据分叉）。
    // 检测放到后台线程（读注册表 + 查计划任务 + 探互斥体，别卡启动），
    // 结果回投给 UI 提示，并在「设置 → 关于」提供一键停用自启。
    {
        let tx = evt_tx.clone();
        let _ = std::thread::Builder::new()
            .name("clipx-legacy-wpf-detect".into())
            .spawn(move || {
                let st = legacy_wpf::detect();
                // 无条件留痕：迁移是一次性动作，事后要知道「检测跑没跑、结论是什么」。
                legacy_wpf::log(&format!(
                    "legacy detect installed={} data={} running={} run={:?} task={}",
                    st.installed,
                    st.data_dir,
                    st.running,
                    st.run_values,
                    st.scheduled_task
                ));
                if st.present() && (st.running || st.has_autostart()) {
                    let has_autostart = st.has_autostart();
                    let _ = tx.send(AppEvt::LegacyWpfFound {
                        exe: st.exe,
                        has_autostart,
                        running: st.running,
                    });
                }
            });
    }

    // 处理线程：入库成功后通知逻辑线程刷新列表；新图片入 OCR 队列 + 渲染队列
    spawn_processor(
        clip_rx,
        store.clone(),
        evt_tx.clone(),
        ocr_queue.clone(),
        rendition_queue.clone(),
        rendition_dir.clone(),
    )?;

    // 钩子事件通道先行建立，再安装钩子（避免早期事件丢失）；
    // Qf 事件单独路由（快速查找会话与主弹窗键路由互斥）
    let key_rx = keyboard_hook::evt_channel();
    let mouse_rx = mouse_hook::hide_channel();
    spawn_hook_forwarder("clipx-key-fwd", evt_tx.clone(), key_rx, |k| {
        if k.is_qf() {
            AppEvt::PluginEvt {
                plugin: crate::explorer_quickfind::QfPlugin::ID,
                payload: crate::plugin::PluginPayload::QfKey(k),
            }
        } else {
            AppEvt::Key(k)
        }
    })?;
    spawn_hook_forwarder("clipx-mouse-fwd", evt_tx.clone(), mouse_rx, |_| {
        AppEvt::Hide
    })?;

    // 快速查找开关（Explorer 内 Everything 检索，M4）
    keyboard_hook::set_qf_enabled(settings.explorer_everything_quickfind_enabled);
    keyboard_hook::set_inline_enabled(settings.inline_enabled);
    keyboard_hook::set_inline_in_terminal(settings.inline_in_terminal);
    // 密码库默认关闭：钩子/探针双门（开后设置保存走 apply_live 同步同一份）。
    keyboard_hook::set_vault_enabled(settings.vault_enabled);
    vault_inline::set_poller_enabled(settings.vault_enabled);

    // 钩子在专用线程安装（2026-09-22 起：LL 钩子回调超时会被系统静默摘钩，
    // 不能装在 Slint UI 线程——install 内部自建消息循环线程并同步等结果）
    if !keyboard_hook::install() {
        eprintln!("键盘钩子安装失败：弹窗键盘输入不可用");
    }
    if !mouse_hook::install() {
        eprintln!("鼠标钩子安装失败：点击外部关闭不可用");
    }

    // UI 回调 → 逻辑线程
    {
        let tx = evt_tx.clone();
        ui.on_row_clicked(move |i| {
            let _ = tx.send(AppEvt::RowClicked(i));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_row_double_clicked(move |i| {
            let _ = tx.send(AppEvt::RowDoubleClicked(i));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_filter_clicked(move || {
            let _ = tx.send(AppEvt::FilterCycle);
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_batch_clicked(move || {
            let _ = tx.send(AppEvt::BatchCycle);
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_batch_menu(move || {
            let _ = tx.send(AppEvt::BatchMenu);
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_menu_requested(move |i| {
            let _ = tx.send(AppEvt::MenuRequest(i));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_menu_action(move |action| {
            let a = match action.as_str() {
                "paste" => MenuAction::Paste,
                "copy" => MenuAction::Copy,
                "pin" => MenuAction::Pin,
                "phrase" => MenuAction::Phrase,
                "edit" => MenuAction::Edit,
                "ocr" => MenuAction::OcrPaste,
                "ocrcopy" => MenuAction::OcrCopy,
                "file" => MenuAction::PasteAsFile,
                "json" => MenuAction::PasteAsJson,
                "saveimg" => MenuAction::SaveImage,
                "copypath" => MenuAction::CopyPath,
                "openfile" => MenuAction::OpenFile,
                "revealfile" => MenuAction::RevealFile,
                "source" => MenuAction::FilterSource,
                "batchall" => MenuAction::BatchAll,
                "delete" => MenuAction::Delete,
                _ => return,
            };
            let _ = tx.send(AppEvt::MenuAction(a));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_menu_close(move || {
            let _ = tx.send(AppEvt::MenuClose);
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_open_settings(move || {
            let _ = tx.send(AppEvt::OpenPlugin);
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_pin_window(move || {
            let _ = tx.send(AppEvt::PinWindow);
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_vault_action(move || {
            let _ = tx.send(AppEvt::VaultPopupBtn);
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_title_drag(move |dx, dy| {
            let _ = tx.send(AppEvt::PopupDragged(dx as f32, dy as f32));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_middle_preview(move |i| {
            let _ = tx.send(AppEvt::MiddlePreview(i));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_preview_zoomed(move |z| {
            let _ = tx.send(AppEvt::PreviewZoom(z));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_preview_double_clicked(move || {
            let _ = tx.send(AppEvt::PreviewDoubleClick);
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_preview_select_ocr_rect(move |x0, y0, x1, y1| {
            let _ = tx.send(AppEvt::PreviewSelectOcrRect(x0, y0, x1, y1));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_preview_select_ocr_point(move |x, y| {
            let _ = tx.send(AppEvt::PreviewSelectOcrPoint(x, y));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_preview_copy_selection(move || {
            let _ = tx.send(AppEvt::PreviewCopySelection);
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_preview_text_focus(move |f| {
            let _ = tx.send(AppEvt::PreviewTextFocus(f));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_list_scrolled(move |i| {
            let _ = tx.send(AppEvt::ListScrolled(i));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_text_edit_changed(move |s| {
            let _ = tx.send(AppEvt::TextEditChanged(s.to_string()));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_text_edit_save(move || {
            let _ = tx.send(AppEvt::Key(crate::keyboard_hook::KeyEvt::CtrlEnter));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_text_edit_cancel(move || {
            let _ = tx.send(AppEvt::Key(crate::keyboard_hook::KeyEvt::Esc));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_phrase_edit_changed(move |s| {
            let _ = tx.send(AppEvt::PhraseEditChanged(s.to_string()));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_phrase_edit_save(move || {
            let _ = tx.send(AppEvt::Key(crate::keyboard_hook::KeyEvt::Enter));
        });
    }
    {
        let tx = evt_tx.clone();
        ui.on_phrase_edit_cancel(move || {
            let _ = tx.send(AppEvt::Key(crate::keyboard_hook::KeyEvt::Esc));
        });
    }
    if let Some(tray) = tray.as_ref() {
        let tx = evt_tx.clone();
        tray.on_tray_toggle(move || {
            let _ = tx.send(AppEvt::Toggle);
        });
        {
            let tx = evt_tx.clone();
            tray.on_tray_pause(move || {
                let _ = tx.send(AppEvt::TrayPause);
            });
        }
        {
            let tx = evt_tx.clone();
            tray.on_tray_clear(move || {
                let _ = tx.send(AppEvt::TrayClear);
            });
        }
        {
            let tx = evt_tx.clone();
            tray.on_tray_settings(move || {
                let _ = tx.send(AppEvt::OpenPlugin);
            });
        }
        {
            let tx = evt_tx.clone();
            tray.on_tray_about(move || {
                let _ = tx.send(AppEvt::OpenPluginAt("about".to_string()));
            });
        }
        tray.on_tray_quit(move || {
            let _ = slint::quit_event_loop();
        });
    }

    // 文件夹跳转自动弹出 watcher（M5d，对话框前台轮询；配置走 watch_set 热更新）
    filejump::spawn_watcher(evt_tx.clone());
    // 前台事件主链（事件驱动代替轮询；轮询保留作兜底）
    filejump::fgwatch_spawn(evt_tx.clone());

    let store_for_exit = store.clone();
    if settings.check_updates {
        crate::update::spawn(evt_tx.clone(), settings.last_update_tag.clone());
    }

    gpui_popup::start(evt_tx.clone()).context("GPUI 弹窗启动失败")?;
    // --gpui-toast-demo：提示条视觉自检（等 GPUI 窗建好后弹一条，带进度）。
    if std::env::args().any(|a| a == "--gpui-toast-demo") {
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(1200));
            crate::logic::toast_demo_gpui(false, Some(0.42), false);
        });
    }

    logic::spawn(
        logic::LogicDeps {
            store,
            settings,
            gate,
            evt_tx: evt_tx.clone(),
            qf: qf_ui.as_weak(),
            fj: fj_ui.as_weak(),
            inline: inline_ui.as_weak(),
            vaultkey: vaultkey_ui.as_weak(),
            vaultfill: vaultfill_ui.as_weak(),
            plugin_win: std::cell::RefCell::new(slint::Weak::default()),
            tray: tray.as_ref().map(|t| t.as_weak()),
            toast: toast_ui.as_weak(),
            hotkey_tx,
            settings_path: settings_path.clone(),
            rendition: rendition_queue,
            rendition_dir,
        },
        evt_rx,
        ui.as_weak(),
    )?;

    // CLIPX_DEMO_SHOW=1：启动后自动呼出一次弹窗。
    // 只给 GPUI 像素自检用（分层透明窗口 BitBlt 抓不到，得先让窗口真的在屏上）。
    if std::env::var("CLIPX_DEMO_SHOW").is_ok() {
        let tx = evt_tx.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1200));
            let _ = tx.send(AppEvt::Toggle);
        });
    }

    // --uitest：启动即显示弹窗（UI 视觉验收/截图用，绕过全局热键依赖）
    // --snapshot <path>：可与 --uitest 叠加；弹窗渲染稳定后把窗口自身渲染成带 alpha 的
    //   PNG（含卡片外的阴影边距）再退出。分层透明窗口无法用 BitBlt/PrintWindow 抓到阴影，
    //   这条路径是唯一能验证阴影/圆角/半透明的视觉回归自检手段。
    // --query <text>：与 --uitest 叠加。弹窗显示后逐字走真实的 KeyEvt::Char 通道，
    //   让快照能拍到「搜索态」界面（命中高亮/结果计数/空态）——没有它就只能拍空搜索框。
    // --toast-demo：弹一条带进度条的提示条并拍它（右下角提示的视觉回归自检）。
    let ui_query: Option<String> = {
        let args: Vec<String> = std::env::args().collect();
        args.iter()
            .position(|a| a == "--query")
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let uitest = std::env::args().any(|a| a == "--uitest");
    let snap_path: Option<String> = {
        let args: Vec<String> = std::env::args().collect();
        args.iter()
            .position(|a| a == "--snapshot")
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let toast_demo = std::env::args().any(|a| a == "--toast-demo");
    // --toast-demo-error：同上去拍「失败」那一版（托盘动作失败都走这条外观）
    let toast_demo_error = std::env::args().any(|a| a == "--toast-demo-error");
    // --qf-demo <text>：快速查找浮层「hide→show 首帧残缺」回归自检（拍完即退）。
    //   刻意跑**两轮**同一会话长度：第二轮与第一轮窗口尺寸完全相同，
    //   是最容易复现「表头/底栏留白」的路径（详见 win_popup::force_full_repaint 注释）。
    let qf_demo: Option<String> = {
        let args: Vec<String> = std::env::args().collect();
        args.iter()
            .position(|a| a == "--qf-demo")
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    // --update-demo <state>：把统一窗「关于」组「更新」区强行置成某一态后拍快照。
    //   更新 UI 有 4 种形态（空闲 / 检查中 / 下载中带进度 / 发现新版本），
    //   不注入就只能拍到「空闲」那一种（其余要靠真实网络往返，拍不稳）。
    //   state ∈ {idle, checking, downloading, downloading-nolen, available, failed}
    //   必须配合 --plugin-demo 使用（旧 `--settings-update-demo` 别名仍接受，已随旧窗改名）。
    let update_demo: Option<String> = {
        let args: Vec<String> = std::env::args().collect();
        args.iter()
            .position(|a| a == "--update-demo" || a == "--settings-update-demo")
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    // --batch-demo <off|fifo|lifo>：把批次模式摆成指定形态（并灌 3 条队列入队）后拍快照。
    //   批次模式的可见差异分三处：托盘图标 F/L 字母、批量胶囊配色、列表选中行配色，
    //   且都要求「模式已切 + 队列非空」。不注入就得连按热键手操，拍不稳也无法回归。
    let batch_demo: Option<String> = {
        let args: Vec<String> = std::env::args().collect();
        args.iter()
            .position(|a| a == "--batch-demo")
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    // --shell-demo：强制「开始菜单/搜索前台」形态后呼出弹窗拍快照。
    //   Shell 定位分支（固定到工作区左上 + 插到 Shell 之上）外部往返才能出现，
    //   不注入则本机以外无法稳定复现；拍完对照 pos_debug.log 的 branch=shell-workarea。
    let shell_demo = std::env::args().any(|a| a == "--shell-demo");
    // --plugin-demo：打开插件管理窗口后拍快照（拍完即退）。
    // 值形式 `--plugin-demo <n>` 预选中第 n 行（扁平序号 0..10：设置4 + 插件5 + 关于）再拍，
    // 右侧详情回归就靠它（如拓展包行）；不给值默认 0。
    let plugin_demo: Option<i32> = {
        let args: Vec<String> = std::env::args().collect();
        args.iter().position(|a| a == "--plugin-demo").map(|i| {
            args.get(i + 1)
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(-1)
        })
    };
    // --vault-dialog-demo <login|2fa|unlock>：登录/解锁弹窗视觉自检（拍完即退）。
    //   login = 步骤 1（账密 + 自建服务器折叠）；2fa = 注入步骤 2 形态
    //   （纯 UI push，不动业务状态）；unlock = 解锁单步。
    //   需 settings 的 vault_enabled=true（入口动作行有门控）。
    let vault_dialog_demo: Option<String> = {
        let args: Vec<String> = std::env::args().collect();
        args.iter().position(|a| a == "--vault-dialog-demo").map(|i| {
            args.get(i + 1)
                .cloned()
                .unwrap_or_else(|| "login".into())
        })
    };
    // --vault-fill-demo [list|locked|empty]：账号填充下拉窗视觉自检（拍完即退）。
    //   纯 UI 形态注入（3 条 fixture 行，不动业务 vault 状态）。
    let vault_fill_demo: Option<String> = {
        let args: Vec<String> = std::env::args().collect();
        args.iter().position(|a| a == "--vault-fill-demo").map(|i| {
            args.get(i + 1)
                .cloned()
                .unwrap_or_else(|| "list".into())
        })
    };
    if uitest
        || snap_path.is_some()
        || toast_demo
        || toast_demo_error
        || update_demo.is_some()
        || qf_demo.is_some()
        || batch_demo.is_some()
        || shell_demo
        || plugin_demo.is_some()
        || vault_dialog_demo.is_some()
        || vault_fill_demo.is_some()
    {
        let tx = evt_tx.clone();
        let popup_weak = ui.as_weak();
        let toast_weak = toast_ui.as_weak();
        let qf_weak = qf_ui.as_weak();
        std::thread::Builder::new()
            .name("clipx-uitest".into())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(400));
                // --toast-demo：只弹提示条（不弹主列表），模拟「更新下载中」
                if toast_demo || toast_demo_error {
                    let tw = toast_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(t) = tw.upgrade() {
                            crate::settings_win::paint_theme_handle(t.global::<crate::Theme>());
                            if toast_demo_error {
                                t.set_heading("操作失败".into());
                                t.set_message(
                                    "导出失败：磁盘空间不足（目标目录 5.1 MB 可用）".into(),
                                );
                                t.set_has_progress(false);
                                t.set_is_error(true);
                            } else {
                                t.set_heading("正在更新".into());
                                t.set_message(
                                    "正在下载 clipx-0.10.6-setup.exe · 3.2 MB / 9.6 MB".into(),
                                );
                                t.set_has_progress(true);
                                t.set_progress(0.33);
                                t.set_is_error(false);
                            }
                            crate::win_popup::show_toast(t.window(), 400.0, 108.0);
                        }
                    });
                    if let Some(path) = snap_path {
                        std::thread::sleep(std::time::Duration::from_millis(900));
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(t) = toast_weak.upgrade() {
                                save_snapshot(t.window(), &path);
                            }
                            let _ = slint::quit_event_loop();
                        });
                    }
                    return;
                }
                // --qf-demo：快速查找浮层 hide→show 首帧残缺回归自检（拍完即退）
                if let Some(text) = qf_demo {
                    // 两轮尺寸完全相同的会话 —— 第二轮正是「表头/底栏留白」的稳定复现路径。
                    for round in 0..2 {
                        // QfStart 需要 char；空串时用空格走「无检索词」分支。
                        let mut chars = text.chars();
                        let first = chars.next().unwrap_or(' ');
                        let _ = tx.send(AppEvt::PluginEvt {
                            plugin: crate::explorer_quickfind::QfPlugin::ID,
                            payload: crate::plugin::PluginPayload::QfKey(
                                crate::keyboard_hook::KeyEvt::QfStart {
                                    frame: 0,
                                    desktop: true,
                                    ch: first,
                                },
                            ),
                        });
                        std::thread::sleep(std::time::Duration::from_millis(120));
                        for ch in chars {
                            let _ = tx.send(AppEvt::PluginEvt {
                                plugin: crate::explorer_quickfind::QfPlugin::ID,
                                payload: crate::plugin::PluginPayload::QfKey(
                                    crate::keyboard_hook::KeyEvt::QfChar(ch),
                                ),
                            });
                            std::thread::sleep(std::time::Duration::from_millis(60));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(700));
                        if let Some(path) = snap_path.as_ref() {
                            let p = if round == 0 {
                                path.clone()
                            } else {
                                path.replace(".png", "-r2.png")
                            };
                            let qw = qf_weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(q) = qw.upgrade() {
                                    save_snapshot(q.window(), &p);
                                }
                            });
                        }
                        // 再等一拍：Everything 查询返回后结果行填入、窗口高度随之变化
                        // （240 → 更高的尺寸）。这一帧才是「非 240 高度 + 有结果行」的
                        // 真实形态，用来确认修复在该路径下同样成立。
                        std::thread::sleep(std::time::Duration::from_millis(1500));
                        if let Some(path) = snap_path.as_ref() {
                            let p = if round == 0 {
                                path.replace(".png", "-late.png")
                            } else {
                                path.replace(".png", "-r2-late.png")
                            };
                            let qw = qf_weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(q) = qw.upgrade() {
                                    save_snapshot(q.window(), &p);
                                }
                            });
                        }
                        // 关闭会话（Esc），制造下一次 hide→show
                        let _ = tx.send(AppEvt::PluginEvt {
                            plugin: crate::explorer_quickfind::QfPlugin::ID,
                            payload: crate::plugin::PluginPayload::QfKey(
                                crate::keyboard_hook::KeyEvt::QfEsc,
                            ),
                        });
                        std::thread::sleep(std::time::Duration::from_millis(300));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    let _ = slint::quit_event_loop();
                    return;
                }
                // --plugin-demo：统一设置窗口视觉自检（打开→等渲染→拍完即退）。
                // 顺序必须是先开窗、再选中（与真实点击一致）：
                // 开窗前先 invoke（push）会让本次开窗的 invoke 丢失（2026-11-03 实测，
                // Slint 首个 invoke 落在开窗前即毒化，原因未明，无真实调用方走此序，
                // 自检也按真实顺序来）。
                // 选中只存不落盘，窗口没开时 push 是空操作。
                if let Some(sel) = plugin_demo {
                    let _ = tx.send(AppEvt::OpenPlugin);
                    std::thread::sleep(std::time::Duration::from_millis(800));
                    // 更新区形态注入（--update-demo）：开窗后注，否则初始态冲掉。
                    if let Some(state_name) = update_demo.as_deref() {
                        let _ = tx.send(AppEvt::UpdateDemo(state_name.to_string()));
                        std::thread::sleep(std::time::Duration::from_millis(300));
                    }
                    if sel >= 0 {
                        let _ = tx.send(AppEvt::PluginSelect(sel));
                        // 选中后多等：开窗时的 vault 探活（真 bw 冷启动 1~3 秒）会堵住
                        // 逻辑线程，select 处理完才 push，快照不能抢跑（2026-11-03）。
                        std::thread::sleep(std::time::Duration::from_millis(2500));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1200));
                    if let Some(path) = snap_path {
                        let _ = slint::invoke_from_event_loop(move || {
                            if !crate::plugin_win::snapshot_current_to(&path) {
                                eprintln!("插件窗口未打开，快照跳过");
                            }
                            let _ = slint::quit_event_loop();
                        });
                    }
                    return;
                }
                // --vault-dialog-demo：登录/解锁弹窗视觉自检（打开→等渲染→拍完即退）。
                if let Some(kind) = vault_dialog_demo {
                    let mode = if kind == "unlock" { 1 } else { 0 };
                    let _ = tx.send(AppEvt::VaultDialogOpen(mode));
                    std::thread::sleep(std::time::Duration::from_millis(700));
                    if kind == "2fa" {
                        // 步骤 2 形态注入（纯 UI push，不动业务状态；拍的是布局）。
                        crate::vault_dialog::push(crate::vault_dialog::DialogSnapshot {
                            mode: "login",
                            step: 2,
                            busy: false,
                            status: "Two-step login method is required.\n在弹窗里选验证方式并输入验证码后点「继续」".into(),
                            status_warn: false,
                            suggest_login: false,
                            show_server: false,
                            method: 1,
                            hello_available: false,
                        });
                        std::thread::sleep(std::time::Duration::from_millis(500));
                    }
                    if let Some(path) = snap_path {
                        let _ = slint::invoke_from_event_loop(move || {
                            if !crate::vault_dialog::snapshot_current_to(&path) {
                                eprintln!("弹窗未打开，快照跳过");
                            }
                            let _ = slint::quit_event_loop();
                        });
                    }
                    return;
                }
                // --vault-fill-demo：填充下拉窗视觉自检（fixture 形态注入→等渲染→拍完即退）。
                if let Some(kind) = vault_fill_demo {
                    let _ = tx.send(AppEvt::VaultFillDemo(kind));
                    std::thread::sleep(std::time::Duration::from_millis(900));
                    if let Some(path) = snap_path {
                        let _ = slint::invoke_from_event_loop(move || {
                            if !crate::vault_fill::snapshot_current_to(&path) {
                                eprintln!("填充下拉窗未打开，快照跳过");
                            }
                            let _ = slint::quit_event_loop();
                        });
                    }
                    return;
                }
                // --batch-demo <off|fifo|lifo>：批次模式三处配色回归自检（拍完即退）。
                //   顺序讲究：先 Toggle 显示弹窗（否则 refresh 不跑、列表是空的），
                //   等首刷完成再注入模式——注入会自己触发一次 refresh。
                if let Some(mode) = batch_demo {
                    let _ = tx.send(AppEvt::Toggle);
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    let _ = tx.send(AppEvt::BatchDemo(mode));
                    std::thread::sleep(std::time::Duration::from_millis(600));
                    if let Some(path) = snap_path {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(u) = popup_weak.upgrade() {
                                save_snapshot(u.window(), &path);
                            }
                            let _ = slint::quit_event_loop();
                        });
                    }
                    return;
                }
                // --shell-demo：注入「Shell 前台」形态，让 resolve_popup_anchor 走
                //   shell-workarea 固定定位分支（对照 pos_debug.log 验证）。
                if shell_demo {
                    crate::win_popup::set_shell_demo(true);
                }
                let _ = tx.send(AppEvt::Toggle);
                if let Some(q) = ui_query {
                    // 等弹窗完成显示与首次刷新，再按 60ms/字 输入（输入防抖 90ms，
                    // 逐字太快会与 flush 抢跑）。
                    // 空格发 `KeyEvt::Space` 而非 `Char(' ')`：真实链路上空格键就是
                    // 这个事件，逻辑层再按「检索态⇒分词符 / 空查询⇒预览」分流，
                    // 自检要覆盖的正是这条分支。
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    for ch in q.chars() {
                        let evt = if ch == ' ' {
                            crate::keyboard_hook::KeyEvt::Space
                        } else {
                            crate::keyboard_hook::KeyEvt::Char(ch)
                        };
                        let _ = tx.send(AppEvt::Key(evt));
                        std::thread::sleep(std::time::Duration::from_millis(60));
                    }
                }
                if let Some(path) = snap_path {
                    std::thread::sleep(std::time::Duration::from_millis(900));
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(u) = popup_weak.upgrade() {
                            save_snapshot(u.window(), &path);
                        }
                        let _ = slint::quit_event_loop();
                    });
                }
            })?;
    }

    // 钩子已搬专用线程（2026-09-22，见 keyboard_hook::HOOK_TID 注释）：LL 钩子
    // 回调超时会被系统静默摘钩，Slint UI 线程跑重活时必卡——专用线程只跑消息
    // 循环，回调微秒级，摘钩概率趋零。看门狗保留为兜底，降频到 30s。
    // heal_stuck_modifiers：reinstall 的毫秒级无钩间隙若吞了一次修饰键 keyup，
    // 会导致「弹窗可见期间所有普通键被当成修饰组合放行」—— 30s 内自愈。
    let _hook_watchdog = {
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(30),
            || {
                crate::keyboard_hook::reinstall();
                crate::mouse_hook::reinstall();
                crate::keyboard_hook::heal_stuck_modifiers();
            },
        );
        timer
    };

    // 等价 WPF 版 ShutdownMode="OnExplicitShutdown"：窗口全部隐藏也不退出
    slint::run_event_loop_until_quit().map_err(|e| anyhow::anyhow!("事件循环异常退出: {e}"))?;

    keyboard_hook::uninstall();
    policy::restore_win_v_history();
    // vault 常驻 bw serve 进程是 clipx 起的，退出时一起带走（不留孤儿占端口）。
    clipx_vault::serve::shutdown();
    let exit_settings = settings::load(&settings_path);
    if exit_settings.clear_history_on_exit {
        let n = store_for_exit.clear_all();
        eprintln!("退出清空历史：{n} 条");
    }
    Ok(())
}

/// 把窗口自身渲染成带 alpha 的 PNG（视觉回归自检用）。
/// 分层透明窗口抓不到阴影/圆角（BitBlt/PrintWindow 只出内容），
/// `take_snapshot` 是唯一能验证这类视觉的手段。
pub(crate) fn save_snapshot(window: &slint::Window, path: &str) {
    match window.take_snapshot() {
        Ok(buf) => {
            let (w, h) = (buf.width(), buf.height());
            match image::RgbaImage::from_raw(w, h, buf.as_bytes().to_vec()) {
                Some(img) => match img.save(path) {
                    Ok(()) => eprintln!("snapshot: {path} ({w}x{h})"),
                    Err(e) => eprintln!("snapshot 保存失败: {e}"),
                },
                None => eprintln!("snapshot 缓冲尺寸异常"),
            }
        }
        Err(e) => eprintln!("snapshot 失败: {e}"),
    }
}

fn spawn_hook_forwarder<T: Send + 'static>(
    name: &str,
    tx: mpsc::Sender<AppEvt>,
    rx: mpsc::Receiver<T>,
    map: impl Fn(T) -> AppEvt + Send + 'static,
) -> Result<()> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            while let Ok(evt) = rx.recv() {
                let _ = tx.send(map(evt));
            }
        })
        .context("启动钩子转发线程失败")?;
    Ok(())
}

/// 全局热键线程：注册集来自设置并可热更新（设置保存后重注册）。
/// 排除应用前台时吞掉触发（WPF `ExclusionApps`）；另保留 Ctrl+Alt+V 兼容键。
fn spawn_hotkey(
    evt_tx: mpsc::Sender<AppEvt>,
    initial: HotkeySet,
    update_rx: mpsc::Receiver<HotkeySet>,
) -> Result<()> {
    use global_hotkey::hotkey::HotKey;
    use global_hotkey::GlobalHotKeyEvent;

    std::thread::Builder::new()
        .name("clipx-hotkey".into())
        .spawn(move || {
            let manager = match global_hotkey::GlobalHotKeyManager::new() {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("热键管理器失败: {e}");
                    return;
                }
            };
            // id → (目标事件, 注册句柄)。
            let mut table: Vec<(u32, AppEvt, HotKey)> = Vec::new();

            let register_all = |set: &HotkeySet, table: &mut Vec<(u32, AppEvt, HotKey)>| {
                for (_, _, hk) in table.drain(..).collect::<Vec<_>>() {
                    let _ = manager.unregister(hk);
                }
                // 注册结果回投给逻辑线程：冲突时用户能被告知，而不是「按了没反应」。
                let mut ok = 0usize;
                let mut failed: Vec<String> = Vec::new();
                // 兼容键（M0 起肌肉记忆，非 WPF 项，恒注册）。
                use global_hotkey::hotkey::{Code, Modifiers};
                let compat = HotKey::new(
                    Some(Modifiers::CONTROL | Modifiers::ALT),
                    Code::KeyV,
                );
                if manager.register(compat).is_ok() {
                    table.push((compat.id(), AppEvt::Toggle, compat));
                    ok += 1;
                }
                for (hk, kind) in &set.entries {
                    let (Some(mods), Some(code)) =
                        (hotkey_modifiers(hk.modifiers), vk_to_code(hk.key))
                    else {
                        eprintln!("跳过不可注册热键: {}", hk.display());
                        failed.push(hk.display());
                        #[cfg(windows)]
                        crate::win_popup::append_debug_log(
                            "hotkey_debug.log",
                            &format!("register skip {kind:?} {}", hk.display()),
                        );
                        continue;
                    };
                    let key = HotKey::new(Some(mods), code);
                    let evt = match kind {
                        HotkeyKind::Clip => AppEvt::Toggle,
                        HotkeyKind::FileJump => AppEvt::PluginEvt {
                            plugin: crate::plugin::FILEJUMP_ID,
                            payload: crate::plugin::PluginPayload::FjToggle,
                        },
                        HotkeyKind::Batch => AppEvt::BatchCycle,
                        HotkeyKind::Vault => AppEvt::VaultShow,
                    };
                    if let Err(e) = manager.register(key) {
                        eprintln!("注册 {} 失败: {e}", hk.display());
                        failed.push(hk.display());
                        #[cfg(windows)]
                        crate::win_popup::append_debug_log(
                            "hotkey_debug.log",
                            &format!("register FAIL {kind:?} {}: {e}", hk.display()),
                        );
                    } else {
                        ok += 1;
                        table.push((key.id(), evt, key));
                        #[cfg(windows)]
                        crate::win_popup::append_debug_log(
                            "hotkey_debug.log",
                            &format!("register ok {kind:?} {} id={}", hk.display(), key.id()),
                        );
                    }
                }
                // 注册结果回投（用户改完快捷键立刻能看到「被占用」而不是干等）。
                let _ = evt_tx.send(AppEvt::HotkeyReport { ok, failed });
            };
            register_all(&initial, &mut table);

            let fire = |id: u32, table: &[(u32, AppEvt, HotKey)], evt_tx: &mpsc::Sender<AppEvt>| {
                // 排除应用前台时全局热键不触发。
                if crate::policy::is_foreground_excluded() {
                    return;
                }
                if let Some((_, evt, _)) = table.iter().find(|(i, _, _)| *i == id) {
                    // 弹窗可见时呼出热键的 keydown 走钩子 CycleNext/Toggle 决策
                    // （连打轮选，issue #5），全局 twin 会造成重复推进/误隐藏，
                    // 这里直接吞掉（Windows 才有吞键钩子；其它平台保持原样）。
                    #[cfg(windows)]
                    if matches!(evt, AppEvt::Toggle) && crate::keyboard_hook::is_visible() {
                        return;
                    }
                    #[cfg(windows)]
                    crate::win_popup::append_debug_log(
                        "hotkey_debug.log",
                        &format!("fire id={id} evt={evt:?}"),
                    );
                    let _ = evt_tx.send(match evt {
                        AppEvt::Toggle => AppEvt::Toggle,
                        AppEvt::BatchCycle => AppEvt::BatchCycle,
                        AppEvt::VaultShow => AppEvt::VaultShow,
                        other => other.clone(),
                    });
                }
            };

            // RegisterHotKey 的 WM_HOTKEY 只投到本线程窗口，必须自己泵。
            // 但**不能阻塞**在 GetMessageW：本线程只有 global-hotkey 的隐藏窗口，
            // 没有热键按下时一个消息都不会来，`update_rx` 就永远读不到 —— 表现就是
            // 设置里改完快捷键不重注册、必须重启程序（默认 Ctrl+` 被占用时尤其明显）。
            // 改为「有消息立即醒，无消息最多等 50ms」：热更新延迟上界 50ms，肉眼不可感。
            #[cfg(windows)]
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{
                    DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, TranslateMessage,
                    MSG, PM_REMOVE, QS_ALLINPUT, WM_QUIT,
                };
                let receiver = GlobalHotKeyEvent::receiver();
                let mut msg = MSG::default();
                'pump: loop {
                    MsgWaitForMultipleObjects(None, false, 50, QS_ALLINPUT);
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        if msg.message == WM_QUIT {
                            break 'pump;
                        }
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    while let Ok(ev) = receiver.try_recv() {
                        if ev.state() == global_hotkey::HotKeyState::Pressed {
                            fire(ev.id(), &table, &evt_tx);
                        }
                    }
                    // 设置保存后的热更新（drain 取最新）。
                    let mut pending: Option<HotkeySet> = None;
                    while let Ok(s) = update_rx.try_recv() {
                        pending = Some(s);
                    }
                    if let Some(s) = pending {
                        register_all(&s, &mut table);
                    }
                }
            }
            #[cfg(not(windows))]
            {
                use std::time::Duration;
                let receiver = GlobalHotKeyEvent::receiver();
                loop {
                    while let Ok(ev) = receiver.try_recv() {
                        if ev.state() == global_hotkey::HotKeyState::Pressed {
                            fire(ev.id(), &table, &evt_tx);
                        }
                    }
                    let mut pending: Option<HotkeySet> = None;
                    while let Ok(s) = update_rx.try_recv() {
                        pending = Some(s);
                    }
                    if let Some(s) = pending {
                        register_all(&s, &mut table);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            drop(manager);
        })
        .context("启动热键线程失败")?;
    Ok(())
}

fn spawn_processor(
    rx: mpsc::Receiver<ClipEvent>,
    store: Store,
    evt_tx: mpsc::Sender<AppEvt>,
    ocr: Option<OcrQueue>,
    rendition: preview_rendition::RenditionQueue,
    rendition_dir: std::path::PathBuf,
) -> Result<()> {
    std::thread::Builder::new()
        .name("clipx-processor".into())
        .spawn(move || {
            while let Ok(event) = rx.recv() {
                if crate::policy::is_capture_paused() || crate::policy::is_foreground_excluded() {
                    continue;
                }
                // M1 安全网关：密码管理器前台复制永不入库（静默丢弃，不记内容）。
                if crate::policy::is_password_manager_foreground() {
                    continue;
                }
                let src = crate::policy::foreground_app();
                // 隐私规则（§5.5）：标题命中不记录名单 → 整条丢弃；
                // 内容命中 → 仅文本类丢弃（图片/文件不检查内容）。
                if crate::policy::is_ignored_title(&crate::win_popup::foreground_title()) {
                    continue;
                }
                if let ClipEvent::Text(t) | ClipEvent::RichText { text: t, .. } = &event {
                    if crate::policy::is_ignored_content(t) {
                        continue;
                    }
                }
                let mut ready_jpeg = Vec::new();
                let entry = match event {
                    ClipEvent::Text(text) => NewEntry::from_text(text).with_source(src),
                    ClipEvent::Image {
                        blob,
                        width,
                        height,
                        mime,
                        thumb,
                        thumb_w,
                        thumb_h,
                        rendition_jpeg,
                    } => {
                        ready_jpeg = rendition_jpeg;
                        if thumb.is_empty() {
                            NewEntry::from_image(blob, width, height, mime).with_source(src)
                        } else {
                            NewEntry::from_image_with_thumb(
                                blob, width, height, mime, thumb, thumb_w, thumb_h,
                            )
                            .with_source(src)
                        }
                    }
                    ClipEvent::Files(paths) => NewEntry::from_files(paths).with_source(src),
                    ClipEvent::RichText { text, html } => {
                        NewEntry::from_rich_text(text, html).with_source(src)
                    }
                };
                let is_image = entry.kind == EntryKind::Image;
                match store.insert(entry) {
                    Ok(InsertOutcome::Inserted(id)) => {
                        if is_image && crate::policy::is_ocr_enabled() {
                            if let Some(q) = ocr.as_ref() {
                                q.enqueue(id);
                            }
                        }
                        if is_image {
                            if !ready_jpeg.is_empty() {
                                // 捕获时已压好，立刻落盘：复制完按空格走 Tier2。
                                preview_rendition::store_bytes(&rendition_dir, id, &ready_jpeg);
                            } else {
                                rendition.request(id);
                            }
                        }
                        let _ = evt_tx.send(AppEvt::ListChanged);
                    }
                    Ok(InsertOutcome::Bumped(_)) => {
                        let _ = evt_tx.send(AppEvt::ListChanged);
                    }
                    Err(e) => eprintln!("入库失败: {e:#}"),
                }
            }
        })
        .context("启动剪贴板处理线程失败")?;
    Ok(())
}

/// OCR 队列启动：引擎工厂在工作线程上调用（WinRT 引擎与线程绑定）。
/// 非 Windows 平台 M6/M7 接 Vision/Tesseract 前返回 None 等价队列（不启动）。
/// 拓展包（rapid feature）：Auto 调度器常驻，模型就绪即用，无模型回退系统引擎。
fn spawn_ocr(
    store: Store,
    evt_tx: mpsc::Sender<AppEvt>,
    enabled: bool,
    mode: clipx_ocr::OcrEngineMode,
    settings_path: &std::path::Path,
) -> Result<Option<OcrQueue>> {
    crate::policy::set_ocr_enabled(enabled);
    // Windows 始终拉起队列，入队由 is_ocr_enabled 门控，设置可热切换。
    #[cfg(not(windows))]
    if !enabled {
        return Ok(None);
    }
    #[cfg(windows)]
    {
        // 拓展包未编译时 rapid 模式回退系统引擎（设置页不提供该选项，手改配置也安全）。
        #[cfg(not(feature = "ocr-rapid"))]
        if mode == clipx_ocr::OcrEngineMode::Rapid {
            eprintln!("OCR拓展包未编译进此版本，已回退系统引擎");
        }
        let model_dir: std::path::PathBuf = {
            #[cfg(feature = "ocr-rapid")]
            {
                crate::ocr_pack::models_dir(settings_path)
            }
            #[cfg(not(feature = "ocr-rapid"))]
            {
                let _ = settings_path;
                std::path::PathBuf::new()
            }
        };
        let queue = OcrQueue::spawn(
            store,
            move || {
                Some(Box::new(clipx_ocr::AutoOcrEngine::new(mode, model_dir.clone()))
                    as Box<dyn clipx_ocr::OcrEngine>)
            },
            move || {
                let _ = evt_tx.send(AppEvt::OcrDone);
            },
        )
        .context("启动 OCR 队列失败")?;
        return Ok(Some(queue));
    }
    #[cfg(not(windows))]
    #[cfg(not(feature = "ocr-rapid"))]
    {
        let engine_factory = || None;
        let queue = OcrQueue::spawn(store, engine_factory, move || {
            let _ = evt_tx.send(AppEvt::OcrDone);
        })
        .context("启动 OCR 队列失败")?;
        return Ok(Some(queue));
    }
    #[cfg(not(windows))]
    #[cfg(feature = "ocr-rapid")]
    {
        // 拓展包构建：模型就绪才拉调度器，否则沿用旧行为（None 等价队列）。
        let dir = crate::ocr_pack::models_dir(settings_path);
        if !matches!(
            mode,
            clipx_ocr::OcrEngineMode::Auto | clipx_ocr::OcrEngineMode::Rapid
        ) || !clipx_ocr::rapid::models_ready(&dir)
        {
            let engine_factory = || None;
            let queue = OcrQueue::spawn(store, engine_factory, move || {
                let _ = evt_tx.send(AppEvt::OcrDone);
            })
            .context("启动 OCR 队列失败")?;
            return Ok(Some(queue));
        }
        let queue = OcrQueue::spawn(
            store,
            move || {
                Some(Box::new(clipx_ocr::AutoOcrEngine::new(mode, dir.clone()))
                    as Box<dyn clipx_ocr::OcrEngine>)
            },
            move || {
                let _ = evt_tx.send(AppEvt::OcrDone);
            },
        )
        .context("启动 OCR 队列失败")?;
        return Ok(Some(queue));
    }
}

#[cfg(windows)]
fn ensure_single_instance() -> bool {
    use windows::core::w;
    use windows::Win32::System::Threading::{
        CreateMutexW, OpenMutexW, SYNCHRONIZATION_ACCESS_RIGHTS,
    };

    // SYNCHRONIZE (0x00100000)：仅需等待权限判断实例是否存在
    const SYNCHRONIZE: SYNCHRONIZATION_ACCESS_RIGHTS = SYNCHRONIZATION_ACCESS_RIGHTS(0x00100000);

    unsafe {
        let restarting = std::env::args().any(|a| a == "--restart");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(if restarting { 3 } else { 0 });
        loop {
            if OpenMutexW(SYNCHRONIZE, false, w!("clipx-single-instance")).is_err() {
                break;
            }
            if !restarting || std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        match CreateMutexW(None, false, w!("clipx-single-instance")) {
            Ok(handle) => {
                // 句柄泄漏持有到进程退出，保证互斥体存活
                Box::leak(Box::new(handle));
                true
            }
            Err(_) => true,
        }
    }
}

#[cfg(not(windows))]
fn ensure_single_instance() -> bool {
    true
}

fn parse_seed_arg() -> Option<usize> {
    let mut args = std::env::args();
    while let Some(arg) = args.next() {
        if arg == "--seed" {
            return args.next().and_then(|v| v.parse().ok());
        }
    }
    None
}

fn parse_import_wpf_arg() -> Option<String> {
    let mut args = std::env::args();
    while let Some(arg) = args.next() {
        if arg == "--import-wpf" {
            return args.next();
        }
    }
    None
}

fn parse_everything_query_arg() -> Option<String> {
    let mut args = std::env::args();
    while let Some(arg) = args.next() {
        if arg == "--everything-query" {
            return args.next();
        }
    }
    None
}

/// Everything IPC 调试入口：`clipx --everything-query <表达式>`，
/// 输出结果数与耗时（验收脚本用它验证 WM_COPYDATA 链路连通性）。
fn everything_query_cli(expr: &str) -> Result<()> {
    // release 是 windows_subsystem，须挂到父控制台，否则 stdout 丢失、看起来像失败
    #[cfg(windows)]
    attach_parent_console();
    use clipx_everything::Engine;
    let to = std::time::Duration::from_millis(400);
    // 两枪：第一枪含布局协商（冷），第二枪是用户打字时真正走的路径（热）。
    // 只看第一枪会误判「慢」——协商是一次性的。
    let t0 = std::time::Instant::now();
    let cold = clipx_everything::query_engine(Engine::Everything, expr, 20, to);
    let cold_ms = t0.elapsed();
    let t1 = std::time::Instant::now();
    let warm = clipx_everything::query_engine(Engine::Everything, expr, 20, to);
    let warm_ms = t1.elapsed();
    match warm {
        Ok(r) => {
            let mut body = format!(
                "layout={} items={} total_items={} cold={cold_ms:?}({:?}) warm={warm_ms:?}\n",
                clipx_everything::debug_layout(),
                r.items.len(),
                r.total_items,
                cold.as_ref().map(|c| c.items.len()).map_err(|e| e.to_string()),
            );
            for it in r.items.iter().take(10) {
                body.push_str(&format!(
                    "  [{}] {}\n",
                    if it.is_folder { "D" } else { "F" },
                    it.full_path
                ));
            }
            emit_query_output(&body);
            Ok(())
        }
        Err(e) => {
            emit_query_output(&format!(
                "query failed: {e} (cold={cold_ms:?} warm={warm_ms:?} layout={})\n",
                clipx_everything::debug_layout()
            ));
            std::process::exit(2);
        }
    }
}

fn emit_query_output(text: &str) {
    eprint!("{text}");
    if let Ok(p) = std::env::var("CLIPX_QUERY_OUT") {
        if !p.is_empty() {
            let _ = std::fs::write(p, text);
        }
    }
}

#[cfg(windows)]
fn attach_parent_console() {
    use windows::Win32::System::Console::AttachConsole;
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// WPF 版历史迁移：clipboard_history.db → clipx.db（保留原时间戳，幂等可重跑）。
/// 首启自动导入走 `wpf_import::spawn_auto_import`，与本命令共用同一实现。
fn import_wpf(
    store: &Store,
    path: std::path::PathBuf,
    settings_path: &std::path::Path,
    settings: &settings::Settings,
) -> Result<()> {
    let out = wpf_import::run_import(store, &path, settings_path, settings)?;
    if out.inserted == 0 && out.skipped_dup == 0 {
        println!("WPF 库中无可迁移条目（坏行 {} 条）", out.bad);
        return Ok(());
    }
    println!(
        "迁移完成：新增 {} 条，跳过重复 {} 条，坏行跳过 {} 条",
        out.inserted, out.skipped_dup, out.bad
    );
    if let Some((max_items, max_image_items)) = out.limits {
        println!("容量设置已跟随 WPF：max_items={max_items} max_image_items={max_image_items}");
    }
    Ok(())
}

/// 万条压测基准（M3 验收：搜索 <100ms）：临时库 seed 10000 条，
/// 测入库吞吐与典型查询路径（空查询 / FTS 词 / 中文子串 / 拼音首字母）。
/// 激活 TSF 光标信标 profile（FORSESSION + DONTCARECURRENTINPUTLANGUAGE）。
///
/// 用户的活动输入法保持不变；信标以只读观察者身份注入所有 TSF 宿主进程。
#[cfg(windows)]
fn beacon_activate_cli() -> Result<()> {
    match crate::tsf_activate::activate_beacon() {
        Ok(()) => {
            println!("信标 profile 已激活（FORSESSION，未切换当前输入语言）");
        }
        Err(e) => {
            println!("激活失败: 0x{:08X} {}", e.code().0, e.message());
            println!("提示：信标需要先注册（scripts\\register_beacon_hklm.bat，管理员）");
            return Ok(());
        }
    }
    // 顺带打印活动 profile，验证「用户的输入法没被动过」。
    match crate::tsf_activate::active_profile() {
        Ok(p) => {
            println!(
                "当前活动键盘 profile: clsid={:?} profile={:?} langid=0x{:04X}",
                p.clsid, p.guidProfile, p.langid
            );
        }
        Err(e) => println!("读取活动 profile 失败: 0x{:08X}", e.code().0),
    }
    Ok(())
}

/// 打印信标共享内存里的最新 caret 测量（自检用）。
#[cfg(windows)]
fn beacon_status_cli() -> Result<()> {
    let pid = crate::tsf_caret::foreground_pid();
    println!("前台进程 pid={pid}");
    match crate::tsf_activate::active_profile() {
        Ok(p) => {
            println!(
                "当前活动键盘 profile: clsid={:?} profile={:?} langid=0x{:04X}",
                p.clsid, p.guidProfile, p.langid
            );
        }
        Err(e) => println!("读取活动 profile 失败: 0x{:08X}", e.code().0),
    }
    println!(
        "信标 profile 已注册: {}",
        crate::tsf_activate::beacon_available()
    );
    match crate::tsf_caret::request_caret(pid) {
        Some(c) => {
            println!(
                "caret: pid={} rect={:?} tick={} seq={} source={}",
                c.pid, c.rect, c.tick, c.seq, c.source
            );
            match crate::tsf_caret::to_screen_point(&c) {
                Some((x, y)) => println!("屏幕坐标: ({x}, {y})"),
                None => println!("屏幕坐标: 换算失败"),
            }
        }
        None => println!("信标无数据（信标未注入该进程，或该进程不是 TSF 宿主）"),
    }
    Ok(())
}

/// 路线乙自检：按需注入到当前前台进程，在目标进程内测一次 caret。
///
/// 不注册 profile、不碰输入法；用完即摘（UnhookWindowsHookEx）。
#[cfg(windows)]
fn beacon_inject_cli() -> Result<()> {
    use clipx_core::tsf_caret as proto;
    // `--beacon-inject [pid]`：可选指定目标进程；不传则用当前前台窗口。
    let explicit_pid: Option<u32> = std::env::args()
        .skip_while(|a| a != "--beacon-inject")
        .nth(1)
        .and_then(|s| s.parse().ok());
    let pid = explicit_pid.unwrap_or_else(crate::tsf_caret::foreground_pid);
    println!(
        "目标进程 pid={pid}{}",
        if explicit_pid.is_some() {
            "（显式指定）"
        } else {
            "（前台窗口）"
        }
    );
    println!("信标 DLL: {:?}", crate::tsf_inject::debug_dll_path());
    match crate::tsf_activate::active_profile() {
        Ok(p) => println!(
            "注入前活动 profile: clsid={:?} langid=0x{:04X}",
            p.clsid, p.langid
        ),
        Err(e) => println!("读取活动 profile 失败: 0x{:08X}", e.code().0),
    }
    let t0 = std::time::Instant::now();
    let measured = if explicit_pid.is_some() {
        crate::tsf_inject::measure_pid_caret(pid)
    } else {
        crate::tsf_inject::measure_foreground_caret()
    };
    match measured {
        Some((c, _)) => {
            println!(
                "注入测量成功: pid={} rect={:?} tick={} source={} ({:?})",
                c.pid, c.rect, c.tick, c.source, t0.elapsed()
            );
            println!("sane={} center={:?}", c.sane(), c.center());
            match crate::tsf_caret::to_screen_point(&c) {
                Some((x, y)) => println!("屏幕坐标: ({x}, {y})"),
                None => println!("屏幕坐标: 换算失败"),
            }
        }
        None => println!("注入测量无结果（不是 TSF 宿主 / 权限不足 / 超时）({:?})", t0.elapsed()),
    }
    match crate::tsf_activate::active_profile() {
        Ok(p) => println!(
            "注入后活动 profile: clsid={:?} langid=0x{:04X}（应与注入前一致）",
            p.clsid, p.langid
        ),
        Err(e) => println!("读取活动 profile 失败: 0x{:08X}", e.code().0),
    }
    let _ = proto::PROTOCOL_VERSION;
    Ok(())
}

/// TSF 信标「加载-卸载」循环探针（架构验证用）。
///
/// 目的：验证「信标 DLL 加载进宿主进程后，把活动输入法还给用户，
/// 信标能否继续常驻并持续测量」——这是零干扰形态的关键假设。
///
/// 步骤：激活信标 → 反激活信标 → 切回微信输入法 → 报告活动 profile。
#[cfg(windows)]
fn beacon_probe_cycle_cli() -> Result<()> {
    println!("== 1. 激活信标 profile ==");
    match crate::tsf_activate::activate_beacon() {
        Ok(()) => println!("   激活 ok"),
        Err(e) => println!("   激活失败: 0x{:08X} {}", e.code().0, e.message()),
    }
    std::thread::sleep(std::time::Duration::from_millis(800));
    if let Ok(p) = crate::tsf_activate::active_profile() {
        println!(
            "   活动 profile: clsid={:?} profile={:?} langid=0x{:04X}",
            p.clsid, p.guidProfile, p.langid
        );
    }

    println!("== 2. 反激活信标 profile ==");
    match crate::tsf_activate::deactivate_beacon() {
        Ok(()) => println!("   反激活 ok"),
        Err(e) => println!("   反激活失败: 0x{:08X} {}", e.code().0, e.message()),
    }
    std::thread::sleep(std::time::Duration::from_millis(300));

    println!("== 3. 切回微信输入法 ==");
    match crate::tsf_activate::activate_profile(
        &crate::tsf_activate::CLSID_WETYPE,
        &crate::tsf_activate::PROFILE_WETYPE,
        0x0804,
    ) {
        Ok(()) => println!("   已切回微信输入法"),
        Err(e) => println!("   切换失败: 0x{:08X} {}", e.code().0, e.message()),
    }
    std::thread::sleep(std::time::Duration::from_millis(500));
    if let Ok(p) = crate::tsf_activate::active_profile() {
        println!(
            "   活动 profile: clsid={:?} profile={:?} langid=0x{:04X}",
            p.clsid, p.guidProfile, p.langid
        );
    }
    println!();
    println!("现在请启动一个新的应用（如记事本），然后跑 --beacon-status 看是否有数据。");
    Ok(())
}

fn bench() -> Result<()> {
    let tmp = std::env::temp_dir().join("clipx-bench.db");
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::remove_file(tmp.with_extension("db-wal"));
    let _ = std::fs::remove_file(tmp.with_extension("db-shm"));

    let store = Store::open(
        &tmp,
        StoreLimits {
            max_items: 100000,
            max_image_items: 1000,
        },
    )
    .context("打开基准库失败")?;

    const N: usize = 10000;
    let t = std::time::Instant::now();
    store.seed(N).context("写入基准数据失败")?;
    let seed_ms = t.elapsed().as_millis();

    let cases = [
        ("空查询（列表加载）", ""),
        ("FTS 英文词", "quick"),
        ("中文子串", "压测"),
        ("编号子串", "#999"),
    ];
    println!("== clipx bench（{N} 条，seed {seed_ms}ms）==");
    let mut worst: f64 = 0.0;
    for (name, q) in cases {
        let t = std::time::Instant::now();
        let mut hits = 0;
        for _ in 0..50 {
            hits = store.search(q, None, 2000).len();
        }
        let avg_us = t.elapsed().as_micros() as f64 / 50.0;
        let avg_ms = avg_us / 1000.0;
        worst = worst.max(avg_ms);
        println!("{name:<14} avg {avg_ms:7.2}ms  hits {hits}");
    }
    println!("最慢路径 {worst:.2}ms（验收线 100ms）");
    let _ = std::fs::remove_file(&tmp);
    Ok(())
}

fn default_db_path() -> Result<std::path::PathBuf> {
    let exe = std::env::current_exe().context("定位可执行文件失败")?;
    let dir = exe.parent().context("无法获取程序目录")?;
    Ok(dir.join("Data").join("clipx.db"))
}

fn default_settings_path() -> Result<std::path::PathBuf> {
    let exe = std::env::current_exe().context("定位可执行文件失败")?;
    let dir = exe.parent().context("无法获取程序目录")?;
    Ok(dir.join("Data").join("settings.json"))
}
