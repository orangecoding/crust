//! Reads simple Markdown: the changelog, and what an assistant answers.

/// A piece of text in one style.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub code: bool,
    pub link: Option<String>,
    /// Of a block of code, as it is written behind the fence.
    pub language: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    /// With its level, 1 for the largest.
    Heading(usize),
    Item,
    Text,
    /// A single line for a shell, ready to run.
    Command,
    /// All other code, with its line breaks.
    Code,
}

/// Reads as much Markdown as a changelog and a short answer need. The answer may still be on its way.
pub fn blocks(markdown: &str) -> Vec<(Block, Vec<Span>)> {
    let mut blocks: Vec<(Block, String)> = Vec::new();
    let mut languages = Vec::new();
    let mut goes_on = false;
    let mut lines = markdown.lines();
    while let Some(raw) = lines.next() {
        let line = raw.trim();
        let level = line.chars().take_while(|c| *c == '#').count();
        let item = line.strip_prefix("- ").or_else(|| line.strip_prefix("* "));
        if line.is_empty() {
            goes_on = false;
        } else if let Some((marker, ticks, language)) = fence(line) {
            let indent = raw.len() - raw.trim_start().len() + marker.len();
            // The box stands for an item itself, but the number of a step says something.
            if is_step(marker) {
                blocks.push((Block::Text, marker.trim().into()));
            }
            let mut code = Vec::new();
            let mut is_complete = false;
            for line in lines.by_ref() {
                // Fewer are a part of it, as in the text of another Markdown file.
                if line.trim().len() >= ticks && line.trim().chars().all(|c| c == '`') {
                    is_complete = true;
                    break;
                }
                let spaces = line.len() - line.trim_start().len();
                code.push(line.get(indent.min(spaces)..).unwrap_or(line));
            }
            let command = (is_complete && is_shell(language)).then_some(&code);
            blocks.push(match command.and_then(|c| command_in(c)) {
                Some(command) => (Block::Command, command),
                None => (Block::Code, code.join("\n")),
            });
            languages.push(language.trim().to_string());
            goes_on = false;
        } else if level > 0 && line[level..].starts_with(' ') {
            blocks.push((Block::Heading(level), line[level..].trim().into()));
            goes_on = false;
        } else if let Some(item) = item {
            blocks.push((Block::Item, item.trim().into()));
            goes_on = true;
        } else if let Some((_, text)) = blocks.last_mut().filter(|_| goes_on && !is_step(line)) {
            text.push(' ');
            text.push_str(line);
        } else {
            blocks.push((Block::Text, line.into()));
            goes_on = true;
        }
    }
    let mut languages = languages.into_iter();
    let read = |(block, text): (Block, String)| match block {
        Block::Command | Block::Code => {
            let code = Span {
                text,
                code: true,
                language: languages.next().filter(|l| !l.is_empty()),
                ..Span::default()
            };
            (block, vec![code])
        }
        _ => (block, spans(&text)),
    };
    blocks.into_iter().map(read).collect()
}

/// The beginning of a block of code: what makes it a part of a list, how many backticks there are,
/// and the language.
fn fence(line: &str) -> Option<(&str, usize, &str)> {
    let rest = match is_step(line) {
        true => line.split_once(' ')?.1,
        false => line
            .strip_prefix(['-', '*'])
            .filter(|r| r.starts_with(' '))
            .unwrap_or(line),
    };
    let rest = rest.trim_start();
    let language = rest.trim_start_matches('`');
    let ticks = rest.len() - language.len();
    // With more of them on the same line it is a piece of code in a sentence.
    let begins = ticks >= 3 && !language.contains('`');
    begins.then_some((&line[..line.len() - rest.len()], ticks, language))
}

/// Text that is not Markdown.
pub fn plain(text: &str) -> (Block, Vec<Span>) {
    let span = Span {
        text: text.into(),
        ..Span::default()
    };
    (Block::Text, vec![span])
}

fn is_shell(language: &str) -> bool {
    let names = [
        "sh",
        "bash",
        "zsh",
        "shell",
        "fish",
        "console",
        "shell-session",
    ];
    names.contains(&language.trim())
}

/// One of several steps with numbers.
fn is_step(line: &str) -> bool {
    let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
    rest.len() < line.len() && rest.starts_with(". ")
}

/// The only line, if there is nothing in it that would not be seen or do something by itself.
fn command_in(code: &[&str]) -> Option<String> {
    let mut lines = code.iter().map(|l| l.trim()).filter(|l| !l.is_empty());
    let line = lines.next().filter(|_| lines.next().is_none())?;
    let line = line.strip_prefix("$ ").unwrap_or(line);
    let is_hidden = |c: char| {
        c.is_control()
            || matches!(
                c,
                '\u{ad}' | '\u{61c}' | '\u{feff}' | '\u{2028}'..='\u{202e}'
            )
            // These look like a space, or like nothing at all, and a shell takes them for letters.
            || matches!(c, '\u{a0}' | '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}')
            || matches!(c, '\u{180e}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}')
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{206f}' | '\u{e0000}'..)
    };
    (!line.ends_with('\\') && !line.contains(is_hidden)).then(|| line.into())
}

