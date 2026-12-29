//! 剪贴板体检与修复（托盘「修复剪贴板」）。
//!
//! 系统剪贴板是**进程间独占句柄**：只要有一个程序调了 `OpenClipboard` 却没
//! `CloseClipboard`（远程桌面重定向进程 `rdpclip.exe` 卡死是最常见的一种），
//! 全系统所有应用的复制/粘贴都会失败，而 WIn32 返回的只有 `ERROR_ACCESS_DENIED`，
//! 用户完全看不出是谁占着（2026-12-28 用户报「系统剪贴板不可用」就是这个）。
//!
//! 本模块做两件事：
//! 1. `diagnose()`：反复尝试 `OpenClipboard` 判定是否真的被锁，并定位占用者
//!    （`GetOpenClipboardWindow` / `GetClipboardOwner` → hwnd → pid → 进程名 + 窗口类）。
//! 2. `repair()`：能打开就报健康；占用者是**系统剪贴板链**（窗口类
//!    `CLIPBRDWNDCLASS` 或进程 `rdpclip.exe`）时结束它并复检；其他程序只如实
//!    报告是谁占着——绝不擅自结束用户正在用的应用。
//!
//! 只做这两件事：不写剪贴板、不清历史、不改配置。

use std::time::{Duration, Instant};

/// 占用者分类：系统剪贴板链可以安全重启，其他程序只报告。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HolderKind {
    /// 远程桌面 / 剪贴板查看器链（rdpclip.exe、`CLIPBRDWNDCLASS` 窗口）
    SystemChain,
    /// 普通应用（用户正在用，不能强杀）
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub pid: u32,
    pub name: String,
    pub class: String,
    pub kind: HolderKind,
}

/// 修复结果（逻辑层据此选提示文案与颜色）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairOutcome {
    /// 剪贴板本来就能打开：无需修复
    Healthy,
    /// 结束卡死的系统剪贴板链后恢复正常
    Repaired { name: String },
    /// 被普通应用占用：如实报告，未强杀
    Locked { name: String, pid: u32 },
    /// 尝试修复但失败（权限不足 / 占用者消失后仍打不开）
    Failed { reason: String },
    /// 非 Windows 平台
    #[allow(dead_code)] // 仅非 Windows 分支构造；Windows 构建里保留以让逻辑层匹配一致
    Unsupported,
}

/// 占用者是否属于「可以安全重启的系统剪贴板链」。
///
/// **只认同进程名** `rdpclip(.exe)`（远程桌面剪贴板重定向，杀掉后系统按需重启）。
/// 窗口类 `CLIPBRDWNDCLASS` **不能**作为判据：很多普通应用（微信、输入法、
/// 各种剪贴板工具）也用这个类名注册自己的剪贴板监听窗，本机 2026-12-28 就抓到
/// `Weixin` 以 `CLIPBRDWNDCLASS` 持锁——按类名杀就是杀掉用户正在用的程序。
pub fn is_system_chain(_class: &str, proc_name: &str) -> bool {
    let n = proc_name.trim().to_ascii_lowercase();
    matches!(n.as_str(), "rdpclip.exe" | "rdpclip")
}

