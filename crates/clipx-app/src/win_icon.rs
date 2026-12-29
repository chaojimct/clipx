//! 应用图标：让 clipx 在资源管理器 / 搜索 / 任务栏 / 各窗口标题栏上都有图标。
//!
//! 三件事原来都缺（2026-12-28 用户报「安装后根本没有图标」）：
//! 1. exe **没有内嵌图标资源**（仓库里明明有 `assets/clipboard.ico`，但没人把它编进
//!    二进制，于是资源管理器/搜索/任务栏全用系统默认的空白图标）；
//! 2. 窗口 **没设 `WM_SETICON`**（标题栏、Alt-Tab、任务栏按钮都拿不到图标）；
//! 3. Inno 安装脚本没有 `SetupIconFile`（安装器、快捷方式、卸载项也是空白）。
//!
//! 第 1、3 条在构建/打包脚本里解决（`build.rs` 用 `assets/clipx.rc` 编资源、
//! `scripts/clipx.iss` 补 `SetupIconFile`）；本文件负责第 2 条：把同一份 ico
//! 里的合适尺寸做成 HICON，挂到本进程每个顶层窗口上。
//!
//! 为什么不走 `LoadIconW(GetModuleHandleW(None), IDI_*)`：那要猜资源 id，
//! 而且 debug 构建（无资源）会静默失败。这里直接从 `include_bytes!` 解析 ICO
//! 目录项再 `CreateIconFromResourceEx`，与构建方式无关，纯解析部分还能单测。

/// ICO 里的一条图像（解出来的原始 DIB 字节，直接喂 `CreateIconFromResourceEx`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcoEntry {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

/// 图标资产（exe 资源与窗口图标同源）。
pub const APP_ICO: &[u8] = include_bytes!("../assets/clipboard.ico");

/// 解析 ICO 容器。格式：ICONDIR(6 字节) + N×ICONDIRENTRY(16 字节) + 图像数据。
pub fn parse_ico(data: &[u8]) -> Option<Vec<IcoEntry>> {
    if data.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([data[0], data[1]]);
    let kind = u16::from_le_bytes([data[2], data[3]]);
    let count = u16::from_le_bytes([data[4], data[5]]) as usize;
    // reserved 必须 0、type 必须 1（1=图标，2=光标）；0 条或越界都算坏文件。
    if reserved != 0 || kind != 1 || count == 0 || count > 64 {
        return None;
    }
    if data.len() < 6 + count * 16 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let e = 6 + i * 16;
        let b_width = data[e] as u32;
        let b_height = data[e + 1] as u32;
        // 规范里 0 表示 256（一个字节装不下 256）。
        let width = if b_width == 0 { 256 } else { b_width };
        let height = if b_height == 0 { 256 } else { b_height };
        let len = u32::from_le_bytes([data[e + 8], data[e + 9], data[e + 10], data[e + 11]]) as usize;
        let off =
            u32::from_le_bytes([data[e + 12], data[e + 13], data[e + 14], data[e + 15]]) as usize;
        if len == 0 || off.checked_add(len)? > data.len() {
            return None;
        }
        out.push(IcoEntry {
            width,
            height,
            bytes: data[off..off + len].to_vec(),
        });
    }
    Some(out)
}

/// 挑最合适的条目：优先「不小于 want 的最小者」，没有再退到最大的那个。
///
/// 大于目标尺寸交给系统缩放（Windows 缩小的观感明显好过放大模糊）。
pub fn pick_entry(entries: &[IcoEntry], want: u32) -> Option<&IcoEntry> {
    entries
        .iter()
        .filter(|e| e.width >= want)
        .min_by_key(|e| e.width)
        .or_else(|| entries.iter().max_by_key(|e| e.width))
}

/// 竖标签尺寸：小图标用 16、大图标（Alt-Tab / 任务栏按钮）用 48 起步。
const SMALL_WANT: u32 = 16;
const BIG_WANT: u32 = 48;

/// 给窗口挂上图标（同一 hwnd 只做一次；窗口销毁后 hwnd 复用不影响观感）。
#[cfg(windows)]
pub fn apply_once(hwnd_raw: isize) {
    imp::apply_once(hwnd_raw);
}

