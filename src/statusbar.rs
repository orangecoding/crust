//! The bar at the bottom: CPU, memory, network and time, and on the right the git branch and how much
//! of the limits of Claude Code is used up.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::app::app;
use crate::git::Summary;
use crate::limits::{Limits, Used};
use crate::metrics::{Sample, format_bytes};
use crate::theme::Rgb;
use crate::ui::{bar_color, color, draw_text, font, rect, symbol, text};

pub const HEIGHT: f64 = 26.0;
/// Readings kept for the graphs. At one every two seconds that is a bit over two minutes.
const HISTORY: usize = 70;
/// Their usual width, the smallest one that still says something, and how many there are.
const GRAPH: f64 = 70.0;
const SMALL_GRAPH: f64 = 24.0;
const GRAPHS: f64 = 4.0;
const GAP: f64 = 8.0;
/// Room for a branch. Longer names get shortened in the middle.
const BRANCH: f64 = 240.0;
/// With everything around it, a branch may be shortened to this before others have to go.
const SHORT_BRANCH: f64 = 120.0;
/// Length of the bars for the limits.
const METER: f64 = 36.0;

pub struct Ivars {
    samples: RefCell<VecDeque<Sample>>,
    git: RefCell<Option<Summary>>,
    limits: Cell<Limits>,
    /// Where the limits were drawn last. There, a tooltip has more to say.
    limits_area: Cell<NSRect>,
    clock: Retained<NSDateFormatter>,
}

define_class!(
    // SAFETY: NSView has no special requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "CrustStatusBar"]
    pub struct StatusBar;

    unsafe impl NSObjectProtocol for StatusBar {}

    impl StatusBar {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if let Some(window) = self.window() {
                window.performWindowDragWithEvent(event);
            }
        }

        #[unsafe(method_id(view:stringForToolTip:point:userData:))]
        fn tooltip(
            &self,
            _view: &NSView,
            _tag: NSToolTipTag,
            _point: NSPoint,
            _data: *mut std::ffi::c_void,
        ) -> Retained<NSString> {
            self.explain_limits()
        }
    }
);

