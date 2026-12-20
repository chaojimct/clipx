use anyhow::Result;
use clipboard_rs::{Clipboard, ClipboardContent, ClipboardContext};

/// 高完整性目标检测（UIPI）：目标进程 IL 高于本进程时，`SendInput` 合成的
/// 按键会被系统静默吞掉（剪贴板本身跨 IL 可用，只是模拟按键到不了）。
/// 调用方此时应跳过 `send_paste`，明确告诉用户手动 Ctrl+V（内容已在剪贴板）。
/// 纯判定：RID >= High(0x3000) 即高（Medium=0x2000，Low=0x1000）。
pub fn integrity_rid_is_high(rid: u32) -> bool {
    rid >= 0x3000
}

#[cfg(windows)]
fn integrity_rid_of_token(token: windows::Win32::Foundation::HANDLE) -> Option<u32> {
    use windows::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
        TokenIntegrityLevel, TOKEN_MANDATORY_LABEL,
    };
    unsafe {
        let mut len = 0u32;
        // 先取长度（预期 ERROR_INSUFFICIENT_BUFFER），再取 label。
        let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut len);
        if len == 0 || len > 1024 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr() as *mut _),
            len,
            &mut len,
        )
        .ok()?;
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let psid = label.Label.Sid;
        let cnt = *GetSidSubAuthorityCount(psid) as u32;
        if cnt == 0 {
            return None;
        }
        Some(*GetSidSubAuthority(psid, cnt - 1))
    }
}

/// 本进程完整性 RID（读不到按 Medium 算，不误报）。
#[cfg(windows)]
fn own_integrity_rid() -> u32 {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::TOKEN_QUERY;
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return 0x2000;
        }
        let rid = integrity_rid_of_token(token).unwrap_or(0x2000);
        let _ = CloseHandle(token);
        rid
    }
}

/// 目标窗口是否会吞掉我们的合成按键（Windows；其他平台恒 false）。
/// 取不到目标信息时按"不拦截"处理（宁可多发一次空键，不误报手动流程）。
#[cfg(windows)]
pub fn target_blocks_synthetic_input(target: isize) -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
    use windows::Win32::Security::TOKEN_QUERY;
    use windows::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow};

    if target == 0 {
        return false;
    }
    let own = own_integrity_rid();
    unsafe {
        let hwnd = HWND(target as *mut _);
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return false;
        }
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut token = HANDLE::default();
        let ok = OpenProcessToken(h, TOKEN_QUERY, &mut token).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return false;
        }
        let rid = integrity_rid_of_token(token);
        let _ = CloseHandle(token);
        match rid {
            Some(r) => integrity_rid_is_high(r) && r > own,
            None => false,
        }
    }
}

/// 粘贴：写回剪贴板（调用方负责先 arm ClipboardGate），隐藏弹窗后模拟 Ctrl+V 到前台应用。
/// 高 IL 目标（管理员窗口）会吞掉合成键——调用方先查
/// [`target_blocks_synthetic_input`]，命中则只写剪贴板 + 提示手动 Ctrl+V。
///
/// Windows 走**原子写 + 真实等待重试**（见 `write_clipboard_atomic`）。此前用
/// clipboard-rs 的 `clear()` + `set_text()`，是两次独立 OpenClipboard 周期 ——
/// clear 成功而 set 失败时剪贴板会被留成**空的**，且它的内部重试等于没有重试。
/// 这是「批量粘贴在 Cursor 里时好时坏、常常粘不出内容」的一条成因。
pub fn write_text(ctx: &ClipboardContext, text: &str) -> Result<()> {
    #[cfg(windows)]
    {
        let _ = ctx;
        use windows::Win32::System::Ole::CF_UNICODETEXT;
        let bytes = utf16_with_nul(text);
        write_clipboard_atomic(&[(CF_UNICODETEXT.0 as u32, bytes.as_slice())])
            .map_err(|e| anyhow::anyhow!("写回剪贴板失败: {e}"))
    }
    #[cfg(not(windows))]
    {
        ctx.clear()
            .map_err(|e| anyhow::anyhow!("清空剪贴板失败: {e}"))?;
        ctx.set_text(text.to_string())
            .map_err(|e| anyhow::anyhow!("写回剪贴板失败: {e}"))
    }
}

/// 非 Windows：无 UIPI 概念，恒不拦截。
#[cfg(not(windows))]
pub fn target_blocks_synthetic_input(_target: isize) -> bool {
    false
}

/// 图片粘贴：对齐 WPF `TrySetClipboardDibNative`。
///
/// clipboard-rs 的 `set_image` 会先 `OpenClipboard(NULL)` 再 `to_png()` 重编码，
/// 持有期间剪贴板常被其它监听方关掉，随后 `SetClipboardData` 报
/// `OSError(1418) 线程没有打开的剪贴板`。必须先在剪贴板外转好 DIB，再在
/// 同一次 Open 周期内快速写入 CF_DIB + PNG。
pub fn write_image(ctx: &ClipboardContext, png: &[u8]) -> Result<()> {
    #[cfg(windows)]
    {
        match write_image_native(png) {
            Ok(()) => Ok(()),
            Err(e) => {
                eprintln!("原生写图失败，回退临时文件 HDROP: {e}");
                write_temp_files(ctx, &[("clipx-paste.png".into(), png.to_vec())])
            }
        }
    }
    #[cfg(not(windows))]
    {
        use clipboard_rs::common::RustImage;
        let img = clipboard_rs::common::RustImageData::from_bytes(png)
            .map_err(|e| anyhow::anyhow!("图片解码失败: {e}"))?;
        ctx.set_image(img)
            .map_err(|e| anyhow::anyhow!("写回图片剪贴板失败: {e}"))
    }
}

