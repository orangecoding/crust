//! Window effects AppKit has no public calls for: an adjustable blur behind the window, and scaling
//! a whole window without laying it out again.
//!
//! The functions are looked up at run time. If a future macOS drops them, the window simply loses
//! the effect.

use std::ffi::{CStr, c_void};
use std::sync::OnceLock;
use std::time::Duration;

use objc2::MainThreadOnly;
use objc2_app_kit::{NSScreen, NSWindow};
use objc2_core_foundation::CGAffineTransform;
use objc2_foundation::NSRect;

struct WindowServer {
    connection: u32,
    set_blur: Option<unsafe extern "C" fn(u32, u32, i32) -> i32>,
    set_transform: Option<unsafe extern "C" fn(u32, u32, CGAffineTransform) -> i32>,
}

fn server() -> &'static WindowServer {
    static SERVER: OnceLock<WindowServer> = OnceLock::new();
    SERVER.get_or_init(|| unsafe {
        type Connect = unsafe extern "C" fn() -> u32;
        let connect: Option<Connect> = std::mem::transmute(symbol(c"CGSMainConnectionID"));
        WindowServer {
            connection: connect.map_or(0, |f| f()),
            set_blur: std::mem::transmute::<*mut c_void, Option<_>>(symbol(
                c"CGSSetWindowBackgroundBlurRadius",
            )),
            set_transform: std::mem::transmute::<*mut c_void, Option<_>>(symbol(
                c"CGSSetWindowTransform",
            )),
        }
    })
}

fn symbol(name: &CStr) -> *mut c_void {
    unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) }
}

/// Returns false if this macOS does not offer the effect.
pub fn set_blur(window: &NSWindow, radius: f64) -> bool {
    let s = server();
    let Some(f) = s.set_blur else { return false };
    unsafe {
        f(
            s.connection,
            window.windowNumber() as u32,
            radius.round() as i32,
        ) == 0
    }
}

/// Shows the window at `scale` around its center, moved down by `drop` points. The window itself
/// keeps its size, so its content does not notice. Returns false if macOS does not offer this.
pub fn set_scale(window: &NSWindow, scale: f64, drop: f64) -> bool {
    let s = server();
    let Some(f) = s.set_transform else {
        return false;
    };
    let Some(main) = NSScreen::screens(window.mtm()).firstObject() else {
        return false;
    };
    let frame = window.frame();
    let t = transform(
        frame.origin.x,
        below_top(main.frame(), frame),
        frame.size.width,
        frame.size.height,
        scale,
        drop,
    );
    unsafe { f(s.connection, window.windowNumber() as u32, t) == 0 }
}

/// How far the window is below the upper edge of the main screen, from where the window server
/// counts. AppKit counts from the bottom, and that is not always at 0.
fn below_top(main: NSRect, window: NSRect) -> f64 {
    main.max().y - window.max().y
}

/// The window server wants the way back: from a point on the screen to a point in the window.
fn transform(x: f64, y: f64, w: f64, h: f64, scale: f64, drop: f64) -> CGAffineTransform {
    let (cx, cy, k) = (x + w / 2.0, y + h / 2.0, 1.0 / scale);
    CGAffineTransform {
        a: k,
        b: 0.0,
        c: 0.0,
        d: k,
        tx: w / 2.0 - cx * k,
        ty: h / 2.0 - (cy + drop) * k,
    }
}

/// How far showing or hiding the window has come. It can be reversed at any point without a jump.
#[derive(Clone, Copy, Debug)]
pub struct Toggle {
    pub showing: bool,
    /// In seconds, the same for showing and hiding.
    length: f64,
    /// Linear progress, 0 hidden to 1 shown.
    progress: f64,
}

impl Toggle {
    pub fn new(showing: bool, length: f64) -> Toggle {
        Toggle {
            showing,
            // At least a moment, so that no animation means it is over with the first step.
            length: length.max(1e-6),
            progress: if showing { 0.0 } else { 1.0 },
        }
    }

