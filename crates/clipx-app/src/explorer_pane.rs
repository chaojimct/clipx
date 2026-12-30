//! 资源管理器预览窗格桥接：接收 `clipx_preview_handler.dll` 发来的
//! `WM_COPYDATA`（SHOW/HIDE），把文件交给 `space_preview::open_pane()`
//! 由同一套 GPUI `xdoc-gpui` 渲染浮窗贴齐 Explorer 预览窗格。
//!
//! 为什么不用共享内存/管道：处理器运行在低完整性 `prevhost.exe`，而 Clipx
//! 可能是管理员进程；窗口消息过 UIPI 只需在桥窗口上显式放行 `WM_COPYDATA`
//! （`ChangeWindowMessageFilterEx`），无需额外 ACL 配置。

use std::sync::mpsc;
use std::time::Duration;

#[derive(Debug, PartialEq, Eq)]
enum BridgeCmd {
    Show {
        child: isize,
        owner: isize,
        path: String,
    },
    Hide {
        child: isize,
    },
}

/// 解析处理器发来的 UTF-8 文本命令：
/// `SHOW\t<child_hwnd>\t<owner_hwnd>\t<path>` / `HIDE\t<child_hwnd>`。
fn parse_cmd(text: &str) -> Option<BridgeCmd> {
    let text = text.trim_end_matches('\0');
    let mut parts = text.splitn(4, '\t');
    match parts.next()? {
        "SHOW" => {
            let child = parts.next()?.trim().parse::<isize>().ok()?;
            let owner = parts.next()?.trim().parse::<isize>().ok()?;
            let path = parts.next()?.to_string();
            if child == 0 || owner == 0 || path.trim().is_empty() {
                return None;
            }
            Some(BridgeCmd::Show { child, owner, path })
        }
        "HIDE" => {
            let child = parts.next()?.trim().parse::<isize>().ok()?;
            (child != 0).then_some(BridgeCmd::Hide { child })
        }
        _ => None,
    }
}

fn dispatch_cmd(cmd: BridgeCmd) {
    match cmd {
        BridgeCmd::Show { child, owner, path } => {
            crate::gpui_popup::pane_diag(format!(
                "[bridge-show] child=0x{child:X} owner=0x{owner:X} path={path}"
            ));
            crate::space_preview::open_pane(
                path,
                child,
                owner,
                crate::space_preview::current_style(),
            );
        }
        BridgeCmd::Hide { child } => {
            crate::gpui_popup::pane_diag(format!("[bridge-hide] child=0x{child:X}"));
            crate::space_preview::hide_pane(child);
        }
    }
}

/// 启动隐藏桥接窗口（独立线程自泵消息，不阻塞 GPUI 线程）。
/// 返回后 `FindWindowW("ClipxExplorerPaneBridge")` 即可命中。
#[cfg(windows)]
pub fn start_bridge() {
    let (tx, rx) = mpsc::channel::<isize>();
    let spawned = std::thread::Builder::new()
        .name("clipx-pane-bridge".into())
        .spawn(move || {
            use windows::core::w;
            use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
            use windows::Win32::System::DataExchange::COPYDATASTRUCT;
            use windows::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows::Win32::UI::WindowsAndMessaging::{
                ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DispatchMessageW,
                GetMessageW, RegisterClassW, MSGFLT_ALLOW, MSG, WM_COPYDATA, WNDCLASSW,
                WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
            };

            unsafe extern "system" fn wndproc(
                hwnd: HWND,
                msg: u32,
                wparam: WPARAM,
                lparam: LPARAM,
            ) -> LRESULT {
                if msg == WM_COPYDATA && lparam.0 != 0 {
                    let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
                    if cds.cbData > 0
                        && cds.cbData <= 64 * 1024
                        && !cds.lpData.is_null()
                    {
                        let bytes = unsafe {
                            std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)
                        };
                        let text = String::from_utf8_lossy(bytes);
                        if let Some(cmd) = parse_cmd(&text) {
                            dispatch_cmd(cmd);
                            return LRESULT(1);
                        }
                    }
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }

            let hmodule = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
            let hinstance = HINSTANCE(hmodule.0);
            let class_name = w!("ClipxExplorerPaneBridge");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance,
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = unsafe { RegisterClassW(&wc) };
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    class_name,
                    w!("clipx-pane-bridge"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(hinstance),
                    None,
                )
            };
            let Ok(hwnd) = hwnd else {
                let err = unsafe { windows::Win32::Foundation::GetLastError() };
                crate::win_popup::write_data_log(
                    "pane_bridge.log",
                    &format!("CreateWindowExW failed err={err:?}"),
                );
                let _ = tx.send(0);
                return;
            };
            unsafe {
                // 低完整性 prevhost → 中/高完整性 Clipx：显式放行 WM_COPYDATA。
                let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
            }
            let _ = tx.send(hwnd.0 as isize);
            let mut msg = MSG::default();
            loop {
                let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                if got.0 <= 0 {
                    break;
                }
                unsafe {
                    let _ = DispatchMessageW(&msg);
                }
            }
        });
    if spawned.is_ok() {
        let _ = rx.recv_timeout(Duration::from_secs(2));
    }
}

#[cfg(not(windows))]
pub fn start_bridge() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_show_and_hide_commands() {
        assert_eq!(
            parse_cmd("SHOW\t123\t456\tC:\\docs\\a (1).xlsx"),
            Some(BridgeCmd::Show {
                child: 123,
                owner: 456,
                path: "C:\\docs\\a (1).xlsx".into(),
            })
        );
        assert_eq!(parse_cmd("HIDE\t123"), Some(BridgeCmd::Hide { child: 123 }));
        assert_eq!(parse_cmd("SHOW\t0\t456\tx"), None);
        assert_eq!(parse_cmd("SHOW\t1\t2\t"), None);
        assert_eq!(parse_cmd("nope"), None);
    }
}