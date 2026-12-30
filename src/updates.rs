//! Finds out whether there is a newer Crust, and what is new in it.
//!
//! GitHub is asked for two things: the address of the latest release, and the changelog. The
//! changelog alone would not do, because it is there before the download is built. curl does the
//! asking, since the network library of macOS would stay in memory for the rest of the day.

use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use crate::install::Installed;

/// Leads to the newest release, also for the browser.
pub const LATEST: &str = "https://github.com/orangecoding/crust/releases/latest";
const CHANGELOG: &str = "https://raw.githubusercontent.com/orangecoding/crust/master/CHANGELOG.md";

type Version = [u32; 3];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub version: String,
    /// The part of the changelog the user does not have yet, in Markdown.
    pub news: String,
    /// The installed app, if Crust can put the new version there by itself.
    pub place: Option<Installed>,
}

/// GitHub did not answer, or not in a way that makes sense.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unknown;

/// Asks for a version newer than `current`.
pub fn look(current: &str) -> Result<Option<Update>, Unknown> {
    let page = curl(&["-I", "-o", "/dev/null", "-w", "%{url_effective}", LATEST]).ok_or(Unknown)?;
    let latest = released(&page).ok_or(Unknown)?;
    let current = version(current).ok_or(Unknown)?;
    if latest <= current {
        return Ok(None);
    }
    // The version alone is worth telling, too.
    let changelog = curl(&[CHANGELOG]).unwrap_or_default();
    Ok(Some(Update {
        version: latest.map(|n| n.to_string()).join("."),
        news: news(&changelog, current, latest),
        place: Installed::find(),
    }))
}

fn curl(arguments: &[&str]) -> Option<String> {
    let out = Command::new("/usr/bin/curl")
        .args(["-fsSL", "--max-time", "20", "--max-filesize", "1000000"])
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .args(arguments)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    out.status.success().then_some(text)
}

/// Reads the address the latest release leads to, such as `…/releases/tag/v1.3.0`.
fn released(address: &str) -> Option<Version> {
    version(address.trim().rsplit_once("/releases/tag/v")?.1)
}

fn version(text: &str) -> Option<Version> {
    let mut parts = text.split('.').map(|n| n.parse().ok());
    let version = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(version)
}

/// The sections of all versions after `current`, up to the one that can be downloaded.
fn news(changelog: &str, current: Version, latest: Version) -> String {
    let mut wanted = false;
    let mut news = String::new();
    for line in changelog.lines() {
        if let Some(title) = line.strip_prefix("## ") {
            let of = title.split_whitespace().next().and_then(version);
            wanted = of.is_some_and(|v| v > current && v <= latest);
        }
        if wanted {
            news.push_str(line);
            news.push('\n');
        }
    }
    news
}

/// Decides when it is time to look.
#[derive(Default)]
pub struct Watch {
    looking: bool,
    next: Option<SystemTime>,
}

/// Four times a day.
const REFRESH: Duration = Duration::from_secs(6 * 3600);
/// After a failure, usually because there is no network.
const RETRY: Duration = Duration::from_secs(3600);

impl Watch {
    /// Returns true if it is time. Then somebody has to call `answered` later. Goes by the clock
    /// on the wall, because the other one stands still while the Mac is asleep.
    pub fn is_due(&mut self, now: SystemTime) -> bool {
        // Further away than that, somebody has set the clock back.
        let waits = |next: SystemTime| next.duration_since(now).is_ok_and(|d| d <= REFRESH);
        if self.looking || self.next.is_some_and(|next| next > now && waits(next)) {
            return false;
        }
        self.looking = true;
        true
    }

    pub fn answered(&mut self, now: SystemTime, success: bool) {
        self.looking = false;
        self.next = Some(now + if success { REFRESH } else { RETRY });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::{Block, blocks};

    #[test]
    fn reads_versions() {
        let address = "https://github.com/orangecoding/crust/releases/tag/v1.12.0";
        assert_eq!(released(address), Some([1, 12, 0]));
        assert!(version("1.12.0") > version("1.9.3"));
        assert!(version(env!("CARGO_PKG_VERSION")).is_some());
        for wrong in ["", "1.2", "1.2.3.4", "1.2.3-beta", "v1.2.3"] {
            assert_eq!(version(wrong), None, "{wrong}");
        }
        assert_eq!(
            released("https://github.com/orangecoding/crust/releases"),
            None
        );
    }

    const LOG: &str = "# Changelog\n\nIntro.\n\n## 1.5.0 (soon)\n\n- not built\n\n## 1.4.0 (2026-12-28)\n\n### New\n\n- tabs\n\n## 1.3.0 (2026-12-28)\n\n- colors\n\n## 1.2.0\n\n- first\n";

    #[test]
    fn tells_what_the_user_does_not_have_yet() {
        let news = |from, to| news(LOG, from, to);
        assert_eq!(
            news([1, 3, 0], [1, 4, 0]),
            "## 1.4.0 (2026-12-28)\n\n### New\n\n- tabs\n\n"
        );
        let both = news([1, 2, 0], [1, 4, 0]);
        assert!(both.contains("- tabs") && both.contains("- colors"));
        assert!(!both.contains("not built") && !both.contains("first"));
        assert_eq!(news([1, 5, 0], [1, 6, 0]), "");
    }

    #[test]
    fn our_own_changelog_can_be_read() {
        let news = news(include_str!("../CHANGELOG.md"), [1, 2, 0], [1, 3, 0]);
        let blocks = blocks(&news);
        assert_eq!(blocks[0].0, Block::Heading(2));
        assert!(blocks.iter().filter(|b| b.0 == Block::Item).count() >= 4);
        let code = blocks.iter().flat_map(|b| &b.1).find(|s| s.code);
        assert_eq!(code.unwrap().text, "vi");
    }

    #[test]
    fn looks_four_times_a_day() {
        let start = SystemTime::now();
        let after = |hours: u64| start + Duration::from_secs(hours * 3600);
        let mut watch = Watch::default();
        assert!(watch.is_due(start));
        assert!(!watch.is_due(after(9)), "still looking");
        watch.answered(start, true);
        assert!(!watch.is_due(after(5)));
        assert!(watch.is_due(after(6)));
        watch.answered(after(6), false);
        assert!(!watch.is_due(after(6)));
        assert!(watch.is_due(after(7)), "tries again soon");
        watch.answered(after(7), true);
        assert!(
            watch.is_due(start - Duration::from_secs(3600)),
            "clock set back"
        );
    }

    /// Needs a network, so it only runs on request: `cargo test --lib -- --ignored`.
    #[test]
    #[ignore]
    fn asks_github() {
        let update = look("1.2.0").unwrap().expect("there is a newer one");
        assert!(update.news.contains("## 1.3.0"), "{update:?}");
        assert_eq!(look("999.0.0"), Ok(None));
    }
}
