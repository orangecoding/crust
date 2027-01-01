//! The tour for new users: where it stops, what it shows there, and where its cards go. How that
//! looks is in `tourview`.
//!
//! Nobody has a cluster, a branch and a question at hand at the first start, so the tour brings
//! examples. They are only shown, nothing is asked and nothing is written to the terminal.

use std::path::PathBuf;

use objc2_foundation::{NSPoint, NSRect, NSSize};

use crate::agent;
use crate::context::{self, Source};
use crate::git;
use crate::home;
use crate::homechat::HomeChat;
use crate::input::{Mods, key};
use crate::kube;
use crate::limits::{Answer, Assistant, Light};
use crate::pods::{self, PodList};
use crate::settings::Page;
use crate::talk::{Partner, Phase, Talk};

/// How long the way from one stop to the next takes, in seconds.
pub const WAY: f64 = 0.28;
/// Between a card and what it is about, and between it and the edges of the window.
const ABOVE: f64 = 15.0;
const MARGIN: f64 = 12.0;
/// The notch stays this far away from the round corners.
const CORNER: f64 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Welcome,
    Ask,
    Home,
    Pods,
    Git,
    /// The hotkey, and how to see all this again.
    Last,
}

impl Stop {
    const ALL: [Stop; 6] = [
        Stop::Welcome,
        Stop::Ask,
        Stop::Home,
        Stop::Pods,
        Stop::Git,
        Stop::Last,
    ];

    /// Those with something to see.
    pub const SIGHTS: [Stop; 4] = [Stop::Ask, Stop::Home, Stop::Pods, Stop::Git];

    pub fn next(self) -> Option<Stop> {
        Stop::ALL.get(self as usize + 1).copied()
    }

    pub fn before(self) -> Option<Stop> {
        Stop::ALL[..self as usize].last().copied()
    }
}

/// What a click or a key does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Next,
    Back,
    End,
    Go(Stop),
    Settings(Page),
    SignIn,
}

pub fn act_for(stop: Stop, code: u16, mods: Mods) -> Option<Act> {
    let act = match code {
        _ if mods != Mods::default() => return None,
        key::RETURN | key::ENTER if stop == Stop::Last => Act::End,
        key::RETURN | key::ENTER | key::RIGHT => Act::Next,
        key::LEFT => Act::Back,
        key::ESCAPE => Act::End,
        _ => return None,
    };
    let leads_on = match act {
        Act::Next => stop.next().is_some(),
        Act::Back => stop.before().is_some(),
        _ => true,
    };
    leads_on.then_some(act)
}

/// Where a card goes, and the middle of its notch. Counted from the upper left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub area: NSRect,
    pub notch: Option<f64>,
}

/// Above what it is about, or in the middle of the window if that is nothing in particular.
pub fn spot(about: Option<NSRect>, card: NSSize, window: NSSize) -> Spot {
    let at = |x: f64, y: f64| {
        // Whatever happens, the upper left corner can be seen.
        let x = x.min(window.width - MARGIN - card.width).max(MARGIN);
        NSRect::new(NSPoint::new(x, y.max(MARGIN)), card)
    };
    let Some(about) = about else {
        let (x, y) = (window.width - card.width, window.height - card.height);
        return Spot {
            area: at((x / 2.0).floor(), (y / 2.0).floor()),
            notch: None,
        };
    };
    let middle = about.origin.x + about.size.width / 2.0;
    let area = at(
        (middle - card.width / 2.0).round(),
        about.origin.y - ABOVE - card.height,
    );
    let (left, right) = (area.origin.x, area.origin.x + card.width);
    let notch = middle.min(right - CORNER).max(left + CORNER);
    Spot {
        area,
        notch: Some(notch),
    }
}

/// Begins and ends slowly. `t` goes from 0 to 1.
pub fn ease(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Some way from one place to another.
pub fn between(from: NSRect, to: NSRect, way: f64) -> NSRect {
    let mix = |a: f64, b: f64| a + (b - a) * way;
    NSRect::new(
        NSPoint::new(
            mix(from.origin.x, to.origin.x),
            mix(from.origin.y, to.origin.y),
        ),
        NSSize::new(
            mix(from.size.width, to.size.width),
            mix(from.size.height, to.size.height),
        ),
    )
}

/// Whether something can be used already, and the button that leads there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setup {
    pub light: Light,
    pub text: String,
    pub button: &'static str,
    pub act: Act,
}