/// 尝试打开剪贴板（轮询到超时）：`true` = 当前没人独占。
///
/// 不用单次判定：交接瞬间（另一个程序刚好在写）也会失败，必须给它一点时间。
pub fn probe_open(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if try_open_once() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

/// 当前占用者（打不开剪贴板时用）。
#[allow(dead_code)] // 诊断入口：repair 内部走 imp::，这里留给 MCP/日志按需查询
pub fn current_holder() -> Option<Holder> {
    imp::current_holder()
}

/// 体检 + 修复。调用方应放在后台线程（最坏会等约 3 秒）。
pub fn repair() -> RepairOutcome {
    let outcome = imp::repair();
    crate::win_popup::write_data_log("clip_repair.log", &format!("{outcome:?}"));
    outcome
}

/// 强制修复：结束**指定**的占用进程（只由逻辑层在两段确认的第二段调用）。
///
/// 普通应用占着剪贴板时不会被自动结束——用户第二次确认后才走这里。执行前会
/// 重新确认「占用者还是不是这个 pid」，避免确认期间换了人、误杀别的程序。
pub fn force_kill(pid: u32) -> RepairOutcome {
    let outcome = imp::force_kill(pid);
    crate::win_popup::write_data_log("clip_repair.log", &format!("force: {outcome:?}"));
    outcome
}

#[cfg(windows)]
fn try_open_once() -> bool {
    use windows::Win32::System::DataExchange::{CloseClipboard, OpenClipboard};
    unsafe {
        if OpenClipboard(None).is_ok() {
            let _ = CloseClipboard();
            true
        } else {
            false
        }
    }
}

#[cfg(not(windows))]
fn try_open_once() -> bool {
    // 其他平台没有这种独占语义：恒视为可用。
    true
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, HWND};
    use windows::Win32::System::DataExchange::{GetClipboardOwner, GetOpenClipboardWindow};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetWindowThreadProcessId};

    fn class_of(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        let n = unsafe { GetClassNameW(hwnd, &mut buf) };
        String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())])
    }

    fn proc_name(pid: u32) -> String {
        if pid == 0 {
            return String::new();
        }
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return format!("pid:{pid}");
            };
            let mut buf = [0u16; 260];
            let mut len = buf.len() as u32;
            let name = if QueryFullProcessImageNameW(
                h,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok()
            {
                let full = String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]);
                full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string()
            } else {
                format!("pid:{pid}")
            };
            let _ = CloseHandle(h);
            name
        }
    }

    fn holder_of(hwnd: HWND) -> Option<Holder> {
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == 0 {
            return None;
        }
        let class = class_of(hwnd);
        let name = proc_name(pid);
        let kind = if is_system_chain(&class, &name) {
            HolderKind::SystemChain
        } else {
            HolderKind::Other
        };
        Some(Holder { pid, name, class, kind })
    }

    pub(super) fn current_holder() -> Option<Holder> {
        unsafe {
            // 先看「谁正开着剪贴板」（抢占中的那个），没有再看「所有者」（延迟渲染的那家）。
            let open = GetOpenClipboardWindow().unwrap_or_default();
            if let Some(h) = holder_of(open) {
                return Some(h);
            }
            holder_of(GetClipboardOwner().unwrap_or_default())
        }
    }

    /// 结束占用进程；返回错误原因（权限不足等）。
    fn kill(pid: u32) -> Result<(), String> {
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, false, pid).map_err(|e| {
                crate::i18n::f2("打不开进程 {}：{}", pid, crate::i18n::tf(&e.to_string()))
            })?;
            let r = TerminateProcess(h, 1);
            let _ = CloseHandle(h);
            r.map_err(|e| {
                crate::i18n::f2("结束进程 {} 失败：{}", pid, crate::i18n::tf(&e.to_string()))
            })
        }
    }

    pub(super) fn repair() -> RepairOutcome {
        // 1) 先给交接留点时间：单次失败不算「坏了」。
        if probe_open(Duration::from_millis(240)) {
            return RepairOutcome::Healthy;
        }
        // 2) 定位占用者。
        let Some(holder) = current_holder() else {
            // 没有明确占用者却打不开：再等长一点（常见于剪贴板链正在重建）。
            return if probe_open(Duration::from_millis(1200)) {
                RepairOutcome::Healthy
            } else {
                RepairOutcome::Failed {
                    reason: crate::i18n::tf("找不到占用进程，但剪贴板仍然打不开"),
                }
            };
        };
        if holder.pid == std::process::id() {
            return RepairOutcome::Failed {
                reason: crate::i18n::tf("占用者就是 clipx 自己（请重开一次 clipx）"),
            };
        }
        match holder.kind {
            HolderKind::Other => RepairOutcome::Locked {
                name: holder.name,
                pid: holder.pid,
            },
            HolderKind::SystemChain => {
                if let Err(reason) = kill(holder.pid) {
                    return RepairOutcome::Failed { reason };
                }
                if probe_open(Duration::from_millis(1600)) {
                    RepairOutcome::Repaired {
                        name: holder.name,
                    }
                } else {
                    RepairOutcome::Failed {
                        reason: crate::i18n::f1(
                            "已结束 {}，但剪贴板仍被占用（可能还有另一个占用者）",
                            holder.name,
                        ),
                    }
                }
            }
        }
    }

    /// 第二段确认后的强制修复：只结束「当前确实是占用者」的那个 pid。
    pub(super) fn force_kill(pid: u32) -> RepairOutcome {
        if probe_open(Duration::from_millis(240)) {
            return RepairOutcome::Healthy;
        }
        let Some(holder) = current_holder() else {
            return if probe_open(Duration::from_millis(1200)) {
                RepairOutcome::Healthy
            } else {
                RepairOutcome::Failed {
                    reason: crate::i18n::tf("找不到占用进程，但剪贴板仍然打不开"),
                }
            };
        };
        if holder.pid != pid {
            return RepairOutcome::Failed {
                reason: crate::i18n::f1("占用者已变化（现在是 {}），请重新点一次「修复剪贴板」", holder.name),
            };
        }
        if holder.pid == std::process::id() {
            return RepairOutcome::Failed {
                reason: crate::i18n::tf("占用者就是 clipx 自己（请重开一次 clipx）"),
            };
        }
        if let Err(reason) = kill(holder.pid) {
            return RepairOutcome::Failed { reason };
        }
        if probe_open(Duration::from_millis(1600)) {
            RepairOutcome::Repaired {
                name: holder.name,
            }
        } else {
            RepairOutcome::Failed {
                reason: crate::i18n::f1(
                    "已结束 {}，但剪贴板仍被占用（可能还有另一个占用者）",
                    holder.name,
                ),
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub(super) fn current_holder() -> Option<Holder> {
        None
    }

    pub(super) fn repair() -> RepairOutcome {
        RepairOutcome::Unsupported
    }

    pub(super) fn force_kill(_pid: u32) -> RepairOutcome {
        RepairOutcome::Unsupported
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_clipboard_chain() {
        // 只有远程桌面剪贴板重定向进程可以安全重启。
        assert!(is_system_chain("", "RdpClip.exe"));
        assert!(is_system_chain("CLIPBRDWNDCLASS", "rdpclip.exe"));
        assert!(is_system_chain("", " rdpclip "));
        // 同类名的普通应用（本机实测微信也用 CLIPBRDWNDCLASS 注册监听窗）绝不能当链。
        assert!(!is_system_chain("CLIPBRDWNDCLASS", "Weixin"));
        assert!(!is_system_chain("Chrome_WidgetWin_1", "chrome.exe"));
        assert!(!is_system_chain("Notepad", "notepad.exe"));
        assert!(!is_system_chain("", ""));
    }

    #[test]
    fn probe_reports_bool_without_panicking() {
        // 不假设本机剪贴板状态（CI 上可能是被锁的，也可能空闲），只验不 panic。
        let _ = probe_open(Duration::from_millis(0));
    }

    #[test]
    fn outcome_is_loggable() {
        let s = format!("{:?}", RepairOutcome::Locked {
            name: "app.exe".into(),
            pid: 12,
        });
        assert!(s.contains("app.exe"));
    }
}