impl StatusBar {
    pub fn new(mtm: MainThreadMarker) -> Retained<StatusBar> {
        let clock = NSDateFormatter::new();
        // Day, month and time in the order and with the 12 or 24 hours the user has chosen.
        clock.setLocalizedDateFormatFromTemplate(ns_string!("Mdjmm"));
        let ivars = Ivars {
            samples: RefCell::default(),
            git: RefCell::default(),
            limits: Cell::default(),
            limits_area: Cell::new(NSRect::ZERO),
            clock,
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        unsafe { msg_send![super(this), init] }
    }

    pub fn push(&self, sample: Sample) {
        let mut samples = self.ivars().samples.borrow_mut();
        if samples.len() == HISTORY {
            samples.pop_front();
        }
        samples.push_back(sample);
        self.setNeedsDisplay(true);
    }

    pub fn set_git(&self, summary: Option<Summary>) {
        if *self.ivars().git.borrow() != summary {
            self.ivars().git.replace(summary);
            self.setNeedsDisplay(true);
        }
    }

    pub fn set_limits(&self, limits: Limits) {
        if self.ivars().limits.replace(limits) != limits {
            self.setNeedsDisplay(true);
        }
    }

    fn explain_limits(&self) -> Retained<NSString> {
        let limits = self.ivars().limits.get();
        let line = |name: &str, used: Used| {
            let reset = used.resets.map(|at| {
                let at = NSDate::dateWithTimeIntervalSince1970(at);
                format!(", resets {}", self.ivars().clock.stringFromDate(&at))
            });
            let percent = used.percent;
            format!("{name}: {percent:.0}% used{}", reset.unwrap_or_default())
        };
        let lines: Vec<String> = limits
            .each()
            .map(|(_, name, used)| line(name, used))
            .collect();
        NSString::from_str(&format!("Claude Code\n{}", lines.join("\n")))
    }

    /// The tooltip belongs to the bars alone. Setting it anew closes one that is open, so that
    /// happens only when they have moved.
    fn place_tooltip(&self, area: NSRect) {
        if self.ivars().limits_area.replace(area) != area {
            self.removeAllToolTips();
            if area.size.width > 0.0 {
                let owner: &AnyObject = self;
                unsafe { self.addToolTipRect_owner_userData(area, owner, std::ptr::null_mut()) };
            }
        }
    }

    fn draw(&self) {
        let settings = app().settings();
        let bounds = self.bounds();
        bar_color(&settings.theme, settings.opacity).setFill();
        NSBezierPath::fillRect(bounds);

        let ansi = settings.theme.ansi;
        let (red, yellow, green) = (ansi[9], ansi[11], ansi[10]);
        let git = self.ivars().git.borrow();
        let git = git.as_ref().map(|summary| {
            let numbers = summary.numbers();
            let branch = width(&summary.branch).min(BRANCH);
            // Icon, branch and numbers with the gaps the pen leaves.
            let total = 20.0 + branch + 9.0 + width(&numbers) + 9.0;
            (summary, numbers, branch, total)
        });
        let git_total = git.as_ref().map_or(0.0, |g| g.3);
        let mut pen = Pen {
            x: 12.0,
            height: bounds.size.height,
            line: color(settings.theme.fg, 0.2),
            graph: 0.0,
            only_measures: true,
        };
        self.draw_measures(&mut pen, &ansi);
        let left = pen.x + 8.0;

        // If it gets tight, the graphs become smaller and go. Then the branch is shortened, and at
        // last the limits lose their numbers and disappear.
        let limits = self.ivars().limits.get();
        let free = bounds.size.width - left - git_total;
        let needs = |detail| limits_width(&limits, detail);
        let detail = limits.each().next().and_then(|_| {
            let short = free + git_total - git_total.min(SHORT_BRANCH);
            if free - needs(Detail::Full) >= GRAPHS * (GRAPH + GAP) {
                return Some(Detail::Full);
            }
            let others = [Detail::NoName, Detail::BarsOnly];
            others.into_iter().find(|d| needs(*d) <= short)
        });
        let limits_total = detail.map_or(0.0, needs);
        let graph = (free - limits_total) / GRAPHS - GAP;
        if graph >= SMALL_GRAPH {
            pen.graph = graph.min(GRAPH);
        }
        (pen.x, pen.only_measures) = (12.0, false);
        self.draw_measures(&mut pen, &ansi);
        let after_clock = pen.x + 8.0;

        // At the very edge the limits stay where they are when the branch changes.
        let edge = bounds.size.width - limits_total;
        if let Some(detail) = detail {
            pen.x = edge;
            pen.limits(&limits, detail, settings.theme.fg, [green, yellow, red]);
        }
        self.place_tooltip(match detail {
            Some(_) => rect(edge, 0.0, limits_total, bounds.size.height),
            None => NSRect::ZERO,
        });

        if let Some((summary, numbers, branch, total)) = git {
            let start = edge - total;
            // What does not fit between the clock and the edge is cut from the name.
            let missing = (after_clock - start).max(0.0);
            if branch - missing < 40.0_f64.min(branch) {
                return;
            }
            let tint = if summary.conflicts > 0 {
                red
            } else if summary.is_clean() {
                green
            } else {
                yellow
            };
            pen.x = start + missing;
            pen.icon("arrow.triangle.branch", tint);
            pen.place(&summary.branch, branch - missing, tint);
            pen.text(&numbers, "", tint);
        }
    }

    /// CPU, memory, network and time.
    fn draw_measures(&self, pen: &mut Pen, ansi: &[Rgb; 16]) {
        let samples = self.ivars().samples.borrow();
        let now = samples.back().copied().unwrap_or_default();
        let series = |f: fn(&Sample) -> f64| samples.iter().map(f).collect::<Vec<_>>();
        let red = ansi[9];
        pen.icon("cpu", red);
        pen.text(&format!("{:.0}%", now.cpu * 100.0), "100%", red);
        pen.graph(&series(|s| s.cpu), 1.0, red);
        pen.separator();

        let yellow = ansi[11];
        pen.icon("memorychip", yellow);
        pen.text(&format_bytes(now.mem_used as f64, 1024.0), "88 GB", yellow);
        pen.graph(&series(|s| s.mem_used as f64), now.mem_total as f64, yellow);
        pen.separator();

        let (green, blue) = (ansi[10], ansi[12]);
        pen.icon("network", green);
        pen.text(
            &format!("{}↓", format_bytes(now.down, 1000.0)),
            "888 kB↓",
            green,
        );
        let peak = |v: &[f64]| v.iter().copied().fold(1024.0, f64::max);
        let (down, up) = (series(|s| s.down), series(|s| s.up));
        pen.graph(&down, peak(&down), green);
        pen.text(
            &format!("{}↑", format_bytes(now.up, 1000.0)),
            "888 kB↑",
            blue,
        );
        pen.graph(&up, peak(&up), blue);
        pen.separator();

        let lavender = ansi[12].mix(ansi[13], 0.4);
        pen.icon("clock", lavender);
        let time = self
            .ivars()
            .clock
            .stringFromDate(&NSDate::now())
            .to_string();
        pen.text(&time, "", lavender);
    }
}

fn regular() -> Retained<NSFont> {
    font(12.0, unsafe { NSFontWeightRegular })
}

fn width(s: &str) -> f64 {
    let black = NSColor::blackColor();
    let line = text(s, &regular(), &black, NSTextAlignment::Left);
    line.size().width.ceil()
}

/// How much is shown of the limits.
#[derive(Clone, Copy, PartialEq)]
enum Detail {
    Full,
    NoName,
    BarsOnly,
}

const OWNER: &str = "Claude";

fn limits_width(limits: &Limits, detail: Detail) -> f64 {
    // A line and a gap, and for each bar its label and what the pen leaves behind.
    let name = match detail {
        Detail::Full => width(OWNER) + 9.0,
        _ => 0.0,
    };
    let number = match detail {
        Detail::BarsOnly => 4.0,
        _ => width("100%") + 9.0,
    };
    let bars = limits.each().map(|(label, ..)| width(label) + 6.0);
    12.0 + name + bars.map(|w| w + METER + 6.0 + number).sum::<f64>()
}

/// Places items one after the other, left to right.
struct Pen {
    x: f64,
    height: f64,
    line: Retained<NSColor>,
    /// Width of the graphs, zero for none.
    graph: f64,
    /// To find out how much room everything takes, without drawing it.
    only_measures: bool,
}

impl Pen {
    fn icon(&mut self, name: &str, tint: Rgb) {
        if let Some(image) = symbol(name, 12.0, &color(tint, 1.0)) {
            let size = image.size();
            if !self.only_measures {
                let y = (self.height - size.height) / 2.0;
                image.drawInRect(rect(self.x, y, size.width, size.height));
            }
            self.x += size.width + 6.0;
        }
    }

