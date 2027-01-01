//! Colors for code in nano.
//!
//! The nano of macOS is really Pico, which knows no colors. Its title names the file, and the rest
//! is on the screen, so that is all this needs. It works over SSH for the same reason.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Term, TermMode};

use crate::theme::{Rgb, Theme};

/// Title and an empty line above the text.
pub const ABOVE: usize = 2;
/// Messages and two lines of keys below it.
pub const BELOW: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Keyword,
    Text,
    Number,
    Comment,
    /// What a command runs.
    Program,
}

impl Kind {
    pub fn color(self, theme: &Theme) -> Rgb {
        match self {
            Kind::Keyword => theme.ansi[5],
            Kind::Text => theme.ansi[2],
            Kind::Number => theme.ansi[3],
            Kind::Program => theme.ansi[4],
            // Not the bright black, which some themes make almost as dark as the background.
            Kind::Comment => theme.dim(theme.fg),
        }
    }
}

type Row = Vec<char>;
/// Of a line, one for each character.
pub type Kinds = Vec<Option<Kind>>;

/// The code on a screen of nano.
pub struct Page(Vec<Kinds>);

impl Page {
    /// Returns `None` if this is not nano, or not a language known here.
    pub fn new<T>(term: &Term<T>) -> Option<Page> {
        let title = nano_title(term)?;
        let text = ABOVE..term.screen_lines() - BELOW;
        let text: Vec<Row> = text.map(|i| row(term, i)).collect();
        let language = by_name(file_name(&title)?).or_else(|| by_first_line(&text[0]))?;
        Some(Page(language.color(&text)))
    }

    pub fn kind(&self, row: usize, column: usize) -> Option<Kind> {
        *self.0.get(row.checked_sub(ABOVE)?)?.get(column)?
    }
}

fn row<T>(term: &Term<T>, i: usize) -> Row {
    let row = &term.grid()[Line(i as i32)];
    (0..term.columns()).map(|c| row[Column(c)].c).collect()
}

/// The first line of nano, as long as it shows a text.
pub fn nano_title<T>(term: &Term<T>) -> Option<String> {
    let rows = term.screen_lines();
    if !term.mode().contains(TermMode::ALT_SCREEN) || rows <= ABOVE + BELOW {
        return None;
    }
    let first = &term.grid()[Line(0)][Column(0)];
    let title = String::from_iter(row(term, 0));
    // The help keeps the title of the file.
    let elsewhere = || {
        title.contains("BROWSER  ") || String::from_iter(row(term, rows - 1)).contains("Exit Help")
    };
    let nano = first.flags.contains(Flags::INVERSE) && title.contains("UW PICO") && !elsewhere();
    nano.then_some(title)
}

/// The file in the title of Pico, which can be shortened at the front.
fn file_name(title: &str) -> Option<&str> {
    let name = title.split_once("File: ")?.1.trim_end();
    let name = name.strip_suffix("Modified").unwrap_or(name).trim_end();
    (!name.is_empty()).then_some(name)
}

/// What is still open at the end of a line.
#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Code,
    Comment,
    /// A string over several lines and what ends it.
    Text(&'static str),
}

/// How a language is written, as far as colors are concerned.
struct Language {
    /// Endings and whole names of files, in lower case and separated by spaces like all lists here.
    files: &'static str,
    /// Programs after a `#!`.
    programs: &'static str,
    line_comments: &'static str,
    block_comment: Option<(&'static str, &'static str)>,
    quotes: &'static str,
    /// Quotes of strings that go on over several lines.
    long_quotes: &'static str,
    /// Stands after a name at the start of a line, such as the colon in YAML.
    key: Option<char>,
    /// Whether a name can contain a minus sign.
    dashes: bool,
    any_case: bool,
    keywords: &'static str,
}

const C: Language = Language {
    files: "c h cc cpp cxx hh hpp hxx m mm ino metal",
    programs: "",
    line_comments: "//",
    block_comment: Some(("/*", "*/")),
    quotes: "\"'",
    long_quotes: "",
    key: None,
    dashes: false,
    any_case: false,
    keywords: "#define #elif #else #endif #error #if #ifdef #ifndef #import #include #pragma #undef \
        @class @end @implementation @interface @property @protocol @selector \
        alignas alignof auto bool break case catch char class concept const const_cast constexpr \
        continue decltype default delete do double dynamic_cast else enum explicit extern false \
        final float for friend goto if inline int long mutable namespace new noexcept nullptr \
        operator override private protected public register reinterpret_cast requires return short \
        signed sizeof static static_assert static_cast struct switch template this thread_local \
        throw true try typedef typename union unsigned using virtual void volatile wchar_t while \
        NULL YES NO nil self super id",
};

const SHELL: Language = Language {
    files: "sh bash zsh ksh bashrc bash_profile bash_aliases zshrc zshenv zprofile profile command",
    programs: "sh bash zsh ksh dash",
    line_comments: "#",
    block_comment: None,
    dashes: true,
    keywords: "alias break case cd continue do done echo elif else esac eval exec exit export false \
        fi for function if in local printf read readonly return select set shift source then trap \
        true unset until while",
    ..C
};

