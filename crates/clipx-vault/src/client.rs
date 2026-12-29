//! `bw` CLI 封装：进程边界、超时、输出上限、秘密脱敏。
//!
//! 安全纪律（违反即返工）：
//! - 会话 key 只走子进程**环境** `BW_SESSION`，永不进 argv；
//! - 主密码只走单次 unlock 子进程的 `--passwordenv`（父进程不留存）；
//! - 秘密输出只以 `Zeroizing<String>` 返回，调用方用完即 drop；
//! - 错误信息不含秘密；`Debug` 脱敏；stdout 上限 1MB，超时一律 kill。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::model::{parse_list, parse_status, VaultItem};

/// 默认超时（list 在大 vault 上可能数秒；get 应在 1s 内）。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
/// stdout 上限（防异常输出撑内存）。
pub const MAX_STDOUT: u64 = 1024 * 1024;
/// 传给单次 unlock 子进程的口令环境变量名（父进程环境不留存）。
pub const UNLOCK_PW_ENV: &str = "CLIPX_BW_UNLOCK_PW";
/// 传给单次 login 子进程的口令环境变量名（同上纪律：只进子进程环境）。
pub const LOGIN_PW_ENV: &str = "CLIPX_BW_LOGIN_PW";
/// 官方默认服务地址（新版 CLI 口径 `https://bitwarden.com`，`bw config server`
/// 空打即回显它；自建服务填自己的 URL）。
pub const OFFICIAL_SERVER: &str = "https://bitwarden.com";
/// 会话环境变量名（`bw` 官方约定）。
pub const SESSION_ENV: &str = "BW_SESSION";

#[derive(Debug, PartialEq, Eq)]
pub enum VaultError {
    /// 找不到 `bw` 可执行文件。
    Missing(String),
    /// vault 已锁定（需要 unlock；不含任何秘密信息）。
    Locked,
    /// 未登录（需要 `bw login`）。
    Unauthenticated,
    /// 账号开启了二次验证：需带 `--method/--code` 重试（原文不含秘密）。
    Needs2fa(String),
    /// 邮箱验证码已触发发送（codeless `--method 1` 尝试的预期失败形态）。
    EmailSent,
    /// 命令超时（已 kill）。
    Timeout(String),
    /// 输出解析失败。
    Parse(String),
    /// `bw` 返回非零退出（stderr 截断，不含秘密）。
    Bw(String),
    /// 启动/IO 失败。
    Io(String),
}

impl std::fmt::Display for VaultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VaultError::Missing(e) => write!(f, "找不到 bw：{e}"),
            VaultError::Locked => write!(f, "vault 已锁定"),
            VaultError::Unauthenticated => write!(f, "bw 未登录"),
            VaultError::Needs2fa(e) => write!(f, "需二次验证：{e}"),
            VaultError::EmailSent => write!(f, "邮箱验证码已发送"),
            VaultError::Timeout(e) => write!(f, "bw 超时：{e}"),
            VaultError::Parse(e) => write!(f, "bw 输出解析失败：{e}"),
            VaultError::Bw(e) => write!(f, "bw 报错：{e}"),
            VaultError::Io(e) => write!(f, "启动 bw 失败：{e}"),
        }
    }
}

impl std::error::Error for VaultError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultState {
    /// PATH 上没有 `bw`。
    Missing,
    /// 未登录或已锁定（无内存会话）。
    Locked,
    /// 内存有会话（可用）。
    Unlocked,
}

