//! The bar at the bottom: CPU, memory, network and time, and on the right the git branch and how much
//! of the limits of Claude Code is used up.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::app::{app, on_main};
use crate::git::Summary;
use crate::kube::Context;
use crate::limits::{Assistant, Limits, Used};
use crate::metrics::{Sample, format_bytes};
use crate::theme::Rgb;
use crate::ui::{self, bar_color, color, draw_text, font, rect, symbol, text};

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
/// Icon and gaps of the cluster.
const KUBE: f64 = 29.0;
/// Length of the bars for the limits.
const METER: f64 = 36.0;

/// Stands in for what there is while the tour is here.
#[derive(Default)]
pub struct Example {
    pub kube: Option<Context>,
    pub git: Option<Summary>,
}

pub struct Ivars {
    samples: RefCell<VecDeque<Sample>>,
    git: RefCell<Option<Summary>>,
    kube: RefCell<Option<Context>>,
    example: RefCell<Example>,
    /// Where the branch and the cluster were drawn last.
    git_area: Cell<NSRect>,
    kube_area: Cell<NSRect>,
    /// The mouse is on the cluster, or the list of its pods is open.
    is_pointed: Cell<bool>,
    is_open: Cell<bool>,
    limits: Cell<Limits>,
    /// Whose limits these are.
    owner: Cell<Assistant>,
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

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            ui::track(self);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.set_pointed(self.is_on_kube(event) && !app().tour().is_open());
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _: &NSEvent) {
            self.set_pointed(false);
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            let area = self.kube_area();
            self.addCursorRect_cursor(area, &NSCursor::pointingHandCursor());
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if self.is_on_kube(event) {
                app().pods().toggle();
            } else if let Some(window) = self.window() {
                window.performWindowDragWithEvent(event);
            }
        }

        #[unsafe(method_id(view:stringForToolTip:point:userData:))]
        fn tooltip(
            &self,
            _view: &NSView,
            _tag: NSToolTipTag,
            point: NSPoint,
            _data: *mut std::ffi::c_void,
        ) -> Retained<NSString> {
            let area = self.ivars().kube_area.get();
            if self.mouse_inRect(point, area) {
                self.explain_kube()
            } else {
                self.explain_limits()
            }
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
            kube: RefCell::default(),
            example: RefCell::default(),
            git_area: Cell::default(),
            kube_area: Cell::default(),
            is_pointed: Cell::default(),
            is_open: Cell::default(),
            limits: Cell::default(),
            owner: Cell::default(),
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

    pub fn set_kube(&self, context: Option<Context>) {
        if *self.ivars().kube.borrow() != context {
            self.ivars().kube.replace(context);
            self.setNeedsDisplay(true);
        }
    }

    pub fn show_example(&self, example: Example) {
        self.ivars().example.replace(example);
        self.setNeedsDisplay(true);
    }

    /// The cluster stays lit as long as its pods are listed.
    pub fn set_open(&self, is_open: bool) {
        if self.ivars().is_open.replace(is_open) != is_open {
            self.setNeedsDisplay(true);
        }
    }

    fn set_pointed(&self, is_pointed: bool) {
        if self.ivars().is_pointed.replace(is_pointed) != is_pointed {
            self.setNeedsDisplay(true);
        }
    }

    /// Where the branch is, if there is one.
    pub fn git_area(&self) -> NSRect {
        self.ivars().git_area.get()
    }

    /// Where the cluster is, if there is one.
    pub fn kube_area(&self) -> NSRect {
        self.ivars().kube_area.get()
    }

    fn is_on_kube(&self, event: &NSEvent) -> bool {
        let at = self.convertPoint_fromView(event.locationInWindow(), None);
        NSPointInRect(at, self.kube_area())
    }

    pub fn set_limits(&self, owner: Assistant, limits: Limits) {
        let iv = self.ivars();
        let same = iv.owner.replace(owner) == owner;
        if iv.limits.replace(limits) != limits || !same {
            self.setNeedsDisplay(true);
        }
    }

    fn explain_limits(&self) -> Retained<NSString> {
        let limits = self.ivars().limits.get();
        let line = |used: Used| {
            let reset = used.resets.map(|at| {
                let at = NSDate::dateWithTimeIntervalSince1970(at);
                format!(", resets {}", self.ivars().clock.stringFromDate(&at))
            });
            let percent = used.percent;
            let name = used.name();
            format!("{name}: {percent:.0}% used{}", reset.unwrap_or_default())
        };
        let lines: Vec<String> = limits.each().map(line).collect();
        let owner = self.ivars().owner.get().name();
        NSString::from_str(&format!("{owner}\n{}", lines.join("\n")))
    }

    /// The names in full, there is not always room for them.
    fn explain_kube(&self) -> Retained<NSString> {
        let example = self.ivars().example.borrow().kube.clone();
        let context = example.or_else(|| self.ivars().kube.borrow().clone());
        let context = context.unwrap_or_default();
        let namespace = context.namespace.as_deref().unwrap_or("default");
        NSString::from_str(&format!(
            "Kubernetes\nContext: {}\nCluster: {}\nNamespace: {namespace}\nClick for the pods",
            context.name, context.cluster
        ))
    }

    /// Only two parts have a tooltip. Setting them anew closes one that is open, so that happens
    /// only when they have moved.
    fn place_tooltips(&self, limits: NSRect, kube: NSRect) {
        let iv = self.ivars();
        let same = iv.limits_area.replace(limits) == limits;
        if iv.kube_area.replace(kube) != kube || !same {
            self.removeAllToolTips();
            if let Some(window) = self.window() {
                window.invalidateCursorRectsForView(self);
            }
            for area in [limits, kube] {
                if area.size.width > 0.0 {
                    let owner: &AnyObject = self;
                    let nothing = std::ptr::null_mut();
                    unsafe { self.addToolTipRect_owner_userData(area, owner, nothing) };
                }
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
        let example = self.ivars().example.borrow();
        let git = self.ivars().git.borrow();
        let git = example.git.as_ref().or(git.as_ref()).map(|summary| {
            let numbers = summary.numbers();
            let branch = width(&summary.branch).min(BRANCH);
            // Icon, branch and numbers with the gaps the pen leaves.
            let total = 20.0 + branch + 9.0 + width(&numbers) + 9.0;
            (summary, numbers, branch, total)
        });
        let git_total = git.as_ref().map_or(0.0, |g| g.3);
        let kube = self.ivars().kube.borrow();
        let kube = example.kube.as_ref().or(kube.as_ref()).map(|context| {
            let label = context.label();
            let name = width(&label).min(BRANCH);
            (context, label, name)
        });
        let kube_total = kube.as_ref().map_or(0.0, |k| KUBE + k.2);
        let mut pen = Pen {
            x: 12.0,
            height: bounds.size.height,
            line: color(settings.theme.fg, 0.2),
            graph: 0.0,
            only_measures: true,
        };
        self.draw_measures(&mut pen, &ansi);
        let left = pen.x + 8.0;

        // If it gets tight, the graphs become smaller and go. Then the names are shortened, and at
        // last the limits lose their numbers and disappear.
        let limits = self.ivars().limits.get();
        let free = bounds.size.width - left - git_total - kube_total;
        let owner = self.ivars().owner.get().short_name();
        let needs = |detail| limits_width(&limits, owner, detail);
        let detail = limits.each().next().and_then(|_| {
            let shorter = |total: f64| total - total.min(SHORT_BRANCH);
            let short = free + shorter(git_total) + shorter(kube_total);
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
            let name = (detail == Detail::Full).then_some(owner);
            pen.limits(
                &limits,
                name,
                detail,
                settings.theme.fg,
                [green, yellow, red],
            );
        }
        let limits_area = match detail {
            Some(_) => rect(edge, 0.0, limits_total, bounds.size.height),
            None => NSRect::ZERO,
        };

        let names = [
            kube.as_ref().map(|k| (KUBE, k.2)),
            git.as_ref().map(|g| (g.3 - g.2, g.2)),
        ];
        let [kube_room, git_room] = share(edge - after_clock, names);
        let mut start = edge;
        let mut git_area = NSRect::ZERO;
        if let Some((summary, numbers, branch, total)) = &git
            && let Some(room) = git_room
        {
            let tint = tint(summary, settings.theme.fg, [green, yellow, red]);
            let whole = total - branch + room;
            start -= whole;
            // Without the gap the pen leaves behind, but with some room on both sides.
            git_area = rect(start - 6.0, 0.0, whole + 3.0, bounds.size.height);
            pen.x = start;
            pen.icon("arrow.triangle.branch", tint);
            pen.place(&summary.branch, room, tint);
            pen.text(numbers, "", tint);
        }
        let mut kube_area = NSRect::ZERO;
        if let Some((context, label, _)) = &kube
            && let Some(room) = kube_room
        {
            // Whoever sees red should think twice.
            let tint = if context.is_production() {
                red
            } else {
                ansi[12]
            };
            start -= KUBE + room;
            kube_area = rect(start - 6.0, 0.0, KUBE + room + 3.0, bounds.size.height);
            let light = match (self.ivars().is_open.get(), self.ivars().is_pointed.get()) {
                (true, _) => 0.16,
                (_, true) => 0.12,
                _ => 0.0,
            };
            color(settings.theme.fg, light).setFill();
            let back = rect(kube_area.origin.x, 3.0, kube_area.size.width, 20.0);
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(back, 5.0, 5.0).fill();
            pen.x = start;
            pen.icon("helm", tint);
            pen.place(label, room, tint);
        }
        let iv = self.ivars();
        let before = (iv.git_area.replace(git_area), iv.kube_area.get());
        self.place_tooltips(limits_area, kube_area);
        if before != (git_area, kube_area) && app().tour().is_open() {
            on_main(|app| app.tour().follow());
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

/// The color of a branch: one of `colors` for clean, changed and in conflict, and `plain` if nobody
/// knows.
fn tint(summary: &Summary, plain: Rgb, colors: [Rgb; 3]) -> Rgb {
    match summary {
        s if s.is_unknown => plain,
        s if s.conflicts > 0 => colors[2],
        s if s.is_clean() => colors[0],
        _ => colors[1],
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

/// Distributes the room between the clock and the limits among the names of the cluster and the
/// branch. Each comes with the room for what belongs to it, and gets what is left for the name
/// itself. The branch is the first to give way, because the wrong cluster does more harm.
fn share(room: f64, wanted: [Option<(f64, f64)>; 2]) -> [Option<f64>; 2] {
    /// Below that, a name says nothing any more.
    const LEAST: f64 = 40.0;
    let [mut kube, mut git] = wanted;
    loop {
        let total: f64 = [kube, git]
            .iter()
            .flatten()
            .map(|(rest, name)| rest + name)
            .sum();
        let mut missing = (total - room).max(0.0);
        for (_, name) in [&mut git, &mut kube].into_iter().flatten() {
            let cut = missing.min(*name - LEAST.min(*name));
            *name -= cut;
            missing -= cut;
        }
        if missing <= 0.0 {
            return [kube, git].map(|w| w.map(|(_, name)| name));
        }
        if git.is_some() {
            (kube, git) = (wanted[0], None);
        } else {
            return [None, None];
        }
    }
}

/// How much is shown of the limits.
#[derive(Clone, Copy, PartialEq)]
enum Detail {
    Full,
    NoName,
    BarsOnly,
}

fn limits_width(limits: &Limits, owner: &str, detail: Detail) -> f64 {
    // A line and a gap, and for each bar its label and what the pen leaves behind.
    let name = match detail {
        Detail::Full => width(owner) + 9.0,
        _ => 0.0,
    };
    let number = match detail {
        Detail::BarsOnly => 4.0,
        _ => width("100%") + 9.0,
    };
    let bars = limits.each().map(|used| width(&used.label()) + 6.0);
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
    fn limits(
        &mut self,
        limits: &Limits,
        owner: Option<&str>,
        detail: Detail,
        fg: Rgb,
        colors: [Rgb; 3],
    ) {
        self.separator();
        if let Some(owner) = owner {
            self.text(owner, "", fg);
        }
        for used in limits.each() {
            let tint = match used.percent {
                p if p >= 90.0 => colors[2],
                p if p >= 70.0 => colors[1],
                _ => colors[0],
            };
            let label = used.label();
            self.place(&label, width(&label), fg);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cluster_stays_longer_than_the_branch() {
        let both = [Some((30.0, 100.0)), Some((50.0, 200.0))];
        assert_eq!(share(400.0, both), [Some(100.0), Some(200.0)]);
        assert_eq!(share(300.0, both), [Some(100.0), Some(120.0)]);
        assert_eq!(share(200.0, both), [Some(80.0), Some(40.0)]);
        assert_eq!(share(150.0, both), [Some(100.0), None]);
        assert_eq!(share(80.0, both), [Some(50.0), None]);
        assert_eq!(share(60.0, both), [None, None]);
        // Short names are not cut at all.
        assert_eq!(share(60.0, [None, Some((50.0, 10.0))]), [None, Some(10.0)]);
        assert_eq!(share(59.0, [None, Some((50.0, 10.0))]), [None, None]);
        assert_eq!(share(10.0, [None, None]), [None, None]);
    }

    #[test]
    fn green_only_if_git_says_so() {
        let [plain, green, yellow, red] = [0, 1, 2, 3].map(|n| Rgb(n, 0, 0));
        let color = |summary| tint(&summary, plain, [green, yellow, red]);
        let mut summary = Summary::default();
        assert_eq!(color(summary.clone()), green);
        summary.changed = 1;
        assert_eq!(color(summary.clone()), yellow);
        summary.conflicts = 1;
        assert_eq!(color(summary.clone()), red);
        summary.is_unknown = true;
        assert_eq!(color(summary), plain);
    }
}
