//! 系统通知（跨平台）。
//!
//! - Windows：WinRT Toast（`Windows.UI.Notifications`）。未打包应用需要一个
//!   `AppUserModelId` 的注册项才能显示，这里首次调用时写 HKCU（幂等）。
//! - macOS：`osascript -e 'display notification'`（通知中心）。
//! - Linux：`notify-send`（org.freedesktop.Notifications）。
//!
//! 任何一步失败都返回 false，调用方回退到自绘提示条 —— 通知不是关键路径，
//! 不能因为系统策略/权限把动作本身拖失败。

/// 尝试用系统通知展示；成功交给系统返回 true。
pub fn show(title: &str, body: &str) -> bool {
    #[cfg(windows)]
    {
        win::show(title, body)
    }
    #[cfg(target_os = "macos")]
    {
        mac::show(title, body)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux::show(title, body)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (title, body);
        false
    }
}

#[cfg(windows)]
mod win {
    use std::sync::Once;

    const AUMID: &str = "Clipx.Desktop";

    static INIT: Once = Once::new();

    fn ensure_registered() {
        use std::os::windows::process::CommandExt as _;
        INIT.call_once(|| unsafe {
            use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
            // WinRT 需要 COM。失败也继续试，Toast 可能仍可用。
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            // WinRT 激活在已初始化 COM 的线程上即可；不再单独调 Foundation::Initialize
            // （windows 0.59 未导出该符号）。

            // 未打包应用：HKCU\Software\Classes\AppUserModelId\<AUMID> 有 DisplayName
            // 就能在通知中心显示（Win10 1709+）。用 reg.exe，省得引 registry API。
            let exe = std::env::current_exe().unwrap_or_default();
            for (name, value) in [
                ("DisplayName", "clipx".to_string()),
                ("IconUri", exe.to_string_lossy().to_string()),
            ] {
                let _ = std::process::Command::new("reg")
                    .args([
                        "add",
                        &format!(r"HKCU\Software\Classes\AppUserModelId\{AUMID}"),
                        "/v",
                        name,
                        "/t",
                        "REG_SZ",
                        "/d",
                        &value,
                        "/f",
                    ])
                    .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                    .status();
            }
        });
    }

    fn esc(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    }

    pub fn show(title: &str, body: &str) -> bool {
        use windows::core::HSTRING;
        use windows::Data::Xml::Dom::XmlDocument;
        use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};

        ensure_registered();
        let xml = format!(
            r#"<toast><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual></toast>"#,
            esc(title),
            esc(body)
        );
        let Ok(doc) = XmlDocument::new() else {
            return false;
        };
        if doc.LoadXml(&HSTRING::from(xml)).is_err() {
            return false;
        }
        let Ok(toast) = ToastNotification::CreateToastNotification(&doc) else {
            return false;
        };
        let Ok(notifier) =
            ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))
        else {
            return false;
        };
        notifier.Show(&toast).is_ok()
    }
}

#[cfg(target_os = "macos")]
mod mac {
    fn esc(s: &str) -> String {
        s.replace('\\', "\\\\").replace('"', "\\\"")
    }

    pub fn show(title: &str, body: &str) -> bool {
        std::process::Command::new("osascript")
            .args([
                "-e",
                &format!(
                    "display notification \"{}\" with title \"{}\"",
                    esc(body),
                    esc(title)
                ),
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod linux {
    pub fn show(title: &str, body: &str) -> bool {
        std::process::Command::new("notify-send")
            .args(["-a", "clipx", title, body])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}