/// 文件列表粘贴：CF_HDROP 写回（对应 WPF SetFileDropList；set_files 自带 clear）。
pub fn write_files(ctx: &ClipboardContext, paths: &[String]) -> Result<()> {
    ctx.set_files(paths.to_vec())
        .map_err(|e| anyhow::anyhow!("写回文件列表剪贴板失败: {e}"))
}

/// 富文本写入的外层重试参数：与 `write_clipboard_atomic` 同一量级（20 × 15ms ≈ 300ms）。
const RICH_TEXT_ATTEMPTS: usize = 20;
const RICH_TEXT_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(15);

/// 富文本粘贴：清空后写 CF_UNICODETEXT 投影 + HTML Format，
/// 纯文本目标拿投影、富文本目标还原格式（Word/浏览器）。
pub fn write_rich_text(ctx: &ClipboardContext, text: &str, html: &str) -> Result<()> {
    // set_text / set_html 各自会 EmptyClipboard，后写的 HTML 会把纯文本冲掉，
    // 记事本等只认 CF_UNICODETEXT 的目标就会贴出空串。必须一次写入两种格式。
    // （ClipboardContent 不是 Clone，重试时重新构造。）
    // CF_HTML 头的生成仍交给 clipboard-rs（格式细节多、Word/浏览器兼容性敏感，
    // 不在这里重造），但补一层**真实等待**的外层重试 —— 它自己的重试只 Sleep(0)，
    // 等于没有重试（见 `write_clipboard_atomic` 的注释）。富文本多来自图片/网页复制，
    // 一样会撞上目标应用异步读剪贴板的那个窗口。
    let mut last_err = None;
    for attempt in 0..RICH_TEXT_ATTEMPTS {
        let mut contents = vec![ClipboardContent::Text(text.to_string())];
        if !html.trim().is_empty() {
            contents.push(ClipboardContent::Html(html.to_string()));
        }
        match ctx.set(contents) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt + 1 < RICH_TEXT_ATTEMPTS {
                    std::thread::sleep(RICH_TEXT_RETRY_DELAY);
                }
            }
        }
    }
    let first = last_err
        .map(|e| e.to_string())
        .unwrap_or_else(|| "未知错误".to_string());
    // 重试仍失败 → 退化为纯文本（走原子写）
    ctx.set_text(text.to_string()).map_err(|e2| {
        anyhow::anyhow!("写回富文本失败: {first}（已重试 {RICH_TEXT_ATTEMPTS} 次）; 纯文本回退也失败: {e2}")
    })
}

/// 粘贴模拟前要抬起的修饰键 `(vk, extended)`。
/// Ctrl+1 快贴时 Ctrl 仍按着：不抬起，Shift+Insert 会变成 Ctrl+Shift+Insert，终端不认。
pub fn paste_modifier_releases(also_shift: bool, held: impl Fn(u16) -> bool) -> Vec<(u16, bool)> {
    const VK_LSHIFT: u16 = 0xA0;
    const VK_RSHIFT: u16 = 0xA1;
    const VK_CONTROL: u16 = 0x11;
    const VK_LCONTROL: u16 = 0xA2;
    const VK_RCONTROL: u16 = 0xA3;
    const VK_MENU: u16 = 0x12;
    const VK_LWIN: u16 = 0x5B;
    const VK_RWIN: u16 = 0x5C;
    let mut out = Vec::new();
    if also_shift {
        if held(VK_LSHIFT) {
            out.push((VK_LSHIFT, false));
        }
        if held(VK_RSHIFT) {
            out.push((VK_RSHIFT, false));
        }
    }
    if held(VK_CONTROL) || held(VK_LCONTROL) || held(VK_RCONTROL) {
        out.push((VK_CONTROL, false));
        if held(VK_LCONTROL) {
            out.push((VK_LCONTROL, false));
        }
        if held(VK_RCONTROL) {
            out.push((VK_RCONTROL, false));
        }
    }
    if held(VK_MENU) {
        out.push((VK_MENU, false));
    }
    if held(VK_LWIN) {
        out.push((VK_LWIN, true));
    }
    if held(VK_RWIN) {
        out.push((VK_RWIN, true));
    }
    out
}

#[cfg(windows)]
pub fn send_paste(mode: &str) {
    if mode == "ShiftInsert" {
        send_shift_insert();
    } else {
        send_ctrl_v();
    }
}