const CONFIG: Language = Language {
    files: "ini cfg conf cnf config env properties gitconfig gitignore editorconfig npmrc service \
        hosts ssh_config sshd_config",
    programs: "",
    line_comments: "# ;",
    block_comment: None,
    key: Some('='),
    dashes: true,
    any_case: true,
    keywords: "true false yes no on off",
    ..C
};

const LANGUAGES: &[Language] = &[
    C,
    SHELL,
    CONFIG,
    Language {
        files: "rs",
        keywords: "as async await break const continue crate dyn else enum extern false fn for if \
            impl in let loop match mod move mut pub ref return self Self static struct super trait \
            true type union unsafe use where while \
            bool char f32 f64 i8 i16 i32 i64 i128 isize str u8 u16 u32 u64 u128 usize",
        ..C
    },
    Language {
        files: "go",
        long_quotes: "`",
        keywords: "break case chan const continue default defer else fallthrough for func go goto if \
            import interface map package range return select struct switch type var \
            any bool byte error false float32 float64 int int8 int16 int32 int64 iota nil rune \
            string true uint uint8 uint16 uint32 uint64 uintptr",
        ..C
    },
    Language {
        files: "js jsx mjs cjs ts tsx mts cts",
        programs: "node deno bun",
        long_quotes: "`",
        keywords: "abstract any as async await boolean break case catch class const continue debugger \
            declare default delete do else enum export extends false finally for from function get if \
            implements import in infer instanceof interface keyof let namespace never new null \
            number of private protected public readonly return satisfies set static string super \
            switch symbol this throw true try type typeof undefined unknown var void while with yield",
        ..C
    },
    Language {
        files: "java kt kts cs gradle groovy scala",
        long_quotes: "\"\"\"",
        keywords: "abstract as assert async await base bool boolean break by byte case catch char class \
            companion const continue data decimal def default delegate do double else enum event \
            extends false final finally fixed float for foreach fun get goto if implements import in \
            init inline instanceof int interface internal is lateinit lock long namespace native new \
            null object open operator out override package params private protected public readonly \
            record ref return sealed set short sizeof static string struct super suspend switch \
            synchronized this throw throws trait transient true try typealias typeof using val var \
            virtual void volatile when where while with yield",
        ..C
    },
    Language {
        files: "swift",
        programs: "swift",
        long_quotes: "\"\"\"",
        quotes: "\"",
        keywords: "#available #else #endif #if @escaping @main @objc \
            actor any as associatedtype async await break case catch class continue default defer \
            deinit do else enum extension fallthrough false fileprivate final for func get guard if \
            import in indirect init inout internal is lazy let mutating nil open operator override \
            private protocol public repeat rethrows return self Self set some static struct subscript \
            super switch throw throws true try typealias unowned var weak where while",
        ..C
    },
    Language {
        files: "php phtml",
        programs: "php",
        line_comments: "// #",
        any_case: true,
        keywords: "abstract and array as break case catch class clone const continue declare default do \
            echo else elseif empty enum extends false final finally fn for foreach function global if \
            implements include include_once instanceof interface isset match namespace new null or \
            print private protected public readonly require require_once return static switch this \
            throw trait true try unset use var while xor yield",
        ..C
    },
    Language {
        files: "css scss less",
        line_comments: "",
        dashes: true,
        keywords: "@charset @container @font-face @import @include @keyframes @layer @media @mixin \
            @property @supports @use !important",
        ..C
    },
    Language {
        files: "py pyi pyw",
        programs: "python python2 python3",
        line_comments: "#",
        block_comment: None,
        long_quotes: "\"\"\" '''",
        keywords: "and as assert async await break case class continue def del elif else except False \
            finally for from global if import in is lambda match None nonlocal not or pass raise \
            return self True try while with yield",
        ..C
    },
    Language {
        files: "rb rake gemspec podspec gemfile rakefile podfile fastfile brewfile",
        programs: "ruby",
        line_comments: "#",
        block_comment: Some(("=begin", "=end")),
        keywords: "alias and attr_accessor attr_reader attr_writer begin break case class def do else \
            elsif end ensure extend false for if in include loop module next nil not or private \
            protected public raise redo require require_relative rescue retry return self super then \
            true undef unless until when while yield",
        ..C
    },
    Language {
        files: "lua",
        programs: "lua luajit",
        line_comments: "--",
        block_comment: Some(("--[[", "]]")),
        keywords: "and break do else elseif end false for function goto if in local nil not or repeat \
            return then true until while",
        ..C
    },
    Language {
        files: "sql",
        line_comments: "--",
        any_case: true,
        keywords: "add all alter and any as asc auto_increment begin between bigint blob boolean by \
            cascade case char check column commit constraint count create cross current_timestamp \
            database date default delete desc distinct drop else end exists false foreign from full \
            grant group having if in index inner insert int integer into is join key left like limit \
            not null numeric offset on or order outer primary real references returning revoke right \
            rollback select set table text then timestamp to transaction trigger true union unique \
            update using values varchar view when where with",
        ..C
    },
    Language {
        files: "yaml yml",
        line_comments: "#",
        key: Some(':'),
        keywords: "true false null yes no on off",
        ..CONFIG
    },
    Language {
        files: "toml",
        line_comments: "#",
        long_quotes: "\"\"\" '''",
        keywords: "true false",
        ..CONFIG
    },
    Language {
        files: "json jsonc json5 webmanifest",
        quotes: "\"",
        key: Some(':'),
        keywords: "true false null",
        ..C
    },
    Language {
        files: "makefile gnumakefile mk",
        programs: "make",
        line_comments: "#",
        block_comment: None,
        dashes: true,
        keywords: ".DEFAULT .PHONY .SUFFIXES define else endef endif export ifdef ifeq ifndef ifneq \
            include override unexport",
        ..C
    },
    Language {
        files: "dockerfile containerfile",
        line_comments: "#",
        block_comment: None,
        dashes: true,
        keywords: "ADD ARG AS CMD COPY ENTRYPOINT ENV EXPOSE FROM HEALTHCHECK LABEL ONBUILD RUN SHELL \
            STOPSIGNAL USER VOLUME WORKDIR",
        ..C
    },
    Language {
        files: "html htm xhtml xml svg plist xsd xsl vue storyboard xib entitlements",
        line_comments: "",
        block_comment: Some(("<!--", "-->")),
        keywords: MARKUP,
        ..C
    },
];

