//! Where the prompt of a shell is, as far as the text on the screen tells.

use std::collections::VecDeque;

use crate::context::ending;

/// No prompt has more lines than that above the one to type in.
const HIGHEST: usize = 6;
/// So many prompts are enough to compare.
const REMEMBERED: usize = 16;

/// A line at the prompt, and what was above it.
#[derive(Debug)]
struct Seen {
    /// The line that was entered before this one.
    before: Option<String>,
    line: String,
    /// The lines between the two, from the lowest to the highest, but not all of them.
    above: Vec<String>,
}

/// Tells how many lines the prompt of a shell has.
///
/// Its upper lines look like the output above them. But they are there every time, whatever has run
/// before, and nothing is ever closer to the line above.
#[derive(Debug, Default)]
pub struct Prompt {
    seen: VecDeque<Seen>,
}

impl Prompt {
    /// The user presses Return, with `line` at the prompt. `text` goes down to there.
    pub fn entered(&mut self, text: &str, line: &str) {
        let mut seen = self.look(text);
        seen.line = line.trim_end().into();
        if seen.line.is_empty() {
            return;
        }
        if self.seen.len() == REMEMBERED {
            self.seen.pop_front();
        }
        self.seen.push_back(seen);
    }

    /// Where the text ends above a prompt that waits for the next command. `line` is what stands
    /// there before the cursor, and `entered` the line with the last command.
    pub fn above(&self, text: &str, line: &str, entered: &str) -> usize {
        let now = self.look(text);
        let (mut rest, _) = text.rsplit_once('\n').unwrap_or_default();
        let same = line.chars().zip(entered.chars());
        let sign: String = same.take_while(|(a, b)| a == b).map(|c| c.0).collect();
        for _ in 0..self.height(&now, &sign).min(now.above.len()) {
            rest = rest.rsplit_once('\n').unwrap_or_default().0;
        }
        rest.len()
    }

    fn look(&self, text: &str) -> Seen {
        let mut lines = text.rsplit('\n').map(str::trim_end);
        let line = lines.next().unwrap_or_default().to_string();
        let before = self.seen.back().map(|s| s.line.clone());
        let is_before = |l: &&str| before.as_ref().is_some_and(|b| l.ends_with(ending(b)));
        let above = lines.take_while(|l| !is_before(l)).take(HIGHEST);
        Seen {
            line,
            above: above.map(String::from).collect(),
            before,
        }
    }

    /// How many lines the prompt that begins with `sign` has above that, or 0 if that is not certain.
    fn height(&self, now: &Seen, sign: &str) -> usize {
        if sign.trim().is_empty() {
            return 0;
        }
        let is_same = |s: &&Seen| s.line.starts_with(sign) || s.line == sign.trim_end();
        let all: Vec<&Seen> = self.seen.iter().filter(is_same).chain([now]).collect();
        let program = |s: &Seen| match &s.before {
            Some(line) => {
                let command = line.strip_prefix(sign.trim_end())?;
                Some(command.split_whitespace().next().unwrap_or_default().into())
            }
            None => Some(String::new()),
        };
        // The same program may have ended with the same words.
        let is_proof = |a: &Seen, b: &Seen| match (program(a), program(b)) {
            (Some(a), Some(b)) => a != b || a.is_empty(),
            _ => false,
        };
        let equal = |a: &Seen, b: &Seen| {
            let lines = a.above.iter().zip(&b.above);
            lines.take_while(|(a, b)| a == b).count()
        };
        let pairs = all.iter().enumerate();
        let pairs = pairs.flat_map(|(i, a)| all[..i].iter().map(move |b| (*a, *b)));
        let proven = pairs.filter(|(a, b)| is_proof(a, b));
        let highest = proven.map(|(a, b)| equal(a, b)).max().unwrap_or(0);
        let closest = all.iter().map(|s| s.above.len()).min().unwrap_or(0);
        highest.min(closest)
    }
}