/// 行内补全：删掉已键入的 N 个字符（SendInput Backspace × N）。
#[cfg(windows)]
pub fn send_backspaces(n: usize) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_BACK,
    };
    if n == 0 {
        return;
    }
    release_held_modifiers(true);
    std::thread::sleep(std::time::Duration::from_millis(1));
    let mut inputs = Vec::with_capacity(n * 2);
    for _ in 0..n.min(64) {
        let down = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_BACK,
                    ..Default::default()
                },
            },
        };
        let mut ki_up = KEYBDINPUT {
            wVk: VK_BACK,
            ..Default::default()
        };
        ki_up.dwFlags = KEYEVENTF_KEYUP;
        let up = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: ki_up },
        };
        inputs.push(down);
        inputs.push(up);
    }
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// macOS：kVK_Delete（0x33）× N，最多 64 次（与 Windows 同上限）。
#[cfg(target_os = "macos")]
pub fn send_backspaces(n: usize) {
    for _ in 0..n.min(64) {
        cg::send_chord(0x33, 0);
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn send_backspaces(_n: usize) {}

/// 回放一个被吞掉的按键（组字中误吞时的补偿）：原样按下再抬起。
/// 注入键自带 LLKHF_INJECTED，我们的钩子会直接放行，不会自循环。
#[cfg(windows)]
pub fn send_vk_tap(vk: u16) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
    };
    let down = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                ..Default::default()
            },
        },
    };
    let mut ki_up = KEYBDINPUT {
        wVk: VIRTUAL_KEY(vk),
        ..Default::default()
    };
    ki_up.dwFlags = KEYEVENTF_KEYUP;
    let up = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: ki_up },
    };
    let inputs = [down, up];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// macOS：Windows VK → mac 虚拟键码后回放（只覆盖行内/填充会重放的那几个键）。
#[cfg(target_os = "macos")]
pub fn send_vk_tap(vk: u16) {
    let kc = match vk {
        0x1B => 0x35, // Esc
        0x0D => 0x24, // Return
        0x09 => 0x30, // Tab
        0x26 => 0x7E, // Up
        0x28 => 0x7D, // Down
        0x25 => 0x7B, // Left
        0x27 => 0x7C, // Right
        0x08 => 0x33, // Delete（退格）
        _ => return,
    };
    cg::send_chord(kc, 0);
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn send_vk_tap(_vk: u16) {}

/// 逐字打出（SendInput Unicode）：剪贴板被目标劫持/禁用时的降级
/// （RDP/部分游戏/禁粘贴框）。调用方保证前台已就位、修饰键已松开。
/// 按字符切 UTF-16 单元逐个 down+up（代理对不断裂），64 字一块 + 1ms 间隔；
/// 超 4096 字截断（防失控长串卡住目标）。
#[cfg(windows)]
pub fn send_unicode_text(text: &str) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        KEYEVENTF_UNICODE,
    };
    release_held_modifiers(true);
    std::thread::sleep(std::time::Duration::from_millis(1));
    let mut buf = Vec::with_capacity(128);
    let mut count = 0usize;
    let flush = |buf: &mut Vec<INPUT>| {
        if buf.is_empty() {
            return;
        }
        unsafe {
            SendInput(buf, std::mem::size_of::<INPUT>() as i32);
        }
        buf.clear();
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    for ch in text.chars() {
        if count >= 4096 {
            break;
        }
        count += 1;
        let mut units = [0u16; 2];
        for u in ch.encode_utf16(&mut units) {
            let down = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0),
                        wScan: *u,
                        dwFlags: KEYEVENTF_UNICODE,
                        ..Default::default()
                    },
                },
            };
            let mut ki_up = KEYBDINPUT {
                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0),
                wScan: *u,
                ..Default::default()
            };
            ki_up.dwFlags = KEYEVENTF_KEYUP | KEYEVENTF_UNICODE;
            let up = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: ki_up },
            };
            buf.push(down);
            buf.push(up);
            if buf.len() >= 128 {
                flush(&mut buf);
            }
        }
    }
    flush(&mut buf);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn send_unicode_text(_text: &str) {}

/// macOS：CGEvent 携带 Unicode 串逐块打出（与 Windows 同口径：超 4096 字截断）。
#[cfg(target_os = "macos")]
pub fn send_unicode_text(text: &str) {
    cg::send_unicode(text);
}

/// macOS：合成一次带修饰的按键（mac 虚拟键码 + CGEventFlags 位）。
#[cfg(target_os = "macos")]
pub fn mac_send_chord(keycode: u16, flags: u64) {
    cg::send_chord(keycode, flags);
}

// ===== macOS：CGEvent Cmd+V（需辅助功能权限，M6a 引导授权） =====

#[cfg(target_os = "macos")]
mod cg {
    //! servo core-graphics 绑定：合成 Cmd+V 键事件，投递到 HID 层。
    use core_graphics::event::{CGEvent, CGEventTapLocation};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

    /// kVK_Command = 55，kVK_V = 9（HIToolbox Events.h 固有值）。
    const VK_COMMAND: u16 = 55;
    const VK_V: u16 = 9;