/// `asks` is false for those who have given Command-K back to the terminal.
pub fn ask_state(assistant: Option<Assistant>, asks: bool, answer: Answer) -> Setup {
    let settings = |light, text: String| Setup {
        light,
        text,
        button: "AI settings…",
        act: Act::Settings(Page::Ai),
    };
    let Some(assistant) = assistant else {
        let text = "Switched off. Pick Claude Code or Codex in the settings.";
        return settings(Light::Off, text.into());
    };
    if !asks {
        return settings(Light::Off, "Switched off in the settings".into());
    }
    let name = assistant.name();
    let other = match assistant {
        Assistant::Claude => Assistant::Codex.name(),
        Assistant::Codex => Assistant::Claude.name(),
    };
    match answer {
        Answer::NotAsked => settings(Light::Off, format!("Looking for {name}…")),
        Answer::Known(_) => settings(Light::Good, format!("{name}: connected")),
        Answer::Failed => settings(Light::Almost, format!("{name} does not answer")),
        Answer::NotInstalled => settings(
            Light::Bad,
            format!("{name}: not found on this Mac. Install it, or pick {other} in the settings."),
        ),
        Answer::NoProgram => settings(
            Light::Bad,
            format!("{name}: there is no program at the path in the settings."),
        ),
        Answer::NoPlan => Setup {
            light: Light::Almost,
            text: format!("{name}: found, but not signed in to a plan"),
            button: "Sign in…",
            act: Act::SignIn,
        },
    }
}

/// What the card about questions promises. `blacks_out` is false for those who have switched that
/// off.
pub fn ask_promise(blacks_out: bool) -> &'static str {
    if blacks_out {
        "No key, no extra account. Crust uses the one already on your Mac, and blacks out passwords \
         before it sends anything."
    } else {
        "No key, no extra account. Crust uses the one already on your Mac."
    }
}

pub fn home_state(state: &home::State) -> Setup {
    let (light, text) = match state {
        home::State::Empty => (Light::Off, "Not set up yet".into()),
        // What the settings say after that is on the card already.
        home::State::Good(_) => (Light::Good, "Connected".into()),
        other => other.explain(),
    };
    let works = matches!(state, home::State::Good(_) | home::State::Trying);
    Setup {
        light,
        text,
        button: if works { "Settings…" } else { "Set it up…" },
        act: Act::Settings(Page::Home),
    }
}

/// What the parts above the status bar show. What the user has there stays as it is, and is back
/// after the tour.
#[derive(Default)]
pub enum Shown<T> {
    #[default]
    Own,
    Nothing,
    Example(T),
}

impl<T> Shown<T> {
    pub fn is_own(&self) -> bool {
        matches!(self, Shown::Own)
    }

    pub fn is_example(&self) -> bool {
        matches!(self, Shown::Example(_))
    }
}

// The examples

/// A question about the last output, and an answer with a command in it.
pub fn talk(assistant: Assistant) -> Talk {
    let nobody = Partner {
        assistant,
        program: PathBuf::new(),
        directory: PathBuf::new(),
    };
    let nothing = context::Context::new(Source::Output, "");
    let mut talk = Talk::new(Phase::Busy, nothing, nobody);
    talk.question = "why is port 3000 taken?".into();
    let answer = "A dev server from earlier still holds it: node, with the process id 4121. \
                  This stops it:\n```sh\nkill 4121\n```";
    talk.hear(agent::Event::Began(String::new()));
    talk.hear(agent::Event::Text(answer.into()));
    talk.hear(agent::Event::Done);
    talk
}

/// Something is done already, and more is being typed.
pub fn chat() -> HomeChat {
    let mut chat = HomeChat::default();
    chat.is_open = true;
    chat.draft = "turn off the light in the office".into();
    chat.submit(1);
    chat.hear(
        1,
        home::Event::Done("The light in the office is off.".into()),
    );
    chat.draft = "and in the hall?".into();
    chat
}

pub fn cluster() -> kube::Context {
    kube::Context {
        name: "eu-prod".into(),
        cluster: "eu-prod".into(),
        namespace: Some("shop".into()),
    }
}