/// Whether this is the status line of tmux or screen, with a window in front such as `0:bash*` or
/// `0*$ bash`.
pub fn lists_windows(line: &str) -> bool {
    line.split_whitespace().any(|word| {
        let name = word.trim_start_matches(|c: char| c.is_ascii_digit());
        if name.len() == word.len() {
            return false;
        }
        if let Some(name) = name.strip_prefix(':') {
            let flags = name
                .trim_end_matches(['*', '-', '#', '!', '~', 'M', 'Z'])
                .len();
            let is_name = name.starts_with(|c: char| c.is_alphabetic() || "-_".contains(c));
            return is_name && name[flags..].contains('*');
        }
        let flags = name.strip_prefix('*').and_then(|f| f.strip_prefix('$'));
        flags.is_some_and(|f| f.chars().all(|c| "!@&ZL()-".contains(c)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shell with the same prompt every time. Returns what would count as the output of the last
    /// command.
    fn shell(greeting: &str, runs: &[(&str, &str, &str)]) -> String {
        let (mut prompt, mut text, mut entered) =
            (Prompt::default(), greeting.to_string(), String::new());
        for (sign, command, output) in runs {
            text += sign;
            let line = sign.rsplit('\n').next().unwrap();
            if command.is_empty() {
                let above = prompt.above(&text, line, &entered);
                let start = text[..above].rfind(&entered).unwrap();
                return text[start..above].into();
            }
            text += command;
            entered = format!("{line}{command}").trim_end().into();
            prompt.entered(&text, &entered);
            text += "\n";
            text += output;
        }
        unreachable!("the last command is empty");
    }

    #[test]
    fn a_prompt_with_several_lines_is_no_output() {
        const SIGN: &str = "\n~/dev on main\n> ";
        let once = shell("", &[(SIGN, "seq 1 3", "1\n2\n3\n"), (SIGN, "", "")]);
        assert_eq!(once, "> seq 1 3\n1\n2\n3");
        // The same program again, and after a greeting.
        let tests = (SIGN, "cargo test", "ok\n\n");
        let greeting = "Welcome\nto\nthis\nMac\n";
        let text = shell(
            greeting,
            &[(SIGN, "ls", "a\n"), tests, tests, (SIGN, "", "")],
        );
        assert_eq!(text, "> cargo test\nok\n");
        // Another folder, once it is clear how high the prompt is.
        let there = "\n~/other\n> ";
        let text = shell(
            greeting,
            &[
                (SIGN, "ls", "a\n"),
                (SIGN, "cd ../other", ""),
                (there, "", ""),
            ],
        );
        assert_eq!(text, "> cd ../other");
        // Something is typed already.
        let typed = "\n~/dev on main\n> git st";
        let text = shell("", &[(SIGN, "seq 1 3", "1\n2\n3\n"), (typed, "", "")]);
        assert_eq!(text, "> seq 1 3\n1\n2\n3");
    }

    #[test]
    fn output_is_never_taken_for_a_prompt() {
        let (sign, greeting) = ("> ", "Last login: today\nWelcome\n");
        let tests = (sign, "cargo test", "ok\n\n");
        for start in ["", greeting] {
            let text = shell(start, &[tests, tests, tests, (sign, "", "")]);
            assert_eq!(text, "> cargo test\nok\n");
            // Different programs that say the same, after one that said nothing.
            let quiet = (sign, "cd dev", "");
            let text = shell(
                start,
                &[
                    quiet,
                    (sign, "make", "done\n"),
                    (sign, "./build", "done\n"),
                    (sign, "", ""),
                ],
            );
            assert_eq!(text, "> ./build\ndone");
            let empty = (sign, " ", "");
            let text = shell(start, &[empty, empty, tests, (sign, "", "")]);
            assert_eq!(text, "> cargo test\nok\n");
        }
        // The prompt is another one than before, so nobody knows how high it is.
        let text = shell(
            greeting,
            &[("\nweb1\n# ", "date", "now\n"), ("\nhere\n> ", "", "")],
        );
        assert_eq!(text, "# date\nnow\n\nhere");
    }

    #[test]
    fn tmux_and_screen_list_their_windows() {
        for line in [
            "[0] 0:bash*                                  \"web1\" 12:30 01-Jan-27",
            "[main] 0:vim- 1:bash*Z 2:top                 \"web1\" 12:30 01-Jan-27",
            " 1:-zsh*  2:logs!",
            "[ web1 ][  0-$ logs  1*$ bash  2$ top  ][ 01/01 12:30 ]",
        ] {
            assert!(lists_windows(line), "{line}");
        }
        for line in [
            "",
            // vim
            "\"notes.txt\" 12L, 340B                        1,1           All",
            "-- INSERT --                                12,3-5        Top",
            ":%s/0:a*/b/g",
            "int *p; // 3 * 4",
            "34:/*",
            // less
            ":",
            "notes.txt lines 1-23/340 12%",
            "(END)",
            "12:30:01 error: * is not allowed",
            // top and htop
            "top - 12:30:56 up 10 days,  1:23,  2 users,  load average: 0.08, 0.03",
            "Processes: 540 total, 2 running, 538 sleeping, 2601 threads",
            "    0[|||||      12.5%]   Tasks: 45, 120 thr; 1 running",
            "F1Help  F2Setup F3SearchF4FilterF5Tree  F6SortByF7Nice -F8Nice +F9Kill  F10Quit",
            "   1234 root      20   0  168140  11440   8308 S   0.0   0:02.15 systemd",
        ] {
            assert!(!lists_windows(line), "{line}");
        }
    }
}