    pub(super) fn send_cmd_v() {
        use core_graphics::event::{CGEventFlags, EventField};
        let Ok(source) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) else {
            eprintln!("粘贴：CGEventSource 创建失败（检查辅助功能权限）");
            return;
        };
        // 自家注入打标记：键盘钩子（EventTap）见到直接放行，批量推进也不把它当用户的 Cmd+V。
        let post = |e: &CGEvent, flags: CGEventFlags| {
            e.set_flags(flags);
            e.set_integer_value_field(
                EventField::EVENT_SOURCE_USER_DATA,
                crate::keyboard_hook::MAC_INJECT_MAGIC,
            );
            e.post(CGEventTapLocation::HID);
        };
        let cmd = CGEventFlags::CGEventFlagCommand;
        let none = CGEventFlags::CGEventFlagNull;
        if let Ok(cmd_down) = CGEvent::new_keyboard_event(source.clone(), VK_COMMAND, true) {
            post(&cmd_down, cmd);
        }
        if let Ok(v_down) = CGEvent::new_keyboard_event(source.clone(), VK_V, true) {
            post(&v_down, cmd);
        }
        if let Ok(v_up) = CGEvent::new_keyboard_event(source.clone(), VK_V, false) {
            post(&v_up, cmd);
        }
        if let Ok(cmd_up) = CGEvent::new_keyboard_event(source, VK_COMMAND, false) {
            post(&cmd_up, none);
        }
    }

    /// 合成一次按键（按下+抬起），`flags` 为 CGEventFlags 位（Cmd=0x10_0000、Shift=0x2_0000 …）。
    /// 修饰键直接打在主键事件的 flags 上，不额外合成修饰键按下，避免和用户手上按着的键打架。
    pub(super) fn send_chord(keycode: u16, flags: u64) {
        use core_graphics::event::{CGEventFlags, EventField};
        let Ok(source) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) else {
            eprintln!("合成按键：CGEventSource 创建失败（检查辅助功能权限）");
            return;
        };
        for down in [true, false] {
            if let Ok(e) = CGEvent::new_keyboard_event(source.clone(), keycode, down) {
                e.set_flags(CGEventFlags::from_bits_truncate(flags));
                e.set_integer_value_field(
                    EventField::EVENT_SOURCE_USER_DATA,
                    crate::keyboard_hook::MAC_INJECT_MAGIC,
                );
                e.post(CGEventTapLocation::HID);
            }
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
    }

    pub(super) fn send_unicode(text: &str) {
        use core_graphics::event::EventField;
        let Ok(source) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) else {
            eprintln!("逐字输入：CGEventSource 创建失败（检查辅助功能权限）");
            return;
        };
        let chars: Vec<char> = text.chars().take(4096).collect();
        // CGEventKeyboardSetUnicodeString 单事件上限约 20 个 UTF-16 单元（代理对算两个）。
        for chunk in chars.chunks(8) {
            let s: String = chunk.iter().collect();
            for down in [true, false] {
                if let Ok(e) = CGEvent::new_keyboard_event(source.clone(), 0, down) {
                    e.set_string(&s);
                    e.set_integer_value_field(
                        EventField::EVENT_SOURCE_USER_DATA,
                        crate::keyboard_hook::MAC_INJECT_MAGIC,
                    );
                    e.post(CGEventTapLocation::HID);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

#[cfg(target_os = "macos")]
pub fn send_paste(_mode: &str) {
    // mac 终端同样用 Cmd+V，ShiftInsert 模式不适用
    cg::send_cmd_v();
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn send_paste(_mode: &str) {}

#[cfg(windows)]
fn vk_physically_down(vk: u16) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    unsafe { (GetAsyncKeyState(vk as i32) as u16) & 0x8000 != 0 }
}

#[cfg(windows)]
fn keyup_input(vk: u16, extended: bool) -> windows::Win32::UI::Input::KeyboardAndMouse::INPUT {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
        VIRTUAL_KEY,
    };
    let mut flags = KEYEVENTF_KEYUP;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

/// 先抬起仍按着的修饰键，再发粘贴组合（对齐 WPF SendCtrlVPaste / SendShiftInsertPaste）。
#[cfg(windows)]
fn release_held_modifiers(also_shift: bool) {
    use windows::Win32::UI::Input::KeyboardAndMouse::SendInput;
    let keys = paste_modifier_releases(also_shift, vk_physically_down);
    if keys.is_empty() {
        return;
    }
    let inputs: Vec<_> = keys
        .iter()
        .map(|(vk, ext)| keyup_input(*vk, *ext))
        .collect();
    unsafe {
        SendInput(&inputs, std::mem::size_of::<windows::Win32::UI::Input::KeyboardAndMouse::INPUT>() as i32);
    }
    std::thread::sleep(std::time::Duration::from_millis(1));
}

#[cfg(windows)]
pub fn send_ctrl_v() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
        VK_CONTROL, VK_V,
    };

    fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
        let ki = KEYBDINPUT {
            wVk: vk,
            dwFlags: if up {
                KEYEVENTF_KEYUP
            } else {
                Default::default()
            },
            ..Default::default()
        };
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        }
    }

    release_held_modifiers(true);
    let inputs = [
        key(VK_CONTROL, false),
        key(VK_V, false),
        key(VK_V, true),
        key(VK_CONTROL, true),
    ];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(windows)]
