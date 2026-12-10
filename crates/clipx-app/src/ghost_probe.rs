//! ghost 定位后台探针：UIA TextPattern2 的 caret 矩形。
//!
//! 为什么不在逻辑线程同步取：Chromium/Electron 上 `GetFocusedElement` 冷启可达
//! 数百毫秒（首次查询还会触发无障碍树构建，实测 3.8s），热路径也要 ~50ms。
//! 每键同步会把行内补全拖到卡顿。这里单线程串行、只做最新一次请求，
//! 结果经 `AppEvt::GhostCaret` 回投逻辑线程；过期结果由代际丢弃。

use std::sync::mpsc::{channel, Sender};
use std::sync::OnceLock;

pub struct Probe {
    pub gen: u64,
    pub exe: String,
    /// 同一时刻的 TSF 矩形：UIA 底 - TSF 底 = 该宿主的垂直播偏移。
    pub tsf: Option<(i32, i32, i32, i32)>,
    pub evt: Sender<crate::logic::AppEvt>,
}

static TX: OnceLock<Sender<Probe>> = OnceLock::new();

/// 非阻塞投递一次探针请求（同进程只起一个 worker）。
pub fn request(
    gen: u64,
    exe: String,
    tsf: Option<(i32, i32, i32, i32)>,
    evt: Sender<crate::logic::AppEvt>,
) {
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel::<Probe>();
        let _ = std::thread::Builder::new()
            .name("clipx-ghost-probe".into())
            .spawn(move || worker(rx));
        tx
    });
    let _ = tx.send(Probe {
        gen,
        exe,
        tsf,
        evt,
    });
}

fn worker(rx: std::sync::mpsc::Receiver<Probe>) {
    while let Ok(mut req) = rx.recv() {
        // 只做最新一次：UIA 查的是「此刻的焦点」，排队中的旧请求没有意义。
        while let Ok(next) = rx.try_recv() {
            req = next;
        }
        let fg0 = crate::win_popup::foreground_hwnd();
        let (rect, branch) = crate::win_popup::uia_caret_rect_now();
        // 查询跨了窗口切换：UIA 矩形属于另一个宿主，和请求里的 TSF 配对无效。
        let (rect, branch) = if fg0 == crate::win_popup::foreground_hwnd() && fg0 != 0 {
            (rect, branch)
        } else {
            (None, "fg-changed".to_string())
        };
        let _ = req.evt.send(crate::logic::AppEvt::GhostCaret {
            gen: req.gen,
            exe: req.exe,
            tsf: req.tsf,
            rect,
            branch,
        });
    }
}
