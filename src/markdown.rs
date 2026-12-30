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
        } else if let Some(language) = line.strip_prefix("```") {
            let indent = raw.len() - raw.trim_start().len();
            let mut code = Vec::new();
            let mut is_complete = false;
            for line in lines.by_ref() {
                if line.trim() == "```" {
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
            '`' => between(rest, "`", "`").map(|(text, after)| {
                let span = Span {
                    text: text.into(),
                    code: true,
                    ..plain.clone()
                };
                (span, after)
            }),
            '[' => between(rest, "[", "](").and_then(|(text, after)| {
                let (address, after) = after.split_once(')')?;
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

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<(&'a str, &'a str)> {
    text.strip_prefix(start)?.split_once(end)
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
}
