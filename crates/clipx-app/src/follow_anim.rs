//! 浮窗跟随动画：纯计算（不依赖 Win32 / GPUI），便于单测。
//!
//! 行内补全卡片和队列 HUD 的锚点变化时，不再一次 `SetWindowPos` 跳过去，
//! 而是从当前显示位置按缓出曲线滑到新目标；中途目标又变时从插值当前位置接续，
//! 避免回跳。时长/帧间隔由这里统一约定。

use std::time::{Duration, Instant};

/// 单次跟随滑动时长（毫秒）：够平滑，又不至于明显落后于光标。
pub const FOLLOW_ANIM_MS: u64 = 150;
/// 动画帧间隔（毫秒，约 60fps）。
pub const FOLLOW_ANIM_TICK_MS: u64 = 16;

pub const FOLLOW_ANIM_DURATION: Duration = Duration::from_millis(FOLLOW_ANIM_MS);

/// 三次缓出：起步快、收尾稳，跟随场景看起来最跟手。
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    1.0 - inv * inv * inv
}

/// 单窗的跟随动画状态：记录起点/目标/起始时刻，按单调时钟采样。
#[derive(Debug, Clone)]
pub struct FollowAnim {
    active: bool,
    from_x: f32,
    from_y: f32,
    to_x: f32,
    to_y: f32,
    started: Instant,
    duration: Duration,
}

impl Default for FollowAnim {
    fn default() -> Self {
        Self::new()
    }
}

impl FollowAnim {
    pub fn new() -> Self {
        Self {
            active: false,
            from_x: 0.0,
            from_y: 0.0,
            to_x: 0.0,
            to_y: 0.0,
            started: Instant::now(),
            duration: FOLLOW_ANIM_DURATION,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// 直接落位：取消动画，当前位置与目标都设成 `(x, y)`。
    pub fn jump(&mut self, x: i32, y: i32) {
        self.active = false;
        self.from_x = x as f32;
        self.from_y = y as f32;
        self.to_x = x as f32;
        self.to_y = y as f32;
    }

    /// 取消动画（停在当前位置；下次 `jump`/`start` 会覆盖起点）。
    pub fn cancel(&mut self) {
        self.active = false;
    }

    /// 当前插值位置（浮点）；未在动画时即停在目标处。
    pub fn current(&self, now: Instant) -> (f32, f32) {
        if !self.active {
            return (self.to_x, self.to_y);
        }
        let t = self.progress(now);
        let e = ease_out_cubic(t);
        (
            self.from_x + (self.to_x - self.from_x) * e,
            self.from_y + (self.to_y - self.from_y) * e,
        )
    }

    /// 开始一段新动画：从 `(cur_x, cur_y)` 滑到 `(to_x, to_y)`。
    /// 目标与起点重合（< 0.5px）时返回 false（无需动画）。
    pub fn start(&mut self, cur_x: f32, cur_y: f32, to_x: i32, to_y: i32, now: Instant) -> bool {
        let tx = to_x as f32;
        let ty = to_y as f32;
        self.from_x = cur_x;
        self.from_y = cur_y;
        self.to_x = tx;
        self.to_y = ty;
        self.started = now;
        if (cur_x - tx).abs() < 0.5 && (cur_y - ty).abs() < 0.5 {
            self.active = false;
            self.from_x = tx;
            self.from_y = ty;
            return false;
        }
        self.active = true;
        true
    }

    /// 采样当前应落到的整数坐标 + 是否仍在动画中。
    /// 到达终点时自动结束动画并精确停在目标坐标。
    pub fn sample(&mut self, now: Instant) -> (i32, i32, bool) {
        if !self.active {
            return (self.to_x.round() as i32, self.to_y.round() as i32, false);
        }
        let t = self.progress(now);
        if t >= 1.0 {
            self.active = false;
            self.from_x = self.to_x;
            self.from_y = self.to_y;
            return (self.to_x.round() as i32, self.to_y.round() as i32, false);
        }
        let (x, y) = self.current(now);
        (x.round() as i32, y.round() as i32, true)
    }

    fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started);
        let total = self.duration.as_secs_f32().max(0.001);
        (elapsed.as_secs_f32() / total).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ease_out_cubic_endpoints_and_monotonic() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_cubic(-1.0), 0.0);
        assert_eq!(ease_out_cubic(2.0), 1.0);
        let mut prev = 0.0;
        for i in 1..=10 {
            let v = ease_out_cubic(i as f32 / 10.0);
            assert!(v >= prev, "缓出曲线必须单调递增");
            prev = v;
        }
        // 缓出：前半段就走完大部分路程。
        assert!(ease_out_cubic(0.5) > 0.8);
    }

    #[test]
    fn jump_lands_immediately_and_is_inactive() {
        let mut a = FollowAnim::new();
        a.jump(100, -40);
        assert!(!a.is_active());
        let (x, y, active) = a.sample(Instant::now());
        assert_eq!((x, y, active), (100, -40, false));
    }

    #[test]
    fn start_slides_and_finishes_exactly_at_target() {
        let mut a = FollowAnim::new();
        a.jump(0, 0);
        let t0 = Instant::now();
        assert!(a.start(0.0, 0.0, 200, 100, t0));
        assert!(a.is_active());
        let (mx, my, active) = a.sample(t0 + Duration::from_millis(FOLLOW_ANIM_MS / 2));
        assert!(active);
        assert!(mx > 0 && mx < 200, "中途应在起点终点之间：{mx}");
        assert!(my > 0 && my < 100, "中途应在起点终点之间：{my}");
        let (x, y, active) = a.sample(t0 + Duration::from_millis(FOLLOW_ANIM_MS));
        assert!(!active);
        assert_eq!((x, y), (200, 100));
        assert!(!a.is_active());
    }

    #[test]
    fn retarget_midway_continues_from_interpolated_position() {
        let mut a = FollowAnim::new();
        a.jump(0, 0);
        let t0 = Instant::now();
        assert!(a.start(0.0, 0.0, 100, 0, t0));
        let mid = t0 + Duration::from_millis(FOLLOW_ANIM_MS / 2);
        let (cx, cy) = a.current(mid);
        assert!(cx > 0.0 && cx < 100.0);
        // 中途改目标：起点必须是当前插值位置，不能从旧起点/旧目标重新起跳。
        assert!(a.start(cx, cy, -100, 50, mid));
        let (nx, ny, active) = a.sample(mid);
        assert!(active);
        assert!((nx as f32 - cx).abs() <= 1.0, "换目标瞬间不应跳变：{nx} vs {cx}");
        assert!((ny as f32 - cy).abs() <= 1.0, "换目标瞬间不应跳变：{ny} vs {cy}");
        let (x, y, active) = a.sample(mid + Duration::from_millis(FOLLOW_ANIM_MS));
        assert!(!active);
        assert_eq!((x, y), (-100, 50));
    }

    #[test]
    fn start_at_same_point_needs_no_animation() {
        let mut a = FollowAnim::new();
        a.jump(50, 60);
        let now = Instant::now();
        assert!(!a.start(50.0, 60.0, 50, 60, now));
        assert!(!a.is_active());
        assert_eq!(a.sample(now), (50, 60, false));
    }

    #[test]
    fn cancel_stops_sampling_midway() {
        let mut a = FollowAnim::new();
        a.jump(0, 0);
        let t0 = Instant::now();
        a.start(0.0, 0.0, 80, 0, t0);
        a.cancel();
        assert!(!a.is_active());
        let (_x, _y, active) = a.sample(t0 + Duration::from_millis(10));
        assert!(!active);
    }
}