    pub fn advance(&mut self, by: Duration) {
        let step = by.as_secs_f64().max(1e-6) / self.length;
        self.progress = (self.progress + if self.showing { step } else { -step }).clamp(0.0, 1.0);
    }

    pub fn finished(&self) -> bool {
        self.progress == if self.showing { 1.0 } else { 0.0 }
    }

    /// 0 while the window is there, 1 when it is gone.
    pub fn gone(&self) -> f64 {
        1.0 - self.progress
    }

    /// How visible the real window is while a staged animation plays. The two only overlap for a
    /// moment, which hides that the blur behind the window is missing on the stage.
    pub fn handover(&self) -> f64 {
        let overlap = (0.06 / self.length).min(0.07);
        1.0 - (self.gone() / overlap).min(1.0)
    }

    /// Opacity, scale and downward shift for fading.
    pub fn values(&self) -> (f64, f64, f64) {
        // Quick at first, then settling. Backwards that makes for a gentle start and a quick exit.
        let e = 1.0 - (1.0 - self.progress).powi(3);
        (e, 0.94 + 0.06 * e, 10.0 * (1.0 - e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::rect;

    fn apply(t: CGAffineTransform, x: f64, y: f64) -> (f64, f64) {
        (t.a * x + t.c * y + t.tx, t.b * x + t.d * y + t.ty)
    }

    #[test]
    fn finds_the_window_wherever_the_screen_begins() {
        // A virtual screen was seen at -1104 on 2026-12-30, and the window ended up below it.
        for bottom in [0.0, -1104.0] {
            let main = rect(0.0, bottom, 1702.0, 1104.0);
            let window = rect(371.0, bottom + 408.0, 960.0, 560.0);
            assert_eq!(below_top(main, window), 136.0, "from {bottom}");
        }
    }

    #[test]
    fn transform_at_full_size_is_the_window_position() {
        let t = transform(100.0, 50.0, 800.0, 600.0, 1.0, 0.0);
        assert_eq!(apply(t, 100.0, 50.0), (0.0, 0.0));
        assert_eq!(apply(t, 900.0, 650.0), (800.0, 600.0));
    }

    #[test]
    fn transform_scales_around_the_center() {
        let t = transform(100.0, 50.0, 800.0, 600.0, 0.5, 10.0);
        assert_eq!(apply(t, 500.0, 360.0), (400.0, 300.0));
        assert_eq!(apply(t, 300.0, 210.0), (0.0, 0.0));
    }

    #[test]
    fn staged_animations_start_and_end_with_the_real_window() {
        // The keyboard waits for the handover, so that takes no longer in slow motion.
        for length in [0.1, 0.9, 3.0] {
            let mut t = Toggle::new(false, length);
            assert_eq!((t.gone(), t.handover()), (0.0, 1.0));
            t.advance(Duration::from_millis(61));
            assert_eq!(t.handover(), 0.0);
            assert!(!t.finished());
            t.advance(Duration::from_secs_f64(length));
            assert!(t.finished() && t.gone() == 1.0);
        }
        // No animation is over at once.
        let mut t = Toggle::new(true, 0.0);
        t.advance(Duration::ZERO);
        assert!(t.finished());
    }

    #[test]
    fn toggle_runs_to_its_end_and_reverses_smoothly() {
        let ms = Duration::from_millis;
        let mut t = Toggle::new(true, 0.2);
        assert_eq!(t.values().0, 0.0);
        t.advance(ms(100));
        assert!(!t.finished());
        let before = t.values();
        t.showing = false;
        assert_eq!(t.values(), before);
        t.advance(ms(110));
        assert!(t.finished());
        assert_eq!(t.values().0, 0.0);

        let mut t = Toggle::new(true, 0.2);
        t.advance(ms(500));
        assert!(t.finished());
        assert_eq!(t.values(), (1.0, 1.0, 0.0));
    }
}