/// Languages made of tags have no other keywords.
const MARKUP: &str = "<";

fn has(list: &str, word: &str) -> bool {
    list.split(' ').any(|w| w == word)
}

fn by_name(path: &str) -> Option<&'static Language> {
    let name = path.rsplit('/').next()?.to_lowercase();
    let ending = name.rsplit('.').next()?;
    LANGUAGES.iter().find(|l| has(l.files, ending))
}

/// `name` is what people write behind the fence of a block in Markdown.
fn by_language(name: &str) -> Option<&'static Language> {
    let name = name.to_lowercase();
    let name = match name.as_str() {
        "" => return None,
        "shell" | "console" | "shell-session" | "fish" => "sh",
        "rust" => "rs",
        "golang" => "go",
        "javascript" => "js",
        "typescript" => "ts",
        "kotlin" => "kt",
        "csharp" | "c#" => "cs",
        "c++" => "cpp",
        "objective-c" | "objc" => "m",
        "docker" => "dockerfile",
        name => name,
    };
    LANGUAGES
        .iter()
        .find(|l| has(l.files, name) || has(l.programs, name))
}

/// The colors of code in an answer, line by line. In a shell the programs stand out as well.
/// `None` if the language is not known here.
pub fn color_code(code: &str, language: &str) -> Option<Vec<Kinds>> {
    let language = by_language(language)?;
    let rows: Vec<Row> = code.lines().map(|l| l.chars().collect()).collect();
    if !has(language.files, "sh") {
        return Some(language.color(&rows));
    }
    // Here a command or a text in it often goes on in the next line.
    let script = rows.join(&'\n');
    let mut kinds = language.color_script(&script);
    mark_programs(&script, &mut kinds);
    let mut rest = &kinds[..];
    let line = |row: &Row| {
        let (line, below) = rest.split_at(row.len());
        rest = below.get(1..).unwrap_or_default();
        line.to_vec()
    };
    Some(rows.iter().map(line).collect())
}

/// Where a text in a shell ends whose quote is at `i`. `None` if it never ends, or if that is only
/// an apostrophe.
fn end_of_shell_string(script: &[char], i: usize) -> Option<usize> {
    let rest = &script[i..];
    let before = script[..i].iter().rev();
    if rest[0] == '"' || before.clone().next() == Some(&'$') {
        return end_of_string(rest);
    }
    // What a program has said can be in there as well, such as "can't open".
    let is_letter = |c: Option<&char>| c.is_some_and(|c| c.is_alphabetic());
    let mut word = before.clone().take_while(|c| !c.is_whitespace());
    if is_letter(rest.get(1)) && is_letter(before.clone().next()) && word.all(|c| c.is_alphabetic())
    {
        return None;
    }
    // A backslash means nothing in there.
    let length = rest[1..].iter().position(|c| *c == '\'')?;
    Some(length + 2)
}

/// The word that ends a text in the lines below, from what stands behind `<<`.
fn end_word(rest: &[char]) -> Option<Vec<char>> {
    let rest = rest.strip_prefix(&['-']).unwrap_or(rest);
    let blanks = rest.iter().take_while(|c| **c == ' ').count();
    let word = rest[blanks..]
        .iter()
        .take_while(|c| !c.is_whitespace() && !"|&;()<>".contains(**c));
    let word: Vec<char> = word.filter(|c| !"'\"\\".contains(**c)).copied().collect();
    // With a number behind it, it is a calculation.
    word.first()
        .is_some_and(|c| !c.is_ascii_digit())
        .then_some(word)
}

