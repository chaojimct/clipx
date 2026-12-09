//! 密码库行内钥匙按钮的 GPUI 帧通道。

#[derive(Clone, Debug, Default)]
pub struct VaultKeyFrame {
    pub show: bool,
    pub dark: bool,
    pub glass: bool,
    /// 物理屏幕坐标（已由 resolve_key_anchor 钳进工作区）。
    pub x: i32,
    pub y: i32,
}

pub enum VaultKeyMsg {
    Frame(Box<VaultKeyFrame>),
    Hide,
}

static TX: std::sync::OnceLock<std::sync::mpsc::Sender<VaultKeyMsg>> = std::sync::OnceLock::new();

pub fn install_sender(tx: std::sync::mpsc::Sender<VaultKeyMsg>) -> bool {
    TX.set(tx).is_ok()
}

pub fn publish(msg: VaultKeyMsg) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(msg);
    }
}