fn send_shift_insert() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_INSERT, VK_SHIFT,
    };

    fn key(vk: VIRTUAL_KEY, up: bool, extended: bool) -> INPUT {
        let mut flags = if up {
            KEYEVENTF_KEYUP
        } else {
            Default::default()
        };
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        let ki = KEYBDINPUT {
            wVk: vk,
            dwFlags: flags,
            ..Default::default()
        };
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        }
    }

    // Insert 是扩展键；不带 EXTENDEDKEY 时终端往往收不到 Shift+Insert 粘贴。
    release_held_modifiers(false);
    let inputs = [
        key(VK_SHIFT, false, false),
        key(VK_INSERT, false, true),
        key(VK_INSERT, true, true),
        key(VK_SHIFT, true, false),
    ];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// 段间等待目标消费剪贴板（对齐 WPF `WaitForTargetClipboardConsumeAsync`）。
#[cfg(windows)]
pub fn wait_clipboard_consumed(own_hwnd: isize, after_image: bool) {
    use windows::Win32::System::DataExchange::{
        GetClipboardSequenceNumber, GetOpenClipboardWindow,
    };
    let max_ms = if after_image { 600u128 } else { 350 };
    let start_seq = unsafe { GetClipboardSequenceNumber() };
    let t0 = std::time::Instant::now();
    while t0.elapsed().as_millis() < max_ms {
        std::thread::sleep(std::time::Duration::from_millis(12));
        let seq = unsafe { GetClipboardSequenceNumber() };
        if seq != start_seq {
            break;
        }
        let owner = unsafe {
            GetOpenClipboardWindow()
                .map(|h| h.0 as isize)
                .unwrap_or(0)
        };
        if owner != 0 && owner != own_hwnd {
            std::thread::sleep(std::time::Duration::from_millis(20));
            break;
        }
    }
}

#[cfg(not(windows))]
pub fn wait_clipboard_consumed(_own_hwnd: isize, _after_image: bool) {
    std::thread::sleep(std::time::Duration::from_millis(40));
}

#[cfg(not(windows))]
pub fn send_ctrl_v() {}

/// 终端粘贴：去掉 CR。Linux PTY 把 `\r` 显示成 `^M`；bash 里 Ctrl+V 是「下一键原样插入」，
/// 再按 Enter 就会打出 `^M`。系统 Shift+Insert / 终端自己的粘贴会拦快捷键，不会进 shell。
pub fn normalize_console_text(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn write_text_for_target(
    ctx: &ClipboardContext,
    text: &str,
    for_console: bool,
) -> Result<()> {
    if for_console {
        write_text(ctx, &normalize_console_text(text))
    } else {
        write_text(ctx, text)
    }
}

/// 窗口类是否终端宿主（conhost / Windows Terminal / mintty 等）。实现见 `clipx_host::quirks`。
pub fn is_terminal_class_name(class: &str) -> bool {
    clipx_host::quirks::is_terminal_class_name(class)
}

/// 进程名是否终端（对齐 WPF `PasteTargetHeuristics`，并补 SSH 客户端）。表见 `clipx_host::quirks`。
///
/// **不要**把 Cursor / VS Code 这类 Electron 编辑器加进来（v0.10.9 收回 9ae9c09 顺手加的三项）：
/// 它们的集成终端是画在主窗口里的（没有独立 HWND），按进程名判等于把「编辑器 / 对话输入框」
/// 也一起判成终端 —— 后果是这些窗口被强行改用 Shift+Insert、文本被去 CR。
/// VS Code 官方文档写明：Windows 下集成终端的复制粘贴就是 Ctrl+C / Ctrl+V
/// （只有 Linux 才是 Ctrl+Shift+V），所以这里加它们既没必要也有害。
pub fn is_terminal_process_name(s: &str) -> bool {
    clipx_host::quirks::is_terminal_process_name(s)
}

/// 目标像控制台时用 Shift+Insert（WPF PasteTargetHeuristics）。
pub fn paste_mode_for_target(hwnd: isize, configured: &str) -> &str {
    if is_console_target(hwnd) {
        "ShiftInsert"
    } else {
        configured
    }
}

pub fn is_console_target(hwnd: isize) -> bool {
    is_console_hwnd(hwnd)
}

fn is_console_hwnd(hwnd: isize) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetAncestor, GetWindow, GA_ROOT, GW_OWNER,
        };
        if hwnd == 0 {
            return false;
        }
        unsafe {
            let h = HWND(hwnd as *mut _);
            if hwnd_looks_terminal(h) {
                return true;
            }
            if let Ok(owner) = GetWindow(h, GW_OWNER) {
                if !owner.0.is_null() && hwnd_looks_terminal(owner) {
                    return true;
                }
            }
            let root = GetAncestor(h, GA_ROOT);
            if !root.0.is_null() && root != h && hwnd_looks_terminal(root) {
                return true;
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

#[cfg(windows)]
fn hwnd_looks_terminal(h: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    let mut buf = [0u16; 256];
    let class = unsafe {
        let n = GetClassNameW(h, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    };
    if is_terminal_class_name(&class) {
        return true;
    }
    is_terminal_process_name(&hwnd_exe_stem(h))
}

#[cfg(windows)]
fn hwnd_exe_stem(h: windows::Win32::Foundation::HWND) -> String {
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(h, Some(&mut pid));
    }
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let name = if QueryFullProcessImageNameW(
            proc,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
        {
            String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])
        } else {
            String::new()
        };
        let _ = windows::Win32::Foundation::CloseHandle(proc);
        name
    }
}