/// How long such a text is, together with the word at its end. `None` if that never comes.
fn length_of_document(below: &[char], end: &[char]) -> Option<usize> {
    let mut length = 0;
    for line in below.split(|c| *c == '\n') {
        length += line.len();
        let tabs = line.iter().take_while(|c| **c == '\t').count();
        if &line[tabs..] == end {
            return Some(length);
        }
        length += 1;
    }
    None
}

/// The first word, and the first one after everything that begins another command, such as the next
/// line.
fn mark_programs(row: &[char], kinds: &mut [Option<Kind>]) {
    const BEFORE: &str = "if elif else then while until do time exec sudo";
    const AROUND: &str = "for case select function in done fi esac";
    let mut is_next = true;
    let mut i = 0;
    while i < row.len() {
        let before = i.checked_sub(1).map(|b| row[b]);
        if row[i] == '\n' && kinds[i].is_none() {
            // Behind a backslash the same command goes on, except in a comment.
            is_next |= before != Some('\\') || kinds[i - 1] == Some(Kind::Comment);
            i += 1;
        } else if row[i] == '\\' && row.get(i + 1) == Some(&'\n') {
            i += 1;
        } else if matches!(kinds[i], Some(Kind::Text | Kind::Comment)) || row[i].is_whitespace() {
            // A program in quotes is rare, and what follows it is not one.
            is_next &= row[i].is_whitespace();
            i += 1;
        } else if "|&;(".contains(row[i]) {
            // Not `\;` of find, and not `2>&1`.
            is_next = !matches!(before, Some('\\' | '>' | '<'));
            i += 1;
        } else {
            let ends = |c: &char| c.is_whitespace() || "|&;()<>".contains(*c);
            let length = row[i..].iter().position(ends).unwrap_or(row.len() - i);
            let word: String = row[i..i + length].iter().collect();
            // A variable for the command, as in `LANG=C ls`.
            let is_value = word.contains('=') && !word.starts_with('-');
            if is_next && !is_value {
                if !has(AROUND, &word) && (word == "sudo" || !has(BEFORE, &word)) {
                    kinds[i..i + length].fill(Some(Kind::Program));
                }
                is_next = has(BEFORE, &word);
            } else if !has(AROUND, &word) {
                // Only an argument, such as `-exec` or the `set` of kubectl.
                let word = kinds[i..i + length].iter_mut();
                word.filter(|k| **k == Some(Kind::Keyword))
                    .for_each(|k| *k = None);
            }
            i += length.max(1);
        }
    }
}

fn by_first_line(line: &[char]) -> Option<&'static Language> {
    let line: String = line.iter().collect();
    let mut words = line.strip_prefix("#!")?.split_whitespace();
    let program = |path: &str| path.rsplit('/').next().unwrap_or_default().to_string();
    let mut name = program(words.next()?);
    if name == "env" {
        name = program(words.find(|w| !w.starts_with('-'))?);
    }
    LANGUAGES
        .iter()
        .find(|l| !name.is_empty() && has(l.programs, &name))
}

fn starts_with(text: &[char], what: &str) -> bool {
    !what.is_empty()
        && what
            .chars()
            .enumerate()
            .all(|(i, c)| text.get(i) == Some(&c))
}