pub fn pod_list() -> PodList {
    let cluster = cluster();
    let mut list = PodList::new(pods::Place {
        cluster: cluster.short_name(),
        namespace: cluster.namespace.clone().unwrap_or_default(),
        is_production: cluster.is_production(),
        context: cluster.name,
        ..pods::Place::default()
    });
    list.hear(Ok(pods::read(PODS).unwrap_or_default()));
    list
}

const PODS: &str = "\
NAME                        READY   STATUS             RESTARTS       AGE
checkout-5f6c8b7d9-t4wlj    2/2     Running            1 (3d ago)     9d
redis-0                     1/1     Running            0              41d
web-7d9f8c6b5-x2k4p         0/1     CrashLoopBackOff   12 (2m ago)    1h
worker-6c7b9d4f88-q9zrt     0/1     Pending            0              4m";

pub fn branch() -> git::Summary {
    git::Summary {
        branch: "feature/login".into(),
        behind: 2,
        ahead: 1,
        staged: 1,
        changed: 3,
        untracked: 2,
        ..git::Summary::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verdict::Verdict;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }

    #[test]
    fn goes_there_and_back() {
        let mut way = vec![Stop::Welcome];
        way.extend(std::iter::successors(Stop::Welcome.next(), |s| s.next()));
        assert_eq!(way[1..5], Stop::SIGHTS);
        assert_eq!((way.len(), way[5]), (6, Stop::Last));
        let back: Vec<_> = std::iter::successors(Some(Stop::Last), |s| s.before()).collect();
        way.reverse();
        assert_eq!(back, way);
    }

    #[test]
    fn a_few_keys_are_enough() {
        let act = |stop, code| act_for(stop, code, Mods::default());
        assert_eq!(act(Stop::Welcome, key::RETURN), Some(Act::Next));
        assert_eq!(act(Stop::Home, key::ENTER), Some(Act::Next));
        assert_eq!(act(Stop::Home, key::RIGHT), Some(Act::Next));
        assert_eq!(act(Stop::Home, key::LEFT), Some(Act::Back));
        assert_eq!(act(Stop::Welcome, key::LEFT), None);
        assert_eq!(act(Stop::Git, key::ESCAPE), Some(Act::End));
        // Return is the button there, but nobody wants to be thrown out by an arrow.
        assert_eq!(act(Stop::Last, key::RETURN), Some(Act::End));
        assert_eq!(act(Stop::Last, key::RIGHT), None);
        assert_eq!(act(Stop::Home, key::TAB), None);
        let command = Mods {
            cmd: true,
            ..Mods::default()
        };
        assert_eq!(act_for(Stop::Home, key::RIGHT, command), None);
    }

    #[test]
    fn a_card_points_at_what_it_is_about() {
        let window = NSSize::new(960.0, 560.0);
        let card = NSSize::new(420.0, 230.0);
        let wide = spot(Some(rect(3.0, 348.0, 954.0, 209.0)), card, window);
        assert_eq!(wide.area, rect(270.0, 103.0, 420.0, 230.0));
        assert_eq!(wide.notch, Some(480.0));
        let branch = spot(Some(rect(536.0, 536.0, 212.0, 21.0)), card, window);
        assert_eq!(branch.area.origin, NSPoint::new(432.0, 291.0));
        assert_eq!(branch.notch, Some(642.0));
        // At the edge the card stays inside, and the notch below the straight part of it.
        let corner = spot(Some(rect(930.0, 536.0, 26.0, 21.0)), card, window);
        assert_eq!((corner.area.origin.x, corner.notch), (528.0, Some(924.0)));
        // Without enough room the card covers a bit of it, but all of the card can be read.
        let low = spot(Some(rect(3.0, 200.0, 954.0, 357.0)), card, window);
        assert_eq!(low.area.origin.y, 12.0);
        let middle = spot(None, card, window);
        assert_eq!(middle.area, rect(270.0, 165.0, 420.0, 230.0));
        assert_eq!(middle.notch, None);
    }

    #[test]
    fn moves_from_one_to_the_next() {
        let (a, b) = (rect(0.0, 100.0, 50.0, 20.0), rect(100.0, 0.0, 150.0, 40.0));
        assert_eq!((between(a, b, 0.0), between(a, b, 1.0)), (a, b));
        assert_eq!(between(a, b, 0.5), rect(50.0, 50.0, 100.0, 30.0));
        assert_eq!(
            (ease(-1.0), ease(0.0), ease(1.0), ease(2.0)),
            (0.0, 0.0, 1.0, 1.0)
        );
        assert_eq!(ease(0.5), 0.5);
        assert!(ease(0.1) < 0.1 && ease(0.9) > 0.9);
    }

    #[test]
    fn says_whether_there_is_somebody_to_ask() {
        let state = |answer| ask_state(Some(Assistant::Claude), true, answer);
        let ai = Act::Settings(Page::Ai);
        let good = state(Answer::Known(Default::default()));
        assert_eq!((good.light, good.act), (Light::Good, ai));
        assert_eq!(good.text, "Claude Code: connected");
        let signed_out = state(Answer::NoPlan);
        assert_eq!(
            (signed_out.light, signed_out.act),
            (Light::Almost, Act::SignIn)
        );
        assert_eq!(signed_out.button, "Sign in…");
        let missing = state(Answer::NotInstalled);
        assert_eq!((missing.light, missing.act), (Light::Bad, ai));
        assert!(missing.text.ends_with("or pick Codex in the settings."));
        let other = ask_state(Some(Assistant::Codex), true, Answer::NotInstalled);
        assert!(other.text.starts_with("Codex: not found"));
        assert!(other.text.ends_with("or pick Claude Code in the settings."));
        assert_eq!(state(Answer::NotAsked).light, Light::Off);
        // Whoever looks at the tour again may have switched it off.
        let known = Answer::Known(Default::default());
        assert_eq!(ask_state(None, true, known).light, Light::Off);
        assert_eq!(
            ask_state(Some(Assistant::Claude), false, known).light,
            Light::Off
        );
    }

    #[test]
    fn says_whether_the_home_is_set_up() {
        let new = home_state(&home::State::Empty);
        assert_eq!(
            (new.light, new.text.as_str()),
            (Light::Off, "Not set up yet")
        );
        assert_eq!(new.button, "Set it up…");
        let good = home_state(&home::State::Good(home::Way::Only));
        assert_eq!((good.light, good.text.as_str()), (Light::Good, "Connected"));
        assert_eq!(good.button, "Settings…");
        let bad = home_state(&home::State::Bad(home::Failure::Refused));
        assert_eq!(bad.light, Light::Bad);
        assert_eq!(bad.text, "Home Assistant does not accept the token.");
        for state in [new, good, bad] {
            assert_eq!(state.act, Act::Settings(Page::Home));
        }
    }

    #[test]
    fn the_examples_show_what_there_is() {
        let talk = talk(Assistant::Claude);
        assert_eq!(
            (talk.phase, talk.commands()),
            (Phase::Answered, vec!["kill 4121"])
        );
        let verdict = Verdict::of("kill 4121", None);
        assert!(!verdict.only_reads() && !verdict.text().is_empty());
        assert!(talk.hints().iter().any(|h| h.1 == "go on in Claude Code"));
        assert!(talk.asking.is_none());

        let chat = chat();
        assert!(chat.is_open && chat.asking.is_none() && chat.turns.len() == 1);
        assert_eq!(chat.draft, "and in the hall?");

        let (list, cluster) = (pod_list(), cluster());
        assert_eq!(list.title(), "shop");
        assert_eq!(list.note(), "on eu-prod · 4 pods, 2 are not ready");
        assert_eq!(list.chosen().unwrap().status, "CrashLoopBackOff");
        assert_eq!(cluster.label(), "eu-prod · shop");
        assert!(cluster.is_production() && list.place.is_production);

        let branch = branch();
        assert_eq!(branch.numbers(), "↓2 ↑1 +1 !3 ?2");
        assert!(!branch.is_clean() && branch.conflicts == 0);
    }

    #[test]
    fn promises_only_what_is_switched_on() {
        assert!(ask_promise(true).ends_with("blacks out passwords before it sends anything."));
        assert!(!ask_promise(false).contains("passwords"));
        for blacks_out in [true, false] {
            assert!(ask_promise(blacks_out).starts_with("No key, no extra account."));
        }
    }
}
