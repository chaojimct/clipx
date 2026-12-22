//! 把资源管理器预览窗格委托给 Clipx 主进程的 GPUI 预览浮窗。
//!
//! 处理器（跑在低完整性 prevhost.exe）通过隐藏桥窗口 `ClipxExplorerPaneBridge`
//! 发 `WM_COPYDATA` 给主进程：`SHOW\t<child_hwnd>\t<owner_hwnd>\t<path>` 与
//! `HIDE\t<child_hwnd>`。桥不可用（主进程未启动/旧版本/策略拦截）时返回
//! `false`，调用方回退到本 DLL 内置 GDI 渲染，保证预览窗格不会空白。

use std::ffi::c_void;

/// 与主进程 `explorer_pane` 约定的消息魔数（"CLPX"）。
const MAGIC: usize = 0x434C_5058;

#[cfg(windows)]
fn find_bridge() -> Option<windows::Win32::Foundation::HWND> {
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    unsafe { FindWindowW(w!("ClipxExplorerPaneBridge"), None).ok() }
}

#[cfg(windows)]
fn send_payload(child: isize, payload: &str) -> bool {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_COPYDATA,
    };
    let Some(bridge) = find_bridge() else {
        return false;
    };
    let mut bytes = payload.as_bytes().to_vec();
    bytes.push(0);
    let cds = COPYDATASTRUCT {
        dwData: MAGIC,
        cbData: bytes.len() as u32,
        lpData: bytes.as_mut_ptr() as *mut c_void,
    };
    let mut result: usize = 0;
    let lr = unsafe {
        SendMessageTimeoutW(
            bridge,
            WM_COPYDATA,
            WPARAM(child as usize),
            LPARAM(&cds as *const _ as isize),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            150,
            Some(&mut result),
        )
    };
    lr.0 != 0 && result == 1
}

fn show_payload(child: isize, owner: isize, path: &str) -> String {
    format!("SHOW\t{child}\t{owner}\t{path}")
}

fn hide_payload(child: isize) -> String {
    format!("HIDE\t{child}")
}

/// 请求主进程用同一套 GPUI 引擎在 `child`（Explorer 预览窗格子窗口）区域
/// 展示 `path`。返回 `true` 表示已接管，处理器无需再画。
#[cfg(windows)]
pub fn show(child: isize, path: &str) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GA_ROOT};
    if child == 0 || path.is_empty() {
        return false;
    }
    let owner = unsafe { GetAncestor(HWND(child as *mut c_void), GA_ROOT) };
    let owner = owner.0 as isize;
    if owner == 0 {
        return false;
    }
    send_payload(child, &show_payload(child, owner, path))
}

#[cfg(not(windows))]
pub fn show(_child: isize, _path: &str) -> bool {
    false
}

/// 通知主进程隐藏该窗格对应的预览浮窗（销毁/卸载/换文件前调用）。
#[cfg(windows)]
pub fn hide(child: isize) {
    if child != 0 {
        let _ = send_payload(child, &hide_payload(child));
    }
}

#[cfg(not(windows))]
pub fn hide(_child: isize) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_tab_payload_with_utf8_path() {
        let p = show_payload(12, 34, "C:\\文档\\a b.xlsx");
        assert_eq!(p, "SHOW\t12\t34\tC:\\文档\\a b.xlsx");
        assert_eq!(hide_payload(12), "HIDE\t12");
    }
}