/// Where `what` ends in the text.
fn end_of(text: &[char], what: &str) -> Option<usize> {
    (0..text.len())
        .find(|&i| starts_with(&text[i..], what))
        .map(|i| i + what.chars().count())
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Where a string ends whose quote is at the start of the text.
fn end_of_string(text: &[char]) -> Option<usize> {
    let mut i = 1;
    while i < text.len() {
        match text[i] {
            '\\' => i += 1,
            c if c == text[0] => return Some(i + 1),
            _ => (),
        }
        i += 1;
    }
    None
}

impl Language {
    fn color(&self, rows: &[Row]) -> Vec<Kinds> {
        let mut state = self.start(rows);
        let line = |row: &Row| {
            let mut kinds = vec![None; row.len()];
            state = self.line(row, state, &mut kinds).0;
            kinds
        };
        rows.iter().map(line).collect()
    }

    /// The same for a whole script of a shell. A text in quotes goes on over several lines there,
    /// and so does one behind `<<EOF`.
    fn color_script(&self, script: &[char]) -> Kinds {
        let mut kinds = vec![None; script.len()];
        // The end of a text that begins below this line.
        let mut document = None;
        let mut i = 0;
        while i < script.len() {
            let rest = &script[i..];
            let line = || rest.iter().position(|c| *c == '\n').unwrap_or(rest.len());
            let (length, kind) = match script[i] {
                '\n' => {
                    i += 1;
                    let end: Option<Vec<char>> = document.take();
                    let length = end.and_then(|end| length_of_document(&script[i..], &end));
                    (length.unwrap_or(0), Some(Kind::Text))
                }
                '\\' => (2.min(rest.len()), None),
                '"' | '\'' => match end_of_shell_string(script, i) {
                    Some(length) => (length, Some(Kind::Text)),
                    None if script[i] == '"' => (line(), Some(Kind::Text)),
                    None => (1, None),
                },
                _ if self.is_comment(script, i) => (line(), Some(Kind::Comment)),
                '<' if starts_with(rest, "<<<") => (3, None),
                '<' if starts_with(rest, "<<") => {
                    document = document.or_else(|| end_word(&rest[2..]));
                    (2, None)
                }
                _ => self.token(script, i),
            };
            if kind.is_some() {
                kinds[i..i + length].fill(kind);
            }
            i += length;
        }
        kinds
    }

    /// What the first line on the screen is in the middle of. Nobody can see that, but the lines
    /// below tell.
    fn start(&self, rows: &[Row]) -> State {
        let mut state = State::Code;
        let mut open = false;
        for row in rows {
            let (next, stray) = self.line(row, state, &mut []);
            if stray {
                return State::Comment;
            }
            open |= next == State::Comment;
            state = next;
        }
        if self.block_comment == C.block_comment && !open {
            let text = |r: &&Row| r.iter().any(|c| *c != ' ');
            let star = |r: &&Row| r.iter().find(|c| **c != ' ') == Some(&'*');
            let (all, stars) = (
                rows.iter().filter(text).count(),
                rows.iter().filter(star).count(),
            );
            if stars * 10 > all * 7 {
                return State::Comment;
            }
        }
        // Beginning and end look the same here. So it is the reading in which more of what looks
        // like code is code.
        let visible = |q: &&str| q.len() == 3 && rows.iter().any(|r| end_of(r, q).is_some());
        let long = self.long_quotes.split(' ').filter(visible);
        let mut best = (self.score(rows, State::Code), State::Code);
        for quote in long {
            let score = self.score(rows, State::Text(quote));
            if score > best.0 {
                best = (score, State::Text(quote));
            }
        }
        best.1
    }

    fn score(&self, rows: &[Row], mut state: State) -> i32 {
        let mut score = 0;
        for row in rows {
            if looks_like_code(row) {
                score += if state == State::Code { 1 } else { -1 };
            }
            state = self.line(row, state, &mut []).0;
        }
        score
    }

    /// Goes through a line and returns what is open at its end, and whether a comment ended that
    /// never began. `kinds` can be empty if only that matters.
    fn line(&self, row: &[char], mut state: State, kinds: &mut [Option<Kind>]) -> (State, bool) {
        let end = row.iter().rposition(|c| *c != ' ').map_or(0, |i| i + 1);
        let row = &row[..end];
        let mut stray = false;
        let mut i = 0;
        let mut mark = |from: usize, to: usize, kind: Kind| {
            if let Some(part) = kinds.get_mut(from..to) {
                part.fill(Some(kind));
            }
        };
        if state == State::Code
            && let Some((from, to)) = self.key(row)
        {
            mark(from, to, Kind::Keyword);
            i = to;
        }
        while i < end {
            let rest = &row[i..];
            let (length, kind) = match state {
                State::Comment | State::Text(_) => {
                    let (closing, kind) = match state {
                        State::Text(quote) => (quote, Kind::Text),
                        _ => (self.block_comment.map_or("", |b| b.1), Kind::Comment),
                    };
                    let closed = end_of(rest, closing);
                    if closed.is_some() {
                        state = State::Code;
                    }
                    (closed.unwrap_or(rest.len()), Some(kind))
                }
                State::Code => {
                    if let Some((opening, closing)) = self.block_comment {
                        if starts_with(rest, opening) {
                            state = State::Comment;
                            let length = opening.chars().count();
                            mark(i, i + length, Kind::Comment);
                            i += length;
                            continue;
                        }
                        stray |= starts_with(rest, closing);
                    }
                    let mut long = self.long_quotes.split(' ');
                    if let Some(quote) = long.find(|q| starts_with(rest, q)) {
                        state = State::Text(quote);
                        (quote.len(), Some(Kind::Text))
                    } else if self.is_comment(row, i) {
                        (rest.len(), Some(Kind::Comment))
                    } else {
                        self.token(row, i)
                    }
                }
            };
            if let Some(kind) = kind {
                mark(i, i + length, kind);
            }
            i += length;
        }
        (state, stray)
    }

    fn is_comment(&self, row: &[char], i: usize) -> bool {
        let mut signs = self.line_comments.split(' ');
        // Those with a single character also appear in the middle of words, as in `$#` or a URL.
        let alone = i == 0 || row[i - 1].is_whitespace();
        signs.any(|s| starts_with(&row[i..], s) && (s.len() > 1 || alone))
    }

    /// Length and kind of whatever starts at `i`, outside of comments and long strings.
    fn token(&self, row: &[char], i: usize) -> (usize, Option<Kind>) {
        let (rest, c) = (&row[i..], row[i]);
        let before = i.checked_sub(1).map(|b| row[b]);
        let markup = self.keywords == MARKUP;
        if markup && c == '<' {
            let name = |c: &char| is_word(*c) || "/!?:-.".contains(*c);
            let length = 1 + rest[1..].iter().take_while(|c| name(c)).count();
            return (length, (length > 1).then_some(Kind::Keyword));
        }
        if markup && (c == '>' || starts_with(rest, "/>") || starts_with(rest, "?>")) {
            return (if c == '>' { 1 } else { 2 }, Some(Kind::Keyword));
        }
        // No text begins with it. Looking for the end of one every time would take forever.
        if c == '\\' && rest.get(1).is_some_and(|c| self.quotes.contains(*c)) {
            return (2, None);
        }
        if self.quotes.contains(c) && (!markup || before == Some('=')) {
            return self.string(row, i);
        }
        if c.is_ascii_digit() && !markup {
            return (length_of_number(rest), Some(Kind::Number));
        }
        if is_word(c) || "#@!.".contains(c) {
            let part = |c: &char| is_word(*c) || (self.dashes && *c == '-');
            let length = 1 + rest[1..].iter().take_while(|c| part(c)).count();
            // What comes after a dot belongs to something else.
            if before != Some('.') && self.is_keyword(&rest[..length]) {
                return (length, Some(Kind::Keyword));
            }
            return (if is_word(c) { length } else { 1 }, None);
        }
        (1, None)
    }

    fn is_keyword(&self, word: &[char]) -> bool {
        let same = |a: char, b: char| a == b || (self.any_case && a.eq_ignore_ascii_case(&b));
        self.keywords
            .split(' ')
            .any(|k| k.len() == word.len() && k.chars().zip(word).all(|(a, b)| same(a, *b)))
    }

    fn string(&self, row: &[char], i: usize) -> (usize, Option<Kind>) {
        let rest = &row[i..];
        let closed = end_of_string(rest);
        if rest[0] == '"' {
            let length = closed.unwrap_or(rest.len());
            let after = rest[length..].iter().find(|c| **c != ' ');
            let is_key = self.key == Some(':') && after == Some(&':');
            let kind = if is_key { Kind::Keyword } else { Kind::Text };
            return (length, Some(kind));
        }
        // An apostrophe has other uses too: "don't", or lifetimes in Rust. A prefix such as in
        // f'text' is fine.
        let word = row[..i].iter().rev().take_while(|c| is_word(**c));
        let prefix = word.clone().count() <= 2 && word.clone().all(|c| "bBfFrRuUL".contains(*c));
        let one_character = has("rs", self.files);
        let fits = |length: usize| !one_character || length == 3 || rest[1] == '\\';
        match closed {
            Some(length) if prefix && fits(length) => (length, Some(Kind::Text)),
            _ => (1, None),
        }
    }

    /// The name of a value at the start of a line, or a heading in square brackets.
    fn key(&self, row: &[char]) -> Option<(usize, usize)> {
        let sign = self.key?;
        let mut from = row.iter().position(|c| *c != ' ')?;
        if row[from] == '[' && sign == '=' && row.last() == Some(&']') {
            return Some((from, row.len()));
        }
        while sign == ':' && starts_with(&row[from..], "- ") {
            from += 2;
        }
        let name = |c: &char| is_word(*c) || "-./ ".contains(*c);
        let length = row[from..].iter().take_while(|c| name(c)).count();
        let to = from + length;
        let ends = row.get(to) == Some(&sign)
            && (sign == '=' || row.get(to + 1).is_none_or(|c| *c == ' '));
        (length > 0 && ends).then_some((from, to))
    }
}

/// Including what belongs to it, as in `0xff`, `1.5e-3`, `10px` and `1_000u32`.
fn length_of_number(text: &[char]) -> usize {
    let hex = starts_with(text, "0x");
    let mut i = 1;
    while let Some(&c) = text.get(i) {
        let digit_follows = text.get(i + 1).is_some_and(char::is_ascii_digit);
        let exponent = !hex && matches!(text[i - 1], 'e' | 'E') && "+-".contains(c);
        if !is_word(c) && !((c == '.' || exponent) && digit_follows) {
            break;
        }
        i += 1;
    }
    i
}

/// Whether prose is unlikely to look like this line.
fn looks_like_code(row: &[char]) -> bool {
    let line: String = row.iter().collect();
    let line = line.trim();
    let Some(first) = line.split([' ', ':']).next().filter(|w| !w.is_empty()) else {
        return false;
    };
    match first {
        "def" | "class" | "import" | "return" | "raise" => return true,
        "from" => return line.contains(" import "),
        "if" | "elif" | "else" | "for" | "while" | "try" | "except" | "with" => {
            return line.ends_with(':');
        }
        _ if first.starts_with('@') || first.starts_with("self.") => return true,
        _ => (),
    }
    let name = line.find(|c: char| !is_word(c) && c != '.');
    name.is_some_and(|n| n > 0 && (line[n..].starts_with(" = ") || line[n..].starts_with('(')))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::{Config, test::TermSize};
    use alacritty_terminal::vte::ansi::Processor;

    const ROWS: usize = 12;

    /// A screen as Pico draws it.
    fn nano(title: &str, text: &str, keys: &str) -> Term<VoidListener> {
        let mut term = Term::new(Config::default(), &TermSize::new(60, ROWS), VoidListener);
        let text = text.replace('\n', "\r\n");
        let screen = format!(
            "\x1b[?1049h\x1b[H\x1b[7m{title:60}\x1b[m\x1b[3H{text}\x1b[{ROWS}H\x1b[7m{keys}\x1b[m"
        );
        Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new()
            .advance(&mut term, screen.as_bytes());
        term
    }

    fn page(file: &str, text: &str) -> Option<Page> {
        let title = format!("  UW PICO 5.09        File: {file}");
        Page::new(&nano(&title, text, "^X Exit"))
    }

    /// One letter per character: k, t, n and c for the kinds, a dot for none.
    fn kinds(file: &str, text: &str) -> String {
        let page = page(file, text).expect("a known language");
        let letter = |(row, column)| match page.kind(ABOVE + row, column) {
            Some(Kind::Keyword) => 'k',
            Some(Kind::Text) => 't',
            Some(Kind::Number) => 'n',
            Some(Kind::Comment) => 'c',
            Some(Kind::Program) => 'p',
            None => '.',
        };
        let lines = text.lines().enumerate();
        let lines =
            lines.map(|(row, l)| (0..l.chars().count()).map(|c| letter((row, c))).collect());
        lines.collect::<Vec<String>>().join("\n")
    }

    #[test]
    fn only_the_editor_of_nano_gets_colors() {
        let known = |title: &str, keys: &str| Page::new(&nano(title, "int a;", keys)).is_some();
        assert!(known("  UW PICO 5.09     File: a.c", "^X Exit"));
        assert!(known(
            "  UW PICO 5.09  File: ...src/a.c  Modified",
            "^X Exit"
        ));
        assert!(!known("  UW PICO 5.09     File: a.c", "^X Exit Help"));
        assert!(!known("  UW PICO 5.09    New Buffer", "^X Exit"));
        assert!(!known("  UW PICO 5.09   BROWSER    Dir: /a.c", "^X Exit"));
        assert!(!known("...one/some_program.c", "^X Exit"), "too narrow");
        assert!(!known("  UW PICO 5.09     File: a.unknown", "^X Exit"));
        // The same text, but not from a program that fills the screen.
        let mut term = nano("  UW PICO 5.09     File: a.c", "int a;", "^X Exit");
        assert!(Page::new(&term).is_some());
        Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new()
            .advance(&mut term, b"\x1b[?1049l  UW PICO 5.09  File: a.c");
        assert!(Page::new(&term).is_none());
    }

    #[test]
    fn languages_go_by_name_or_first_line() {
        assert!(page("Makefile", "").is_some());
        assert!(page("/Users/me/.zshrc", "").is_some());
        assert!(page("run", "echo").is_none());
        assert_eq!(
            kinds("run", "#!/usr/bin/env python3\ndef a"),
            format!("{}\nkkk..", "c".repeat(22))
        );
        assert_eq!(kinds("run", "#!/bin/sh\nfi"), "ccccccccc\nkk");
        for l in LANGUAGES {
            assert!(
                !l.files.contains("  ") && !l.keywords.contains("  "),
                "{}",
                l.files
            );
        }
    }

    #[test]
    fn code_is_colored() {
        assert_eq!(
            kinds(
                "a.c",
                "#include <a.h>\nreturn \"a\\\"b\" + 0x1f; // no\nx = 'a'; /* b\nint */ int"
            ),
            "kkkkkkkk......\nkkkkkk.tttttt...nnnn..ccccc\n....ttt..cccc\ncccccc.kkk"
        );
        assert_eq!(
            kinds("a.rs", "fn a<'a>(b: &'a str) {\n0..10 '\\n' x.type"),
            "kk..............kkk...\nn..nn.tttt......."
        );
        assert_eq!(
            kinds("a.py", "x = f'a' # don't\ny = \"\"\"for\nfor\"\"\" for"),
            ".....ttt.ccccccc\n....tttttt\ntttttt.kkk"
        );
        assert_eq!(
            kinds("a.sh", "if [ $# -gt 1 ]; then\ndo-it a#b #c"),
            "kk..........n....kkkk\n..........cc"
        );
        assert_eq!(
            kinds("a.sql", "SELECT 1 from a -- b"),
            "kkkkkk.n.kkkk...cccc"
        );
        assert_eq!(
            kinds("a.lua", "nil --[[ a\nb ]] nil"),
            "kkk.cccccc\ncccc.kkk"
        );
    }

    #[test]
    fn names_of_values_stand_out() {
        assert_eq!(
            kinds("a.yml", "- a-b: true # c\n  url: http://a:80"),
            "..kkk..kkkk.ccc\n..kkk...........nn"
        );
        assert_eq!(kinds("a.toml", "[a.b]\nc = \"d\""), "kkkkk\nkk..ttt");
        assert_eq!(
            kinds("a.json", "{\"a\": \"b\", \"c\" : null}"),
            ".kkk..ttt..kkk...kkkk."
        );
        assert_eq!(
            kinds("a.html", "<a href=\"b\">don't 1</a><!-- c -->"),
            "kk......tttk.......kkkkcccccccccc"
        );
    }

    /// Shows the kinds below the code, with a letter for each.
    fn drawn(code: &str, language: &str) -> String {
        let letter = |k: &Option<Kind>| match k {
            Some(Kind::Keyword) => 'k',
            Some(Kind::Text) => 't',
            Some(Kind::Number) => 'n',
            Some(Kind::Comment) => 'c',
            Some(Kind::Program) => 'p',
            None => ' ',
        };
        let lines = color_code(code, language).unwrap();
        let lines = lines
            .iter()
            .map(|l| l.iter().map(letter).collect::<String>());
        lines.collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn programs_stand_out_in_a_command() {
        for (code, wanted) in [
            ("ls -l | sort -n 10", "pp      pppp    nn"),
            ("LANG=C ls 2>&1 | wc", "       pp n  n   pp"),
            ("sudo rm a; cd b && ls", "pppp pp    pp      pp"),
            (r"find . \( -name a \) -exec du {} \; -print", "pppp"),
            (r#"echo "a | b" 'c; d'"#, "pppp ttttttt tttttt"),
            ("a=$(date) # ls", "    pppp  cccc"),
            ("kubectl set image a", "ppppppp"),
            ("for i in a; do ls; done", "kkk   kk    kk pp  kkkk"),
        ] {
            assert_eq!(drawn(code, "sh").trim_end(), wanted, "{code}");
        }
    }

    #[test]
    fn a_command_goes_on_over_several_lines() {
        for (code, wanted) in [
            ("docker run \\\n  -v a:b \\\n  web\nls", "pppppp\n\n\npp"),
            ("ls | \\\n  wc", "pp\n  pp"),
            ("ls a\\\nb\nls", "pp\n\npp"),
            ("# a \\\nls", "ccccc\npp"),
            (
                "if a; then\n\tif b; then\n\t\trm a\n\tfi\nfi",
                "kk p  kkkk\n kk p  kkkk\n  pp\n kk\nkk",
            ),
            ("ls\t# no\nls", "pp cccc\npp"),
            (
                "cat <<EOF > a\nname: \"b\nls\nEOF\nls",
                "ppp\ntttttttt\ntt\nttt\npp",
            ),
            ("sh <<-'END'\n\tls\n\tEND\nls", "pp    ttttt\nttt\ntttt\npp"),
            ("cat <<<EOF\nls", "ppp\npp"),
            ("cat <<EOF\nls", "ppp\npp"),
            (
                "curl -d '{\n  \"a\": 1\n}' b\nls",
                "pppp    tt\ntttttttt\ntt\npp",
            ),
            ("echo \"a\nls\" b\nls", "pppp tt\nttt\npp"),
            ("grep 'a\\' b\nls 'c'", "pppp tttt\npp ttt"),
            ("echo \"a\nls", "pppp tt\npp"),
            ("echo can't 'a'\nls", "pppp       ttt\npp"),
        ] {
            let drawn = drawn(code, "sh");
            let lines: Vec<&str> = drawn.split('\n').map(str::trim_end).collect();
            assert_eq!(lines.join("\n"), wanted, "{code}");
        }
    }

    #[test]
    fn a_tab_stands_in_front_of_a_comment_too() {
        assert_eq!(drawn("a: 1\t# b", "yaml"), "k  n ccc");
    }

    #[test]
    fn many_quotes_that_are_none_take_no_time() {
        let code = format!("'{}", "\\'".repeat(50_000));
        let start = std::time::Instant::now();
        for language in ["sh", "c"] {
            assert!(color_code(&code, language).is_some());
        }
        assert!(start.elapsed().as_secs() < 2);
    }

    #[test]
    fn languages_go_by_what_stands_behind_the_fence() {
        assert_eq!(drawn("let a = 1;\n// b", "rust"), "kkk     n \ncccc");
        assert_eq!(drawn("def a():", "Python"), "kkk     ");
        for known in [
            "bash",
            "zsh",
            "js",
            "javascript",
            "yaml",
            "json",
            "docker",
            "ruby",
            "c++",
        ] {
            assert!(color_code("a", known).is_some(), "{known}");
        }
        for unknown in ["", "text", "diff"] {
            assert!(color_code("a", unknown).is_none(), "{unknown}");
        }
    }

    #[test]
    fn comments_can_begin_above_the_screen() {
        assert_eq!(kinds("a.c", "if so\n*/ if"), "ccccc\ncc.kk");
        assert_eq!(kinds("a.c", " * if so\n * if not"), "cccccccc\nccccccccc");
        assert_eq!(kinds("a.ts", "a(\"**/*.ts\") // if"), "..ttttttttt..ccccc");
        assert_eq!(
            kinds("a.py", "if so\n\"\"\"\nimport a\ndef b():\n    return 1"),
            "ttttt\nttt\nkkkkkk..\nkkk.....\n....kkkkkk.n"
        );
        assert_eq!(
            kinds("a.py", "import a\ndef b():\n    \"\"\"\n    if so"),
            "kkkkkk..\nkkk.....\n....ttt\nttttttttt"
        );
    }
}