#[cfg(not(windows))]
pub fn apply_once(_hwnd_raw: isize) {}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconFromResourceEx, SendMessageW, ICON_BIG, ICON_SMALL, LR_DEFAULTCOLOR, WM_SETICON,
    };

    /// 做好的两个 HICON（以 isize 存，便于放进 OnceLock 共享）；
    /// 进程内泄漏这两枚图标是刻意的：`WM_SETICON` 不接管所有权，销毁就等于把图标撤了。
    fn icons() -> (isize, isize) {
        static CACHE: OnceLock<(isize, isize)> = OnceLock::new();
        *CACHE.get_or_init(|| {
            let entries = parse_ico(APP_ICO).unwrap_or_default();
            let small = pick_entry(&entries, SMALL_WANT).and_then(make_hicon);
            let big = pick_entry(&entries, BIG_WANT).and_then(make_hicon);
            (small.unwrap_or(0), big.unwrap_or(0))
        })
    }

    fn make_hicon(entry: &IcoEntry) -> Option<isize> {
        let h = unsafe {
            CreateIconFromResourceEx(
                &entry.bytes,
                true,
                0x0003_0000, // 3.0 格式
                entry.width as i32,
                entry.height as i32,
                LR_DEFAULTCOLOR,
            )
        }
        .ok()?;
        Some(h.0 as isize)
    }

    fn applied() -> &'static Mutex<HashSet<isize>> {
        static SET: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
        SET.get_or_init(|| Mutex::new(HashSet::new()))
    }

    pub(super) fn apply_once(hwnd_raw: isize) {
        if hwnd_raw == 0 {
            return;
        }
        {
            // 先查缓存再干活：这个函数挂在 `hwnd_raw()` 上，定位窗口时会反复进来。
            let mut guard = match applied().lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            if !guard.insert(hwnd_raw) {
                return;
            }
        }
        let (small, big) = icons();
        let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
        unsafe {
            if small != 0 {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_SMALL as usize)),
                    Some(LPARAM(small)),
                );
            }
            if big != 0 {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_BIG as usize)),
                    Some(LPARAM(big)),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bundled_icon() {
        let entries = parse_ico(APP_ICO).expect("assets/clipboard.ico 必须可解析");
        assert!(!entries.is_empty());
        // 每条尺寸都在合法范围，且是 user32 认识的两种载荷之一：
        // BITMAPINFOHEADER 形式的 DIB（biSize=40）或 PNG（Vista 起的 256 尺寸常用）。
        for e in &entries {
            assert!(e.width >= 1 && e.width <= 256, "width={}", e.width);
            assert!(e.height >= 1 && e.height <= 256, "height={}", e.height);
            assert!(e.bytes.len() > 40, "载荷太短");
            let is_png = e.bytes.starts_with(&[0x89, b'P', b'N', b'G']);
            let bi_size = u32::from_le_bytes([e.bytes[0], e.bytes[1], e.bytes[2], e.bytes[3]]);
            assert!(is_png || bi_size == 40, "既不是 PNG 也不是 DIB");
        }
    }

    #[test]
    fn picks_sensible_sizes() {
        let entries = parse_ico(APP_ICO).expect("parse");
        let small = pick_entry(&entries, SMALL_WANT).expect("小图标");
        let big = pick_entry(&entries, BIG_WANT).expect("大图标");
        assert!(small.width >= SMALL_WANT);
        assert!(big.width >= BIG_WANT);
        // 小图标不能被选成大图标：Windows 会把它缩得很糊。
        assert!(small.width <= big.width);
    }

    #[test]
    fn rejects_broken_containers() {
        assert!(parse_ico(&[]).is_none());
        assert!(parse_ico(&[0, 0, 1, 0]).is_none()); // 不足 6 字节
        // 类型不是 1（光标）→ 拒绝
        let cur = [0u8, 0, 2, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0, 4, 0, 0, 0, 0, 0, 0, 0];
        assert!(parse_ico(&cur).is_none());
        // 条目声明 16 字节但数据区越界 → 拒绝，不能 panic
        let mut truncated = vec![0u8, 0, 1, 0, 1, 0];
        truncated.extend_from_slice(&[16, 16, 0, 0, 1, 0, 32, 0, 0xE7, 0x03, 0, 0, 22, 0, 0, 0]);
        assert!(parse_ico(&truncated).is_none());
    }
}
