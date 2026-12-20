//! 开机自启：schtasks XML 导入方案（对齐 WPF v1.9.8 的注册方式）。
//!
//! 用 XML 而非命令行参数注册，规避 v1.9.7 的三个坑：
//! 1. 命令行 /TR 带引号路径 → 登录时弹 cmd 黑窗；
//! 2. 默认 72 小时执行时限 → 常驻进程被强杀；
//! 3. 默认电池模式禁启动、任何用户登录都触发。
//!
//! XML 方案：不限定执行时长、电池可用、仅当前用户登录触发、路径不加引号。

/// 计划任务名（与 WPF 版任务互不冲突）
#[cfg(windows)]
const TASK_NAME: &str = "clipx-autostart";

/// 控制台子进程不闪黑窗（schtasks/whoami 每次保存设置都会调一次）。
#[cfg(windows)]
fn silent(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    // CREATE_NO_WINDOW
    cmd.creation_flags(0x0800_0000);
}

#[cfg(windows)]
pub fn is_enabled() -> bool {
    let mut cmd = std::process::Command::new("schtasks");
    silent(&mut cmd);
    let out = cmd
        .args(["/Query", "/TN", TASK_NAME])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    matches!(out, Ok(st) if st.success())
}

/// 按设置应用自启（WPF `StartupRegistration.Apply` 简化版）：
/// 关 → 删任务；开 → 按 admin 决定是否 HighestAvailable。
#[cfg(windows)]
pub fn set(on: bool, admin: bool) -> bool {
    if !on {
        return disable();
    }
    if is_enabled() {
        // 已注册：重建以同步 admin 标志。
        disable();
    }
    enable(admin)
}

#[cfg(windows)]
fn enable(admin: bool) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(path) = exe.to_str() else {
        return false;
    };
    let user = whoami_local().unwrap_or_default();
    if user.is_empty() {
        return false;
    }

    // 管理员模式加 HighestAvailable（WPF `RunAsAdministrator` 语义）。
    let principal = if admin {
        r#"  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
"#
        .replace("{user}", &user)
    } else {
        String::new()
    };
    // 路径不含引号（含空格也合法：Command 元素是整个执行串）
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
{principal}  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Settings>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <StartWhenAvailable>false</StartWhenAvailable>
  </Settings>
  <Actions>
    <Exec>
      <Command>{path}</Command>
    </Exec>
  </Actions>