/// 只读 vault 会话。`Clone` 无意保持：会话只应存在一处（State 内）。
pub struct Vault {
    exe: PathBuf,
    session: Option<Zeroizing<String>>,
    timeout: Duration,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vault")
            .field("exe", &self.exe)
            .field("session", &self.session.as_ref().map(|_| "***"))
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl Vault {
    pub fn new(exe: impl Into<PathBuf>) -> Self {
        Self {
            exe: exe.into(),
            session: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// PATH 上找 `bw`（Windows 顺带找 `bw.exe`）。找不到则调用方走降级提示。
    pub fn detect() -> Option<PathBuf> {
        let path = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path) {
            for name in ["bw", "bw.exe"] {
                let p = dir.join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        // mac GUI 应用的 PATH 不含 Homebrew 目录，额外查常见安装位置。
        #[cfg(target_os = "macos")]
        for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
            let p = Path::new(dir).join("bw");
            if p.is_file() {
                return Some(p);
            }
        }
        None
    }

    /// 用进程环境 `BW_SESSION`（终端 `bw unlock --raw` 后导出）建立内存会话。
    /// 环境里没有则返回 None（调用方显示"已锁定"提示行）。
    pub fn open_env(exe: impl Into<PathBuf>) -> Option<Self> {
        let session: Zeroizing<String> = std::env::var(SESSION_ENV)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(Zeroizing::new)?;
        let mut v = Self::new(exe);
        v.session = Some(session);
        Some(v)
    }

    pub fn has_session(&self) -> bool {
        self.session.as_ref().is_some_and(|s| !s.is_empty())
    }

    /// 以既有内存会话构造（后台线程接力用：逻辑线程把会话 key 传进来，
    /// 线程内只用不存、结束即 drop；永不落盘/进事件/日志）。
    pub fn with_session(exe: impl Into<PathBuf>, session: Option<Zeroizing<String>>) -> Self {
        Self {
            exe: exe.into(),
            session,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// 克隆内存会话 key（传给后台线程做 `bw sync` 等需会话操作；Zeroizing）。
    pub fn clone_session(&self) -> Option<Zeroizing<String>> {
        self.session.clone()
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    /// `bw status` 全量信息：`(server_url, user_email, status)`。
    /// status ∈ unlocked | locked | unauthenticated（未知值原样返回）。
    /// 未登录时 email 为空——调用方只展示，不拿它当登录判据。
    pub fn status_info(&self) -> Result<(String, String, String), VaultError> {
        let json = self.run(&["status"], |_| {})?;
        parse_status(&json).ok_or_else(|| VaultError::Parse("status 非 JSON".into()))
    }

    /// `bw config server <url>`：切换服务地址（官方/自建 Vaultwarden 通用）。
    /// 只写 `bw` 自己的配置文件，不碰本应用设置；返回写进去的规范地址。
    /// 换服后旧登录态即失效，调用方必须清内存会话并让用户重新登录。
    pub fn set_server(&self, url: &str) -> Result<String, VaultError> {
        // 空 = 回官方默认（bw 不接受空参数，这里显式填官方地址）。
        let target = {
            let n = normalize_server_url(url);
            if n.is_empty() {
                OFFICIAL_SERVER.to_string()
            } else {
                n
            }
        };
        // 真 bw 成功时 stdout 是确认语（与地址无关），只用退出码判定，返回规范地址。
        self.run(&["config", "server", target.as_str()], |_| {})?;
        Ok(target)
    }

    /// `bw login <email> --passwordenv [--method m] [--code c]`：口令只进子进程
    /// 环境（与 unlock 同纪律）。只建登录态、不建内存会话——成功后调用方再调
    /// `unlock(password)` 拿会话（复用已测路径；login 本身不返回会话 key）。
    ///
    /// **全程 `--nointeraction`**：账号开了二次验证/需要人机验证时，bw 默认
    /// 进交互提示等 stdin 输入——stdin 已关的子进程不会 EOF 反而挂死，
    /// 15 秒超时全是它（2026-11-21 用户实测：2FA 账号登录报「bw 超时」，
    /// 真因是提示挂起）。带上它 bw 会直接报错退出，`Needs2fa` 分类接住
    /// 后弹窗进步骤 2 补码重试。
    ///
    /// 二次验证三形态（官方 CLI 口径，method：0=验证器App 1=邮箱 3=YubiKey）：
    /// - 账号开了二次验证且无码登录 → [`VaultError::Needs2fa`]（换带码参数重试）；
    /// - `method=Some(1), code=None` 是「向邮箱发送验证码」的触发尝试：
    ///   bw 先发码再等 stdin，预期失败，成功标志是 [`VaultError::EmailSent`]；
    /// - 带 `--method m --code c` 重试成功即登录完成。
    /// YubiKey（3）需要交互式硬件提示，本应用不支持（调用方指路）。
    pub fn login(
        &mut self,
        email: &str,
        password: &str,
        method: Option<u8>,
        code: Option<&str>,
    ) -> Result<(), VaultError> {
        let email = email.trim();
        if email.is_empty() {
            return Err(VaultError::Bw("账号邮箱为空".into()));
        }
        if password.is_empty() {
            return Err(VaultError::Bw("主密码为空".into()));
        }
        let mut args: Vec<String> = vec![
            "login".into(),
            email.into(),
            "--passwordenv".into(),
            LOGIN_PW_ENV.into(),
            "--nointeraction".into(),
        ];
        if let Some(m) = method {
            args.push("--method".into());
            args.push(m.to_string());
            if let Some(c) = code {
                args.push("--code".into());
                args.push(c.into());
            }
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&refs, |cmd| {
            cmd.env(LOGIN_PW_ENV, password);
        })
        .map(|_| ())
    }

    /// `bw logout`：清服务端登录态；内存会话无论成败都清（换服/换号不留残留）。
    pub fn logout(&mut self) -> Result<(), VaultError> {
        self.session = None;
        self.run(&["logout"], |_| {}).map(|_| ())
    }
    /// `bw unlock --raw --passwordenv`：口令只进子进程环境，返回会话 key。
    /// 成功则替换内存会话；失败不碰旧会话。
    pub fn unlock(&mut self, password: &str) -> Result<bool, VaultError> {
        let out = self.run(&["unlock", "--raw", "--passwordenv", UNLOCK_PW_ENV], |cmd| {
            cmd.env(UNLOCK_PW_ENV, password);
        })?;
        let key = out.trim().to_string();
        if key.is_empty() {
            return Ok(false);
        }
        self.session = Some(Zeroizing::new(key));
        Ok(true)
    }

    /// 丢弃内存会话（另尽力 `bw lock` 服务端侧，失败忽略）。
    pub fn lock(&mut self) {
        self.session = None;
        let _ = self.run(&["lock"], |_| {});
    }

    pub fn state(&self) -> VaultState {
        // 二进制不存在 → Missing；否则无会话就是 Locked（登录态由 unlock 解决）。
        let binary_ok =
            self.exe.is_file() || self.which_self(&self.exe).is_some();
        if !binary_ok {
            // exe 可能是裸名但不在 PATH：探活一次，spawn 失败即 Missing。
            match self.run(&["status"], |_| {}) {
                Err(VaultError::Io(_)) | Err(VaultError::Missing(_)) => {
                    return VaultState::Missing
                }
                _ => {}
            }
        }
        if !self.has_session() {
            return VaultState::Locked;
        }
        match self.run(&["status"], |_| {}) {
            Ok(json) => match parse_status(&json) {
                Some((_, _, s)) if s == "unlocked" => VaultState::Unlocked,
                _ => VaultState::Locked,
            },
            Err(_) => VaultState::Locked,
        }
    }

    pub fn sync(&self) -> Result<(), VaultError> {
        self.require_session()?;
        self.run(&["sync"], |_| {}).map(|_| ())
    }

    /// `bw list items --search` → 只要元数据（秘密永不进列表）。
    pub fn search(&self, query: &str) -> Result<Vec<VaultItem>, VaultError> {
        self.require_session()?;
        let q = query.trim();
        let args: Vec<&str> = if q.is_empty() {
            vec!["list", "items"]
        } else {
            vec!["list", "items", "--search", q]
        };
        let json = self.run(&args, |_| {})?;
        Ok(parse_list(&json))
    }

    /// 现取密码（`--raw` 纯值）。调用方用完即 drop，不得存任何结构。
    pub fn password(&self, id: &str) -> Result<Zeroizing<String>, VaultError> {
        self.get_raw("password", id)
    }

    /// 现取 TOTP（`--raw` 纯值，6 位数字）。
    pub fn totp(&self, id: &str) -> Result<Zeroizing<String>, VaultError> {
        self.get_raw("totp", id)
    }

    pub fn username(&self, id: &str) -> Result<String, VaultError> {
        self.require_session()?;
        let out = self.run(&["get", "username", id, "--raw"], |_| {})?;
        Ok(out.trim().to_string())
    }

    fn get_raw(&self, field: &str, id: &str) -> Result<Zeroizing<String>, VaultError> {
        self.require_session()?;
        let out = self.run(&["get", field, id, "--raw"], |_| {})?;
        let v = out.trim().to_string();
        if v.is_empty() {
            return Err(VaultError::Parse(format!("{field} 为空")));
        }
        Ok(Zeroizing::new(v))
    }

    fn require_session(&self) -> Result<(), VaultError> {
        if self.has_session() {
            Ok(())
        } else {
            Err(VaultError::Locked)
        }
    }

    fn which_self(&self, exe: &Path) -> Option<PathBuf> {
        let name = exe.to_string_lossy().into_owned();
        std::env::var_os("PATH").and_then(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join(&name))
                .find(|f| f.is_file())
        })
    }

    /// 跑一次 `bw`：stdin 关闭、stdout/stderr 边跑边读（防管道撑满死锁）、
    /// 输出上限、超时 kill、stderr 截断。
    /// 会话经环境传入；argv 里永不出现秘密（只有子命令/id/查询词）。
    fn run(
        &self,
        args: &[&str],
        with: impl FnOnce(&mut Command),
    ) -> Result<String, VaultError> {
        let mut cmd = Command::new(&self.exe);
        crate::serve::extend_mac_path(&mut cmd);
        // Windows GUI 下起控制台子进程必须 CREATE_NO_WINDOW，否则每次 spawn
        // 都闪一个黑窗（vault 操作一次登录要 spawn 四次，用户以为中毒了）。
        // 全仓库其他 Command::new 都有这行，唯独这里漏了。
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(s) = self.session.as_ref() {
            cmd.env(SESSION_ENV, s.as_str());
        }
        with(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                VaultError::Missing(self.exe.to_string_lossy().into_owned())
            } else {
                VaultError::Io(e.to_string())
            }
        })?;
        // 先起读线程再等退出：输出超 64KB 管道缓冲时，不读就等必然死锁。
        let out_h = match child.stdout.take() {
            Some(so) => Some(
                std::thread::Builder::new()
                    .name("clipx-vault-read".into())
                    .spawn(move || {
                        let mut buf = Vec::new();
                        let limited = so.take(MAX_STDOUT + 1).read_to_end(&mut buf);
                        (limited, buf)
                    })
                    .map_err(|e| VaultError::Io(e.to_string()))?,
            ),
            None => None,
        };
        let err_h = match child.stderr.take() {
            Some(se) => Some(
                std::thread::Builder::new()
                    .name("clipx-vault-readerr".into())
                    .spawn(move || {
                        let mut buf = Vec::new();
                        let _ = se.take(4096).read_to_end(&mut buf);
                        buf
                    })
                    .map_err(|e| VaultError::Io(e.to_string()))?,
            ),
            None => None,
        };
        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait().map_err(|e| VaultError::Io(e.to_string()))? {
                Some(status) => break status,
                None => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(VaultError::Timeout(format!("{}s", self.timeout.as_secs())));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        };
        let out = match out_h {
            Some(h) => h.join().map_err(|_| VaultError::Io("读取输出线程崩溃".into()))?,
            None => (Ok(0), Vec::new()),
        };
        let err = err_h
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let (limited, buf) = out;
        if limited.is_err() || buf.len() as u64 > MAX_STDOUT {
            return Err(VaultError::Parse("输出超限或不可读".into()));
        }
        let text = String::from_utf8(buf).map_err(|e| VaultError::Parse(e.to_string()))?;
        if !status.success() {
            let emsg = first_line(&String::from_utf8_lossy(&err), 200);
            let low = emsg.to_ascii_lowercase();
            if low.contains("locked") || low.contains("not unlocked") {
                return Err(VaultError::Locked);
            }
            if low.contains("not logged in") || low.contains("unauthenticated") {
                return Err(VaultError::Unauthenticated);
            }
            // 二次验证两类：需带码重试（原文含可用方式列表，给弹窗展示）；
            // 「Code is required.」= `--nointeraction` 生效后 2FA 拦下的真实文案
            //（源码 login.command.ts：提示被跳过直接 badRequest，且**邮箱发码
            // 在它之前已执行**）；「No provider selected.」= 账号配了多个验证
            // 方式、非交互下没人选——两个都进步骤 2 让用户补码。
            // 邮箱发送形态（codeless --method 1 已把码发出）。
            if low.contains("two-step")
                || low.contains("two step")
                || low.contains("two-factor")
                || low.contains("2fa")
                || low.contains("authenticator")
                || low.contains("code is required")
                || low.contains("no provider selected")
            {
                return Err(VaultError::Needs2fa(emsg));
            }
            if low.contains("verification code") && low.contains("email") {
                return Err(VaultError::EmailSent);
            }
            return Err(VaultError::Bw(emsg));
        }
        Ok(text)
    }
}

/// 服务器地址归一：去首尾空白、去尾部 `/`；空即官方默认。
/// （`bw config server` 留空会报错，调用方空时传 [`OFFICIAL_SERVER`]。）
pub fn normalize_server_url(url: &str) -> String {
    let t = url.trim();
    if t.is_empty() {
        return String::new();
    }
    t.trim_end_matches('/').to_string()
}

/// 服务器地址校验：空（=官方默认）或 `http(s)://` 开头才收。
/// 裸域名/路径一律拒收——`bw config server` 收到坏地址只会报晦涩错误，
/// 在这里拦，输入框也能即时保持原文（见统一窗 CfgText 口径）。
pub fn valid_server_url(url: &str) -> bool {
    let t = url.trim();
    if t.is_empty() {
        return true;
    }
    t.starts_with("http://") || t.starts_with("https://")
}

/// 账号邮箱校验：空（=未填）或含 `@` 且无空白才收。
pub fn valid_vault_email(email: &str) -> bool {
    let t = email.trim();
    if t.is_empty() {
        return true;
    }
    t.contains('@') && !t.chars().any(|c| c.is_whitespace())
}

/// 状态展示行：`已锁定 · https://vault.example.com · user@x.com`。
/// 未登录时账号位缺省；server 为空（极少数旧输出）时只留状态词。
/// 展示词与 `vault_dot` 的 `starts_with` 口径配套（见 clipx-app）。
pub fn format_vault_status(server: &str, email: &str, status: &str) -> String {
    let word = match status {
        "unlocked" => "已解锁",
        "locked" => "已锁定",
        "unauthenticated" => "未登录",
        _ => "未知状态",
    };
    let mut out = word.to_string();
    if !server.is_empty() {
        out.push_str(" · ");
        out.push_str(server);
    }
    if !email.is_empty() {
        out.push_str(" · ");
        out.push_str(email);
    }
    out
}

fn first_line(s: &str, max: usize) -> String {    let line = s.lines().next().unwrap_or("").trim();
    let mut out: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_env_name_is_official() {
        assert_eq!(SESSION_ENV, "BW_SESSION");
    }

    #[test]
    fn debug_redacts_session() {
        let mut v = Vault::new("bw");
        v.session = Some(Zeroizing::new("supersecret".to_string()));
        let dbg = format!("{v:?}");
        assert!(dbg.contains("***"));
        assert!(!dbg.contains("supersecret"));
    }

    #[test]
    fn errors_carry_no_secrets() {
        // 错误展示面审计：构造的所有错误都不应含秘密占位。
        for e in [
            VaultError::Missing("x".into()),
            VaultError::Locked,
            VaultError::Unauthenticated,
            VaultError::Needs2fa("two-step required".into()),
            VaultError::EmailSent,
            VaultError::Timeout("t".into()),
            VaultError::Parse("p".into()),
            VaultError::Bw("b".into()),
            VaultError::Io("i".into()),
        ] {
            let s = e.to_string();
            assert!(!s.contains("supersecret"), "{s}");
        }
    }

    #[test]
    fn state_without_binary_is_missing_or_locked() {
        // 无 bw、无会话：绝不 panic，只降级。
        let v = Vault::new("definitely-not-a-real-binary-xyz");
        assert!(!v.has_session());
        // run 必然 Io/Missing → state 不应是 Unlocked。
        assert_ne!(v.state(), VaultState::Unlocked);
    }

    /// 活体（需本机 `bw` + 已登录 vault）：默认忽略。
    /// 跑法：cargo test -p clipx-vault -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_status_probe() {
        let Some(exe) = Vault::detect() else {
            println!("本机无 bw，跳过");
            return;
        };
        let v = Vault::new(exe);
        println!("state without session: {:?}", v.state());
    }

    /// stub bw 的 Rust 源码（无依赖）：按 argv 吐固定 JSON，
    /// 验证整条链路（spawn/管道/超时/会话环境/上限）。
    const STUB_SRC: &str = r##"
use std::io::Write;
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let need_session = matches!(a.first().map(|s| s.as_str()), Some("list") | Some("get"));
    if need_session && std::env::var("BW_SESSION").map(|s| s.is_empty()).unwrap_or(true) {
        eprintln!("Vault is locked.");
        std::process::exit(1);
    }
    match a.first().map(|s| s.as_str()) {
        Some("status") => {
            print!("{}", r#"{"serverUrl":"https://x","userEmail":"a@b","status":"unlocked"}"#);
        }
        Some("list") => {
            print!("{}", r#"[{"object":"item","id":"stub-1","name":"stub-github","login":{"username":"u","uris":[{"uri":"https://g.h"}]}},{"object":"item","id":"stub-2","name":"stub-mail","login":{}}]"#);
        }
        Some("get") => {
            let field = a.get(1).cloned().unwrap_or_default();
            let id = a.get(2).cloned().unwrap_or_default();
            if id == "empty" {
                print!("");
            } else {
                print!("SECRET-{field}-{id}");
            }
        }
        Some("unlock") => {
            print!("session-key-123");
        }
        Some("config") => {
            print!("{}", a.get(2).cloned().unwrap_or_default());
        }
        Some("login") => {
            let email = a.get(1).cloned().unwrap_or_default();
            let pw_ok = std::env::var("CLIPX_BW_LOGIN_PW").map(|s| !s.is_empty()).unwrap_or(false);
            if email.is_empty() || !pw_ok {
                eprintln!("Username or password is incorrect.");
                std::process::exit(1);
            }
            // 二次验证模拟：邮箱含 "2fa" 的账号开了二次验证。
            // 文案对齐真实 `--nointeraction` 行为（源码 login.command.ts）：
            // 提示被跳过、邮箱发码在报错前已执行、然后统一 "Code is required."
            let method = a.iter().position(|x| x == "--method").and_then(|i| a.get(i + 1).cloned());
            let code = a.iter().position(|x| x == "--code").and_then(|i| a.get(i + 1).cloned());
            if email.contains("2fa") {
                match (method.as_deref(), code.as_deref()) {
                    // 无码：邮箱方式此时已把码发出（真实顺序），报错统一文案。
                    (None, _) | (Some("1"), None) | (Some(_), None) => {
                        eprintln!("Code is required.");
                        std::process::exit(1);
                    }
                    (Some(_), Some("bad")) => {
                        eprintln!("Username or password is incorrect.");
                        std::process::exit(1);
                    }
                    (Some(_), Some(_)) => {}
                }
            }
            print!("You are now logged in!");
        }
        Some("logout") => {}
        Some("sync") => {}
        Some("sleep") => std::thread::sleep(std::time::Duration::from_secs(60)),
        Some("big") => {
            let _ = std::io::stdout().write_all(&vec![b'z'; 2 * 1024 * 1024]);
        }
        _ => {
            eprintln!("unknown");
            std::process::exit(2);
        }
    }
}
"##;

    /// 现场编译 stub bw.exe（rustc 在 dev/CI 全平台可用；没有就带原因跳过）。
    /// 每个调用方独立目录：并行测试绝不共享同一个 exe 文件（否则后编译的
    /// 覆盖正在执行的，Windows 下直接崩——CI 红的根因）。
    fn build_stub(tag: &str) -> Option<std::path::PathBuf> {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "clipx-vault-stub-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let src = dir.join("stub.rs");
        let exe = dir.join(if cfg!(windows) { "bw.exe" } else { "bw" });
        if std::fs::write(&src, STUB_SRC).is_err() {
            return None;
        }
        let r = std::process::Command::new("rustc")
            .arg("--edition=2021")
            .arg("-O")
            .arg(&src)
            .arg("-o")
            .arg(&exe)
            .output()
            .ok()?;
        if !r.status.success() || !exe.is_file() {
            eprintln!("跳过 stub 测试：rustc 不可用");
            return None;
        }
        Some(exe)
    }

    #[test]
    fn login_pw_env_name_is_stable() {
        // stub 源码里硬编码了同一名字（子进程读它验口令）：改名必须同步改 stub。
        assert_eq!(LOGIN_PW_ENV, "CLIPX_BW_LOGIN_PW");
    }

    #[test]
    fn server_url_helpers() {
        assert_eq!(normalize_server_url("  https://vault.example.com/ "), "https://vault.example.com");
        assert_eq!(normalize_server_url(""), "");
        assert!(valid_server_url(""));
        assert!(valid_server_url("https://vault.example.com"));
        assert!(valid_server_url("http://10.0.0.5:8080"));
        assert!(!valid_server_url("vault.example.com"));
        assert!(!valid_server_url("example.com/path"));
        assert!(valid_vault_email(""));
        assert!(valid_vault_email("user@example.com"));
        assert!(!valid_vault_email("not-an-email"));
        assert!(!valid_vault_email("a@ b.c"));
    }

    #[test]
    fn format_vault_status_words() {
        assert_eq!(
            format_vault_status("https://vault.example.com", "u@x.com", "locked"),
            "已锁定 · https://vault.example.com · u@x.com"
        );
        assert_eq!(
            format_vault_status("https://vault.example.com", "", "unauthenticated"),
            "未登录 · https://vault.example.com"
        );
        assert_eq!(format_vault_status("", "", "unlocked"), "已解锁");
        assert_eq!(format_vault_status("s", "e", "bogus"), "未知状态 · s · e");
    }

    #[test]
    fn stub_login_logout_config_server() {
        let Some(exe) = build_stub("auth") else { return };
        let mut v = Vault::new(&exe);
        v.timeout = Duration::from_secs(10);
        // status 全量信息（server/email/status 三段）。
        let (server, email, status) = v.status_info().expect("stub status");
        assert_eq!(server, "https://x");
        assert_eq!(email, "a@b");
        assert_eq!(status, "unlocked");
        // login：空口令/空邮箱直接拒（不 spawn 猜 CLI）。
        assert!(v.login("", "pw", None, None).is_err());
        assert!(v.login("a@b", "", None, None).is_err());
        // login 成功只建登录态、不建会话（会话走 unlock，职责分离）。
        v.login("a@b", "master-pw", None, None).expect("stub login");
        assert!(!v.has_session());
        // logout：内存会话无论成败都清。
        v.logout().expect("stub logout");
        assert!(!v.has_session());
        // config server：回显写进去的地址。
        assert_eq!(
            v.set_server("https://vault.example.com/").as_deref(),
            Ok("https://vault.example.com")
        );
    }

    #[test]
    fn stub_login_two_factor_flow() {
        // 2FA 账号三形态：无码登录 → Needs2fa；--method 1 无码 → EmailSent（发送尝试）；
        // 带 method+code → 成功；错码 → 普通报错（不再循环提示二次验证）。
        let Some(exe) = build_stub("twofa") else { return };
        let mut v = Vault::new(&exe);
        v.timeout = Duration::from_secs(10);
        // 无码首次登录：分类为 Needs2fa（消息原文可读，供弹窗展示可用方式）。
        let err = v.login("2fa@b.c", "pw", None, None).unwrap_err();
        assert!(matches!(err, VaultError::Needs2fa(_)), "{err:?}");
        // 邮箱方式触发发送：真实文案也是 "Code is required."（发码在报错前
        // 已执行）——调用方按 method==1 && code==None 识别「发码尝试」。
        let err = v.login("2fa@b.c", "pw", Some(1), None).unwrap_err();
        assert!(matches!(err, VaultError::Needs2fa(_)), "{err:?}");
        // 验证器方式带码重试：成功。
        v.login("2fa@b.c", "pw", Some(0), Some("123456"))
            .expect("2fa login");
        // 错码：普通报错（不是 Needs2fa，弹窗不会误判为可重试流程）。
        let err = v.login("2fa@b.c", "pw", Some(1), Some("bad")).unwrap_err();
        assert!(matches!(err, VaultError::Bw(_)), "{err:?}");
        // Display 不泄密 + 2FA 原文可读（真实 nointeraction 文案直通展示）。
        let s = VaultError::Needs2fa("Code is required.".into()).to_string();
        assert!(s.contains("Code is required."), "{s}");
        assert!(s.to_lowercase().contains("二次验证") || s.contains("Code is required."), "{s}");
    }

    #[test]
    fn stub_end_to_end_status_search_get() {
        let Some(exe) = build_stub("e2e") else { return };
        let mut v = Vault::new(&exe);
        v.timeout = Duration::from_secs(10);
        // 无会话：search 必须 Locked（且不 spawn 读管道）。
        assert!(matches!(v.search("x"), Err(VaultError::Locked)));
        // unlock：口令只进子进程环境，返回会话。
        assert_eq!(v.unlock("master-pw"), Ok(true));
        assert!(v.has_session());
        assert_eq!(v.state(), VaultState::Unlocked);
        // search：只要元数据。
        let items = v.search("stub").expect("stub search");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "stub-1");
        assert_eq!(items[0].username, "u");
        // get：现取秘密，Zeroizing 到手即有值。
        let pw = v.password("stub-1").expect("stub get");
        assert_eq!(&*pw, "SECRET-password-stub-1");
        // 空值 → Parse 错误（不返回空秘密）。
        assert!(matches!(v.password("empty"), Err(VaultError::Parse(_))));
        // lock：会话清零后再查即 Locked。
        v.lock();
        assert!(!v.has_session());
        assert!(matches!(v.search("x"), Err(VaultError::Locked)));
    }

    #[test]
    fn stub_timeout_kills_and_big_output_rejected() {
        let Some(exe) = build_stub("limits") else { return };
        let mut v = Vault::new(&exe);
        // 超时：sleep 60s 的子进程必须被 kill（给 1s 预算验证 kill 路径）。
        v.timeout = Duration::from_millis(800);
        let t0 = Instant::now();
        let r = v.run(&["sleep"], |_| {});
        assert!(matches!(r, Err(VaultError::Timeout(_))), "{r:?}");
        assert!(t0.elapsed() < Duration::from_secs(20));
        // 超限输出：2MB > 1MB 上限 → Parse 错误（管道死锁修好了才能走到这里）。
        v.timeout = Duration::from_secs(10);
        let r = v.run(&["big"], |_| {});
        assert!(matches!(r, Err(VaultError::Parse(_))), "{r:?}");
    }
}
