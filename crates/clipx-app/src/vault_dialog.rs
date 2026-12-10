//! 登录 / 解锁弹窗（密码库入口重设计，Windows 与非 Windows 同一份 UI）。
//!
//! - 模型照抄 `plugin_win`：按需重建实例（躲软件渲染器 ReusedBuffer 残缺坑）、
//!   回调 → `AppEvt`、快照无状态重推；实例强引用只存事件循环线程。
//! - 字段值只在 `open` 时下发（预填邮箱/服务器）；之后**永不回推**——
//!   双向绑定显示用户键入，回推会让光标跳（旧统一窗主密码框的教训）。
//! - 主密码不进本模块任何结构：暂存在 logic 层 `VaultDialogState`（内存态，
//!   关窗即清）；这里只转发键入事件。
//! - X / 取消 / `PluginClose`（统一窗关闭）都走 `AppEvt::VaultDialogClose`，
//!   逻辑层清字段后调 [`hide`]。

/// 开窗参数（首帧字段预填：邮箱/服务器来自设置；2FA 重试后重开保留已填值）。
pub struct DialogInit {
    /// "login" | "unlock"。
    pub mode: &'static str,
    /// 登录步骤：1 = 账密，2 = 二次验证（解锁恒 1）。
    pub step: u8,
    pub email: String,
    pub server: String,
    pub show_server: bool,
    pub hello_available: bool,
    /// 落点锚点（剪贴板弹窗中心）：None = 用本窗所在屏。
    pub anchor: Option<(i32, i32)>,
}

/// 状态重推（忙位/步骤/状态行/方式切换；不含字段值）。
pub struct DialogSnapshot {
    pub mode: &'static str,
    pub step: u8,
    pub busy: bool,
    pub status: String,
    pub status_warn: bool,
    pub suggest_login: bool,
    pub show_server: bool,
    pub method: u8,
    pub hello_available: bool,
}

pub enum DialogMsg {
    Open { init: Box<DialogInit>, dark: bool, glass: bool },
    Push(Box<DialogSnapshot>),
    Hide,
}

static TX: std::sync::OnceLock<std::sync::mpsc::Sender<DialogMsg>> = std::sync::OnceLock::new();

pub fn install_sender(tx: std::sync::mpsc::Sender<DialogMsg>) -> bool {
    TX.set(tx).is_ok()
}

fn publish(msg: DialogMsg) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(msg);
    }
}

/// 打开（GPUI 侧显示常驻窗并应用首帧）。
pub fn open(init: DialogInit, dark: bool, glass: bool) {
    publish(DialogMsg::Open {
        init: Box::new(init),
        dark,
        glass,
    });
}

/// 关闭（只隐藏；主密码清理由逻辑层做）。
pub fn hide() {
    publish(DialogMsg::Hide);
}

/// 状态重推（字段不动）。
pub fn push(snap: DialogSnapshot) {
    publish(DialogMsg::Push(Box::new(snap)));
}