    /// `widest` reserves space, so that the items behind do not move with every update.
    fn text(&mut self, s: &str, widest: &str, tint: Rgb) {
        self.place(s, width(s).max(width(widest)), tint);
    }

    fn place(&mut self, s: &str, width: f64, tint: Rgb) {
        let area = rect(self.x, 0.0, width + 1.0, self.height);
        let left = NSTextAlignment::Left;
        if !self.only_measures {
            draw_text(s, &regular(), &color(tint, 1.0), left, area);
        }
        self.x += width + 9.0;
    }

    fn graph(&mut self, values: &[f64], max: f64, tint: Rgb) {
        if self.graph == 0.0 {
            return;
        }
        let (top, bottom) = (6.0, self.height - 7.0);
        let step = self.graph / (HISTORY - 1) as f64;
        let start = self.x + self.graph - values.len().saturating_sub(1) as f64 * step;
        let path = NSBezierPath::bezierPath();
        for (i, v) in values.iter().enumerate() {
            let share = (v / max.max(f64::MIN_POSITIVE)).clamp(0.0, 1.0);
            let p = NSPoint::new(start + i as f64 * step, bottom - share * (bottom - top));
            if i == 0 {
                path.moveToPoint(p);
            } else {
                path.lineToPoint(p);
            }
        }
        if values.len() > 1 {
            path.setLineWidth(1.0);
            path.setLineJoinStyle(NSLineJoinStyle::Round);
            color(tint, 0.95).setStroke();
            path.stroke();
            path.lineToPoint(NSPoint::new(self.x + self.graph, bottom));
            path.lineToPoint(NSPoint::new(start, bottom));
            color(tint, 0.18).setFill();
            path.fill();
        }
        self.x += self.graph + GAP;
    }

    /// `colors` are for plenty, little and hardly anything left.
    fn limits(&mut self, limits: &Limits, detail: Detail, fg: Rgb, colors: [Rgb; 3]) {
        self.separator();
        if detail == Detail::Full {
            self.text(OWNER, "", fg);
        }
        for (label, _, used) in limits.each() {
            let tint = match used.percent {
                p if p >= 90.0 => colors[2],
                p if p >= 70.0 => colors[1],
                _ => colors[0],
            };
            self.place(label, width(label), fg);
            self.x -= 3.0;
            let share = (used.percent / 100.0).clamp(0.0, 1.0);
            let thick = 6.0;
            let y = (self.height - thick) / 2.0;
            for (long, alpha) in [(METER, 0.25), (METER * share, 1.0)] {
                // Shorter than it is thick, a rounded bar would bulge.
                let long = if alpha == 1.0 && share > 0.0 {
                    long.max(thick)
                } else {
                    long
                };
                color(tint, alpha).setFill();
                let area = rect(self.x, y, long, thick);
                let round = thick / 2.0;
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, round, round).fill();
            }
            self.x += METER + 6.0;
            if detail == Detail::BarsOnly {
                self.x += 4.0;
            } else {
                self.text(&format!("{:.0}%", used.percent), "100%", tint);
            }
        }
    }

    fn separator(&mut self) {
        if !self.only_measures {
            self.line.setFill();
            NSBezierPath::fillRect(rect(self.x + 1.0, 5.0, 1.0, self.height - 10.0));
        }
        self.x += 12.0;
    }
}