/// 落盘暂存目录（Explorer 粘贴落文件 + 图片回退 HDROP 共用）。
pub fn stage_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("clipx-paste")
}

/// 作为文件粘贴：落临时文件后写 CF_HDROP。
pub fn write_temp_files(ctx: &ClipboardContext, files: &[(String, Vec<u8>)]) -> anyhow::Result<()> {
    let dir = stage_dir();
    std::fs::create_dir_all(&dir)?;
    let mut paths = Vec::new();
    for (name, bytes) in files {
        let p = dir.join(name);
        std::fs::write(&p, bytes)?;
        paths.push(p.to_string_lossy().into_owned());
    }
    write_files(ctx, &paths)
}

const PNG_MAGIC: &[u8] = &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

/// CF_DIB：BITMAPINFOHEADER + 自下而上 32bpp BGRA（行已 4 字节对齐）。
fn rgba_to_dib(rgba: &image::RgbaImage) -> Result<Vec<u8>> {
    let w = rgba.width() as i32;
    let h = rgba.height() as i32;
    if w <= 0 || h <= 0 {
        anyhow::bail!("图片尺寸无效 {w}x{h}");
    }
    let stride = (w as usize) * 4;
    let pixel_bytes = stride * (h as usize);
    let mut dib = vec![0u8; 40 + pixel_bytes];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&w.to_le_bytes());
    dib[8..12].copy_from_slice(&h.to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&32u16.to_le_bytes());
    dib[20..24].copy_from_slice(&(pixel_bytes as u32).to_le_bytes());
    let src = rgba.as_raw();
    for y in 0..(h as usize) {
        let src_row = (h as usize - 1 - y) * stride;
        let dst_row = 40 + y * stride;
        for x in 0..(w as usize) {
            let s = src_row + x * 4;
            let d = dst_row + x * 4;
            dib[d] = src[s + 2];
            dib[d + 1] = src[s + 1];
            dib[d + 2] = src[s];
            dib[d + 3] = src[s + 3];
        }
    }
    Ok(dib)
}

fn encode_png_from_rgba(rgba: &image::RgbaImage) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(rgba.clone())
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|e| anyhow::anyhow!("PNG 编码失败: {e}"))?;
    Ok(out)
}

#[cfg(windows)]
fn write_image_native(blob: &[u8]) -> Result<()> {
    if blob.is_empty() {
        anyhow::bail!("图片数据为空");
    }
    let img = image::load_from_memory(blob).map_err(|e| anyhow::anyhow!("图片解码失败: {e}"))?;
    let rgba = img.to_rgba8();
    drop(img);
    let dib = rgba_to_dib(&rgba)?;
    let png: std::borrow::Cow<[u8]> = if blob.starts_with(PNG_MAGIC) {
        std::borrow::Cow::Borrowed(blob)
    } else {
        std::borrow::Cow::Owned(encode_png_from_rgba(&rgba)?)
    };
    drop(rgba);

    use windows::core::HSTRING;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
    };
    use windows::Win32::System::Ole::CF_DIB;

    let owner = {
        let raw = crate::mouse_hook::POPUP_HWND.load(std::sync::atomic::Ordering::SeqCst);
        if raw == 0 {
            None
        } else {
            Some(HWND(raw as *mut _))
        }
    };
    let png_fmt = unsafe { RegisterClipboardFormatW(&HSTRING::from("PNG")) };

    const ATTEMPTS: usize = 20;
    let mut last_err = None;
    for _ in 0..ATTEMPTS {
        if let Err(e) = unsafe { OpenClipboard(owner) } {
            last_err = Some(anyhow::anyhow!("OpenClipboard 失败: {e}"));
            std::thread::sleep(std::time::Duration::from_millis(15));
            continue;
        }
        let result = unsafe {
            (|| {
                EmptyClipboard().map_err(|e| anyhow::anyhow!("EmptyClipboard 失败: {e}"))?;
                set_clipboard_bytes(CF_DIB.0 as u32, &dib)?;
                if png_fmt != 0 {
                    // PNG 失败不阻断：Word/画图认 DIB，浏览器更爱 PNG。
                    if let Err(e) = set_clipboard_bytes(png_fmt, png.as_ref()) {
                        eprintln!("写 PNG 格式失败（已写入 DIB）: {e}");
                    }
                }
                Ok(())
            })()
        };
        let _ = unsafe { CloseClipboard() };
        match result {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("写图片剪贴板失败")))
}

