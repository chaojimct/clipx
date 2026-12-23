//! 桌面悬浮球：逻辑层 → GPUI 悬浮球窗的消息通道（不依赖 UI 框架）。
//!
//! 悬浮球常驻、可拖动，点一下等同托盘「显示/隐藏」呼出剪贴板面板（面板落在鼠标旁）。
//! 位置由 GPUI 侧拖动结束后回投 `AppEvt::FloatBallMoved` 落盘；坐标口径随平台：
//! Windows 为物理像素左上角，macOS 为 AppKit 顶边左角。

use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};

/// 悬浮球直径（逻辑像素）。
pub const BALL_SIZE: f32 = 64.0;

/// 按下到抬起的位移不超过该值（像素）算「点击」，否则是拖动。
pub const CLICK_SLOP_PX: i32 = 3;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FloatBallFrame {
    pub show: bool,
    pub dark: bool,
    pub accent: u32,
    /// 上次拖动落点；None = 用默认位置（主屏右侧偏下）。
    pub pos: Option<(i32, i32)>,
}

static TX: OnceLock<Sender<FloatBallFrame>> = OnceLock::new();
/// 最近一帧：GPUI 窗还没建好时逻辑层就可能发布（启动初始态），装上通道后补发。
static LAST: Mutex<Option<FloatBallFrame>> = Mutex::new(None);

pub fn install_sender(tx: Sender<FloatBallFrame>) -> bool {
    let ok = TX.set(tx).is_ok();
    let last = LAST.lock().ok().and_then(|g| g.clone());
    if let (Some(frame), Some(tx)) = (last, TX.get()) {
        if tx.send(frame).is_err() {
            eprintln!("悬浮球：补发初始帧失败（窗口通道已关闭）");
        }
    }
    ok
}

pub fn publish(frame: FloatBallFrame) {
    match LAST.lock() {
        Ok(mut g) => {
            if g.as_ref() == Some(&frame) {
                return;
            }
            *g = Some(frame.clone());
        }
        Err(_) => eprintln!("悬浮球：状态锁中毒，仍尝试直接发送"),
    }
    if let Some(tx) = TX.get() {
        if tx.send(frame).is_err() {
            eprintln!("悬浮球：发送失败（窗口通道已关闭）");
        }
    }
}

/// 由设置算出当前应显示的一帧。
pub fn frame_of(s: &crate::settings::Settings, dark: bool) -> FloatBallFrame {
    FloatBallFrame {
        show: s.floating_ball_enabled,
        dark,
        accent: crate::settings::parse_accent_hex(&s.ui_accent),
        pos: s.floating_ball_x.zip(s.floating_ball_y),
    }
}

/// 球与面板之间的留白（逻辑像素）。
pub const POPUP_GAP: f32 = 8.0;

/// 面板贴球落位的横坐标：球心在屏幕中线右侧 → 面板放球左边，否则放右边。
/// 全部入参同一坐标口径（物理像素或 pt），纵向由调用方对齐球顶并交给落位钳屏。
pub fn popup_x_beside_ball(ball_x: i32, ball_w: i32, popup_w: i32, mid_x: i32, gap: i32) -> i32 {
    if ball_x + ball_w / 2 > mid_x {
        ball_x - gap - popup_w
    } else {
        ball_x + ball_w + gap
    }
}

/// 按下 → 抬起的位移是否仍算点击（纯函数，单测覆盖）。
pub fn is_click(dx: i32, dy: i32) -> bool {
    dx.abs() <= CLICK_SLOP_PX && dy.abs() <= CLICK_SLOP_PX
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_vs_drag_threshold() {
        assert!(is_click(0, 0));
        assert!(is_click(3, -3));
        assert!(!is_click(4, 0));
        assert!(!is_click(0, -10));
    }

    #[test]
    fn popup_goes_to_the_roomier_side_of_ball() {
        // 屏宽 1600、中线 800；面板 420、球 44、留白 8。
        assert_eq!(popup_x_beside_ball(1500, 44, 420, 800, 8), 1500 - 8 - 420);
        assert_eq!(popup_x_beside_ball(100, 44, 420, 800, 8), 100 + 44 + 8);
    }

    #[test]
    fn frame_follows_settings() {
        let mut s = crate::settings::Settings::default();
        let f = frame_of(&s, true);
        assert!(!f.show, "默认不显示悬浮球");
        assert_eq!(f.pos, None);
        s.floating_ball_enabled = true;
        s.floating_ball_x = Some(100);
        s.floating_ball_y = Some(200);
        let f = frame_of(&s, false);
        assert!(f.show);
        assert_eq!(f.pos, Some((100, 200)));
        // 只记了一个坐标（手改配置）：视为未记录，走默认位置。
        s.floating_ball_y = None;
        assert_eq!(frame_of(&s, false).pos, None);
    }
}