fn spans(text: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut plain = Span::default();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let special = match c {
            '`' => code(rest).map(|(text, after)| {
                let span = Span {
                    text: text.into(),
                    code: true,
                    ..plain.clone()
                };
                (span, after)
            }),
            '[' => brackets(rest).and_then(|(text, after)| {
                let (address, after) = after.strip_prefix('(')?.split_once(')')?;
                // Everything else stays text, wherever it would lead.
                let link = address.starts_with("https://").then(|| address.into());
                let span = Span {
                    text: text.into(),
                    link,
                    ..plain.clone()
                };
                Some((span, after))
            }),
            _ => None,
        };
        if let Some((span, after)) = special {
            if !plain.text.is_empty() {
                spans.push(plain.clone());
                plain.text.clear();
            }
            spans.push(span);
            rest = after;
        } else if let Some(after) = rest
            .strip_prefix("**")
            .filter(|after| plain.bold || after.contains("**"))
        {
            if !plain.text.is_empty() {
                spans.push(plain.clone());
                plain.text.clear();
            }
            plain.bold = !plain.bold;
            rest = after;
        } else if c == '`' {
            // All of them, since a few of them could look like the beginning of another piece.
            let after = rest.trim_start_matches('`');
            plain.text.push_str(&rest[..rest.len() - after.len()]);
            rest = after;
        } else {
            plain.text.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    if !plain.text.is_empty() {
        spans.push(plain);
    }
    spans
}

/// What is between backticks, and the rest. As many of them end it as there are at the beginning, so
/// that other ones can be in it.
fn code(text: &str) -> Option<(&str, &str)> {
    let inside = text.trim_start_matches('`');
    let ticks = text.len() - inside.len();
    let mut at = 0;
    while let Some(next) = inside[at..].find('`') {
        let start = at + next;
        let after = inside[start..].trim_start_matches('`');
        at = inside.len() - after.len();
        if at - start == ticks {
            let code = &inside[..start];
            // A space on both sides keeps them apart from backticks in the code.
            let bare = code.strip_prefix(' ').and_then(|c| c.strip_suffix(' '));
            return Some((bare.filter(|c| !c.trim().is_empty()).unwrap_or(code), after));
        }
    }
    None
}

/// What is in brackets, and the rest. There can be other brackets in it.
fn brackets(text: &str) -> Option<(&str, &str)> {
    let mut depth = 0;
    for (i, c) in text.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Some((&text[1..i], &text[i + 1..])).filter(|(inside, _)| !inside.is_empty());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_markdown() {
        let span = |text: &str| Span {
            text: text.into(),
            ..Span::default()
        };
        let read = blocks(
            "## New\nfirst\nsecond\n\n- an **item\n  with** `a*b`\n- [x](https://a.de/b) [y](file:///z)\n#1 is no title",
        );
        let kinds: Vec<Block> = read.iter().map(|b| b.0).collect();
        use Block::*;
        assert_eq!(kinds, [Heading(2), Text, Item, Item]);
        assert_eq!(read[1].1, [span("first second")]);
        let bold = Span {
            bold: true,
            ..span("item with")
        };
        let code = Span {
            code: true,
            ..span("a*b")
        };
        assert_eq!(read[2].1, [span("an "), bold, span(" "), code]);
        let link = Span {
            link: Some("https://a.de/b".into()),
            ..span("x")
        };
        let rest = [link, span(" "), span("y"), span(" #1 is no title")];
        assert_eq!(read[3].1, rest);
        for odd in ["a ** b", "`", "[x]", "[x](y", "2 * 3"] {
            assert_eq!(spans(odd), [span(odd)], "{odd}");
        }
    }

    #[test]
    fn code_knows_its_language() {
        let answer = blocks("```sh\nls\n```\nand\n```\na\n```\n```rust \nfn a() {}");
        let languages = answer.iter().map(|(_, s)| s[0].language.as_deref());
        let wanted = [Some("sh"), None, None, Some("rust")];
        assert_eq!(languages.collect::<Vec<_>>(), wanted);
    }

    #[test]
    fn finds_commands_and_code() {
        let read = |text: &str| {
            let flat = |(block, spans): (Block, Vec<Span>)| (block, spans[0].text.clone());
            blocks(text).into_iter().map(flat).collect::<Vec<_>>()
        };
        use Block::*;
        let answer = "Look:\n```sh\n$ ls -l\n```\n1. one\n2. two\n\n- so\n  ```rust\n  fn a() {\n      b();\n  }\n  ```\nEnd";
        let wanted = [
            (Text, "Look:"),
            (Command, "ls -l"),
            (Text, "1. one"),
            (Text, "2. two"),
            (Item, "so"),
            (Code, "fn a() {\n    b();\n}"),
            (Text, "End"),
        ];
        assert_eq!(read(answer), wanted.map(|(b, t)| (b, t.to_string())));
        for other in [
            "```sh\nls\nrm a\n```",
            "```sh\nls \\\n```",
            "```\nls\n```",
            "```sh\nls",
            "```sh\nls \u{202e}a\n```",
            "```sh\nls\u{7}\n```",
            "```sh\n```",
        ] {
            assert_eq!(read(other)[0].0, Code, "{other}");
        }
    }

    /// Every block with its text.
    fn read(text: &str) -> Vec<(Block, String)> {
        let flat = |spans: Vec<Span>| spans.into_iter().map(|s| s.text).collect();
        let all = blocks(text).into_iter();
        all.map(|(block, spans)| (block, flat(spans))).collect()
    }

    #[test]
    fn code_ends_where_it_should() {
        use Block::*;
        let check = |text: &str, wanted: &[(Block, &str)]| {
            let wanted: Vec<_> = wanted.iter().map(|(b, t)| (*b, t.to_string())).collect();
            assert_eq!(read(text), wanted, "{text}");
        };
        check(
            "Put this in:\n````md\n# Use\n```sh\nmake\n```\n````\nThen:\n```sh\ngit add a\n```\nDone",
            &[
                (Text, "Put this in:"),
                (Code, "# Use\n```sh\nmake\n```"),
                (Text, "Then:"),
                (Command, "git add a"),
                (Text, "Done"),
            ],
        );
        check("```sh\nls\n`````\nmore", &[(Command, "ls"), (Text, "more")]);
        check("```\na\n``` b\n```", &[(Code, "a\n``` b")]);
        check(
            "- ```sh\n  ls\n  ```\n* ```rust\n  fn a() {\n      b();\n  }\n  ```\nEnd",
            &[
                (Command, "ls"),
                (Code, "fn a() {\n    b();\n}"),
                (Text, "End"),
            ],
        );
        check(
            "1. ```sh\n   ls\n   ```\n12. Then:\n    ```sh\n    make\n    ```\nEnd",
            &[
                (Text, "1."),
                (Command, "ls"),
                (Text, "12. Then:"),
                (Command, "make"),
                (Text, "End"),
            ],
        );
        check(
            "```ls``` shows it\nand more",
            &[(Text, "ls shows it and more")],
        );
    }

    #[test]
    fn code_in_a_sentence() {
        let check = |text: &str, wanted: &[(&str, bool)]| {
            let read = spans(text);
            let read: Vec<_> = read.iter().map(|s| (s.text.as_str(), s.code)).collect();
            assert_eq!(read, wanted, "{text}");
        };
        check("``a `b` c`` d", &[("a `b` c", true), (" d", false)]);
        check(
            "`` `a` `` and ` `",
            &[("`a`", true), (" and ", false), (" ", true)],
        );
        check(
            "an empty `` here, and `a`",
            &[("an empty `` here, and ", false), ("a", true)],
        );
        check("``a` b", &[("``a` b", false)]);
        check("a ```", &[("a ```", false)]);
        check("[](https://a.de)", &[("[](https://a.de)", false)]);
    }

    #[test]
    fn a_link_begins_at_its_own_bracket() {
        let check = |text: &str, wanted: &[(&str, bool)]| {
            let read = spans(text);
            let read: Vec<_> = read
                .iter()
                .map(|s| (s.text.as_str(), s.link.is_some()))
                .collect();
            assert_eq!(read, wanted, "{text}");
        };
        check(
            "Answer [y/N], see [docs](https://a.de)",
            &[("Answer [y/N], see ", false), ("docs", true)],
        );
        check(
            "[a[0]](https://a.de) [1]",
            &[("a[0]", true), (" [1]", false)],
        );
        check(
            "a[0 [docs](https://a.de)",
            &[("a[0 ", false), ("docs", true)],
        );
    }

    #[test]
    fn nothing_in_a_command_is_invisible() {
        for c in
            "\u{a0}\u{34f}\u{115f}\u{1160}\u{17b4}\u{17b5}\u{180e}\u{2800}\u{3164}\u{ffa0}".chars()
        {
            let answer = format!("```sh\nrm a{c}b\n```");
            assert_eq!(read(&answer)[0].0, Block::Code, "{:x}", c as u32);
        }
        // In the names of screenshots, a wide space, and behind an emoji.
        for c in ['\u{202f}', '\u{3000}', '\u{fe0f}'] {
            let answer = format!("```sh\nrm 'a{c}b'\n```");
            assert_eq!(read(&answer)[0].0, Block::Command, "{:x}", c as u32);
        }
    }
}