#[cfg(windows)]
unsafe fn set_clipboard_bytes(format: u32, bytes: &[u8]) -> Result<()> {
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::SetClipboardData;
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

    if bytes.is_empty() {
        anyhow::bail!("剪贴板数据为空");
    }
    let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
        .map_err(|e| anyhow::anyhow!("GlobalAlloc 失败: {e}"))?;
    let ptr = GlobalLock(h);
    if ptr.is_null() {
        let _ = GlobalFree(Some(h));
        anyhow::bail!("GlobalLock 失败");
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
    let _ = GlobalUnlock(h);
    if let Err(e) = SetClipboardData(format, Some(HANDLE(h.0))) {
        let _ = GlobalFree(Some(h));
        anyhow::bail!("SetClipboardData({format}) 失败: {e}");
    }
    Ok(())
}

/// CF_UNICODETEXT 负载：UTF-16LE + 结束 NUL。
#[cfg(windows)]
fn utf16_with_nul(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() * 2 + 2);
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes.extend_from_slice(&[0, 0]);
    bytes
}

/// 在**同一次 OpenClipboard 周期内**清空并写完所有格式，失败则**真实等待**后重试。
///
/// 两个必须自己做的理由：
/// 1. **原子性**：clipboard-rs 的 `clear()` 与 `set_text()` 是两次独立 Open。
///    中间被抢或第二次失败，剪贴板就停在「已清空」状态 —— 用户按 Ctrl+V 粘出空内容。
/// 2. **重试要真的等**：clipboard-win 的 `new_attempts(10)` 每次失败只 `Sleep(0)`
///    （让出时间片、不等待），争抢下 10 次重试在微秒内跑完，等于没有重试。
///    WPF 老版用的 WinForms `Clipboard.SetText` 是 10 次 × 100ms 的真实等待，
///    所以同一个目标应用在老版能贴上、在 clipx 却时好时坏。
///
/// 为什么目标应用是 Electron（Cursor / VS Code 等）时格外容易撞上：它的粘贴走
/// 异步 IPC，读剪贴板的时刻会落到我们「松开粘贴键即写回」之后，两个进程的
/// OpenClipboard 重叠概率远高于原生应用（原生应用在按键同步阶段就已读完）。
#[cfg(windows)]
fn write_clipboard_atomic(items: &[(u32, &[u8])]) -> Result<()> {
    use std::time::Duration;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard};

    /// 20 × 15ms ≈ 300ms 上限：与 WPF 老版同一量级（10 × 100ms），
    /// 但不至于在真正写不进去时把 UI 卡住太久。
    const ATTEMPTS: usize = 20;
    const RETRY_DELAY: Duration = Duration::from_millis(15);

    let owner = {
        let raw = crate::mouse_hook::POPUP_HWND.load(std::sync::atomic::Ordering::SeqCst);
        if raw == 0 {
            None
        } else {
            Some(HWND(raw as *mut _))
        }
    };

    let mut last_err = None;
    for _ in 0..ATTEMPTS {
        if let Err(e) = unsafe { OpenClipboard(owner) } {
            last_err = Some(anyhow::anyhow!("OpenClipboard 失败: {e}"));
            std::thread::sleep(RETRY_DELAY);
            continue;
        }
        let result = unsafe {
            (|| {
                EmptyClipboard().map_err(|e| anyhow::anyhow!("EmptyClipboard 失败: {e}"))?;
                for (format, bytes) in items {
                    set_clipboard_bytes(*format, bytes)?;
                }
                Ok::<(), anyhow::Error>(())
            })()
        };
        let _ = unsafe { CloseClipboard() };
        match result {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(RETRY_DELAY);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("写剪贴板失败（重试 {ATTEMPTS} 次未成功）")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrity_rid_thresholds() {
        assert!(!integrity_rid_is_high(0x0000));
        assert!(!integrity_rid_is_high(0x1000)); // Low
        assert!(!integrity_rid_is_high(0x2000)); // Medium
        assert!(integrity_rid_is_high(0x3000)); // High
        assert!(integrity_rid_is_high(0x4000)); // System
    }

    #[cfg(windows)]
    #[test]
    fn own_integrity_rid_readable() {
        // 本进程一定能读到自己的 IL（通常 Medium，提权跑就是 High）。
        let rid = super::own_integrity_rid();
        assert!(rid == 0x2000 || rid == 0x3000, "rid={rid:#X}");
    }

    #[test]
    fn normalize_console_text_drops_cr() {        assert_eq!(normalize_console_text("wget foo\r\n"), "wget foo\n");
        assert_eq!(normalize_console_text("wget foo\r"), "wget foo\n");
        assert_eq!(normalize_console_text("a\rb"), "a\nb");
        assert_eq!(normalize_console_text("plain"), "plain");
    }

    #[test]
    fn terminal_class_and_process() {
        assert!(is_terminal_class_name("CASCADIA_HOSTING_WINDOW_CLASS"));
        assert!(is_terminal_class_name("ConsoleWindowClass"));
        assert!(!is_terminal_class_name("Chrome_WidgetWin_1"));
        assert!(is_terminal_process_name("WindowsTerminal.exe"));
        assert!(is_terminal_process_name("pwsh"));
        assert!(is_terminal_process_name(r"C:\Windows\System32\conhost.exe"));
        assert!(is_terminal_process_name("wezterm-gui"));
        assert!(!is_terminal_process_name("WorkBuddy.exe"));
        assert!(!is_terminal_process_name("msedge"));
        // Electron 编辑器不算终端：集成终端画在主窗口里，按进程名判会把编辑器/输入框
        // 一起判进去，把用户配置的 Ctrl+V 换成 Shift+Insert（Windows 下不需要）。
        assert!(!is_terminal_process_name("Cursor"));
        assert!(!is_terminal_process_name(r"C:\Program Files\cursor\Cursor.exe"));
        assert!(!is_terminal_process_name("Code.exe"));
        assert!(!is_terminal_process_name("Code - Insiders.exe"));
        assert_eq!(paste_mode_for_target(0, "CtrlV"), "CtrlV");
    }

    #[test]
    fn ctrl_digit_paste_releases_control() {
        let held = |vk| vk == 0x11;
        let rel = paste_modifier_releases(false, held);
        assert!(rel.iter().any(|(vk, _)| *vk == 0x11));
        assert!(!rel.iter().any(|(vk, _)| *vk == 0xA0));
    }

    #[test]
    fn ctrl_v_also_releases_shift() {
        let held = |vk| vk == 0x11 || vk == 0xA0;
        let rel = paste_modifier_releases(true, held);
        assert!(rel.iter().any(|(vk, _)| *vk == 0x11));
        assert!(rel.iter().any(|(vk, _)| *vk == 0xA0));
    }

    /// CF_UNICODETEXT 负载必须是 UTF-16LE 且以 NUL 结尾（可在任意环境跑）。
    #[cfg(windows)]
    #[test]
    fn utf16_payload_is_le_with_nul() {
        assert_eq!(utf16_with_nul("A"), vec![0x41, 0x00, 0x00, 0x00]);
        assert_eq!(utf16_with_nul("中"), vec![0x2D, 0x4E, 0x00, 0x00]);
        assert_eq!(utf16_with_nul(""), vec![0x00, 0x00]);
        // 代理对（emoji）按 UTF-16 编码成两个 code unit
        assert_eq!(utf16_with_nul("😀").len(), 6);
    }

    /// 真实剪贴板回归：**被别的线程占用时也必须写成功**，且内容完整。
    ///
    /// 这就是批量粘贴在 Cursor 里「有概率粘不出内容」的机器可验证版本 ——
    /// 旧实现（clipboard-rs 的 clear + set_text，重试只 Sleep(0)）在这里必然失败，
    /// 且会把剪贴板留成空的。
    ///
    /// ⚠️ **必须在能访问剪贴板的宿主机上跑**。工具宿主（沙箱）里的进程
    /// `OpenClipboard` 会直接返回 ERROR_ACCESS_DENIED(5)，测例会以「拒绝访问」失败 ——
    /// 那是环境限制、不是代码问题（已实测：该环境下连 PowerShell 的 `Get-Clipboard`
    /// 都报「所请求的剪贴板操作失败」，`GetOpenClipboardWindow` 为空）。
    ///
    /// 会短暂改写真实剪贴板（跑完还原文本），所以标 `#[ignore]`，手动跑：
    /// `cargo test -p clipx-app write_text_survives_contention -- --ignored`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn write_text_survives_contention() {
        use clipboard_rs::{Clipboard, ClipboardContext};
        use windows::Win32::System::DataExchange::{CloseClipboard, OpenClipboard};

        let ctx = ClipboardContext::new().expect("clipboard ctx");
        let original = ctx.get_text().unwrap_or_default();

        // 另一线程先 OpenClipboard 并持有 200ms：期间主线程的 OpenClipboard 必然失败。
        let holder = std::thread::spawn(move || unsafe {
            if OpenClipboard(None).is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(200));
                let _ = CloseClipboard();
                true
            } else {
                false
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(50)); // 让占用先发生

        let started = std::time::Instant::now();
        write_text(&ctx, "clipx-atomic-write-probe").expect("争抢下也应写成功");
        let elapsed = started.elapsed();

        assert!(
            holder.join().unwrap_or(false),
            "占用线程没拿到剪贴板，此测例无效"
        );
        assert_eq!(ctx.get_text().unwrap(), "clipx-atomic-write-probe");
        assert!(
            elapsed.as_millis() >= 15,
            "没走到重试路径（耗时 {elapsed:?}），此测例无效"
        );

        let _ = write_text(&ctx, &original); // 还原用户剪贴板
    }

    #[test]
    fn rgba_to_dib_is_bottom_up_bgra() {
        let mut img = image::RgbaImage::new(1, 2);
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 128]));
        img.put_pixel(0, 1, image::Rgba([0, 255, 0, 255]));
        let dib = rgba_to_dib(&img).expect("DIB");
        assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(dib[4..8].try_into().unwrap()), 1);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(dib[14..16].try_into().unwrap()), 32);
        // 自下而上：第一行像素是原图 y=1 的绿
        assert_eq!(&dib[40..44], &[0, 255, 0, 255]);
        assert_eq!(&dib[44..48], &[0, 0, 255, 128]);
    }
}