</Task>
"#
    );

    // schtasks /Create /XML 要求 UTF-16 LE（含 BOM）
    let utf16: Vec<u8> = xml.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    let tmp = std::env::temp_dir().join("clipx-autostart.xml");
    if std::fs::write(&tmp, [vec![0xFF, 0xFE], utf16].concat()).is_err() {
        return false;
    }

    let mut cmd = std::process::Command::new("schtasks");
    silent(&mut cmd);
    let ok = cmd
        .args([
            "/Create",
            "/TN",
            TASK_NAME,
            "/XML",
            &tmp.to_string_lossy(),
            "/F",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let _ = std::fs::remove_file(&tmp);
    ok
}

#[cfg(windows)]
fn disable() -> bool {
    let mut cmd = std::process::Command::new("schtasks");
    silent(&mut cmd);
    cmd.args(["/Delete", "/TN", TASK_NAME, "/F"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// 当前用户 DOMAIN\name（LogonTrigger 限定触发者，避免其他用户登录也拉起）
#[cfg(windows)]
fn whoami_local() -> Option<String> {
    let mut cmd = std::process::Command::new("whoami");
    silent(&mut cmd);
    let out = cmd.output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

// ===== macOS：LaunchAgents plist（未签名 bundle 也适用；M6 验证后可升级 SMAppService） =====

/// `~/Library/LaunchAgents/dev.clipx.app.plist`。
#[cfg(target_os = "macos")]
fn launchagents_plist() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    let dir = std::path::PathBuf::from(home).join("Library/LaunchAgents");
    let _ = std::fs::create_dir_all(&dir);
    Some(dir.join("dev.clipx.app.plist"))
}

/// plist 字符串转义（路径里可能带 `&` 等 XML 特殊字符）。
#[cfg(target_os = "macos")]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(target_os = "macos")]
pub fn is_enabled() -> bool {
    launchagents_plist().map(|p| p.exists()).unwrap_or(false)
}

/// 开机自启：写 LaunchAgents plist（RunAtLoad），关闭时删除。
///
/// 不调 `launchctl load/unload`：登录时 launchd 自动加载该目录；`load` 会因 RunAtLoad
/// 立刻再起一个实例，`unload` 会把「由 launchd 在登录时拉起的当前进程」直接杀掉
/// （用户在设置里关自启，程序跟着退出）。
#[cfg(target_os = "macos")]
pub fn set(on: bool, _admin: bool) -> bool {
    let Some(plist) = launchagents_plist() else {
        return false;
    };
    if !on {
        return match std::fs::remove_file(&plist) {
            Ok(()) => true,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        };
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe = xml_escape(&exe.to_string_lossy());
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>dev.clipx.app</string>
  <key>ProgramArguments</key><array>
    <string>{exe}</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>ProcessType</key><string>Interactive</string>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
</dict></plist>
"#
    );
    std::fs::write(&plist, xml).is_ok()
}

// ===== 其它非 Apple 桌面（Linux M7）=====

#[cfg(not(any(windows, target_os = "macos")))]
pub fn is_enabled() -> bool {
    false
}

/// Linux：M7 写 `~/.config/autostart` 的 .desktop（CROSSPLATFORM.md §1.6）。
#[cfg(not(any(windows, target_os = "macos")))]
pub fn set(_on: bool, _admin: bool) -> bool {
    false
}

#[cfg(windows)]
pub fn is_elevated() -> bool {
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = Default::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut n = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut n,
        )
        .is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

/// 发布版才按「以管理员运行」自动 UAC 提权。
/// debug 每次 `cargo run` 弹 UAC 没必要：低级钩子/剪贴板采集不依赖提升，
/// 提权后 cargo 子进程立刻退出，管理员实例还会锁住 exe 导致编不过。
pub fn should_auto_elevate() -> bool {
    !cfg!(debug_assertions)
}

/// 以管理员身份再启一份（UAC）。成功则调用方应退出。
#[cfg(windows)]
pub fn restart_elevated() -> bool {
    restart_with_verb(true)
}

/// 从已提升进程拉起非提升实例。成功则调用方应退出。
///
/// 不用 `cmd /c start`：那条路走 ShellExecute，未签名的 debug exe 会弹出
/// 「无法验证发布者」安全警告。这里改拿 Explorer 的令牌直接 CreateProcess。
#[cfg(windows)]
pub fn restart_unelevated() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    if exe
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("dotnet.exe"))
    {
        return false;
    }
    if !is_elevated() {
        return std::process::Command::new(&exe)
            .arg("--restart")
            .spawn()
            .is_ok();
    }
    unsafe { spawn_with_shell_token(&exe) }
}

/// 用 Explorer（中完整性）的主令牌拉起自己，从而丢掉提升。
/// 失败则退回普通 CreateProcess（可能仍是提升进程，但不会弹出区域安全警告）。
#[cfg(windows)]
unsafe fn spawn_with_shell_token(exe: &std::path::Path) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, TokenPrimary, TOKEN_ADJUST_DEFAULT,
        TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{
        CreateProcessWithTokenW, OpenProcess, OpenProcessToken, PROCESS_INFORMATION,
        PROCESS_QUERY_LIMITED_INFORMATION, STARTUPINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetShellWindow, GetWindowThreadProcessId,
    };

    let shell = GetShellWindow();
    if shell.0.is_null() {
        return std::process::Command::new(exe)
            .arg("--restart")
            .spawn()
            .is_ok();
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(shell, Some(&mut pid));
    let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return std::process::Command::new(exe)
            .arg("--restart")
            .spawn()
            .is_ok();
    };
    let mut token = windows::Win32::Foundation::HANDLE::default();
    let token_ok = OpenProcessToken(proc, TOKEN_DUPLICATE | TOKEN_QUERY, &mut token).is_ok();
    let _ = CloseHandle(proc);
    if !token_ok || token.is_invalid() {
        return std::process::Command::new(exe)
            .arg("--restart")
            .spawn()
            .is_ok();
    }
    let mut primary = windows::Win32::Foundation::HANDLE::default();
    let access = TOKEN_QUERY
        | TOKEN_DUPLICATE
        | TOKEN_ASSIGN_PRIMARY
        | TOKEN_ADJUST_DEFAULT
        | TOKEN_ADJUST_SESSIONID;
    let dup_ok = DuplicateTokenEx(
        token,
        access,
        None,
        SecurityImpersonation,
        TokenPrimary,
        &mut primary,
    )
    .is_ok();
    let _ = CloseHandle(token);
    if !dup_ok || primary.is_invalid() {
        return std::process::Command::new(exe)
            .arg("--restart")
            .spawn()
            .is_ok();
    }
    let mut cmd: Vec<u16> = format!("\"{}\" --restart", exe.display())
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut si = STARTUPINFOW::default();
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut pi = PROCESS_INFORMATION::default();
    let created = CreateProcessWithTokenW(
        primary,
        Default::default(),
        PCWSTR::null(),
        Some(windows::core::PWSTR(cmd.as_mut_ptr())),
        Default::default(),
        None,
        PCWSTR::null(),
        &si,
        &mut pi,
    )
    .is_ok();
    let _ = CloseHandle(primary);
    if created {
        let _ = CloseHandle(pi.hProcess);
        let _ = CloseHandle(pi.hThread);
        true
    } else {
        std::process::Command::new(exe)
            .arg("--restart")
            .spawn()
            .is_ok()
    }
}

#[cfg(windows)]
fn restart_with_verb(elevated: bool) -> bool {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOZONECHECKS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    if exe
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("dotnet.exe"))
    {
        return false;
    }
    let file = HSTRING::from(exe.as_os_str());
    let args = HSTRING::from("--restart");
    let verb = if elevated {
        HSTRING::from("runas")
    } else {
        HSTRING::from("open")
    };
    // ShellExecuteW 会走区域检查：未签名的 exe 弹出「无法验证发布者」。
    // SEE_MASK_NOZONECHECKS 关掉这张警告；runas 仍会出正常的 UAC。
    unsafe {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOZONECHECKS,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        ShellExecuteExW(&mut info).is_ok()
    }
}

#[cfg(not(windows))]
pub fn restart_elevated() -> bool {
    false
}

#[cfg(not(windows))]
pub fn restart_unelevated() -> bool {
    false
}
