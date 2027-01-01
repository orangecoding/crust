//! Finds web addresses and files in the text on screen, and opens them.
//!
//! What a program prints can come from anywhere, so a click must never run anything. Only web and
//! mail addresses go to the system as they are. Files open as documents, and everything that is
//! neither text nor a picture is merely shown in the Finder.

use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::kube::{self, Pod};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::Term;
use alacritty_terminal::term::cell::Flags;
use dispatch2::DispatchQueue;
use objc2_app_kit::{NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_foundation::{NSArray, NSBundle, NSString, NSURL};
use objc2_uniform_type_identifiers::{
    UTType, UTTypeAudiovisualContent, UTTypeImage, UTTypeInternetLocation, UTTypePDF,
    UTTypePlainText, UTTypeSourceCode,
};

/// Rows of a wrapped line to look at in each direction.
const ROWS: i32 = 20;
/// Places on each side where a file name may begin or end.
const EDGES: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Web(String),
    File(PathBuf, Option<Position>),
    /// Has a menu, there is no single thing to open.
    Pod(Pod),
}

/// Line and column in a file, counted from one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub line: u32,
    pub column: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub target: Target,
    /// First and last cell.
    pub start: Point,
    pub end: Point,
    text: Vec<char>,
}

impl Link {
    /// Whether the terminal still shows the text the link was found in.
    pub fn is_current<T>(&self, term: &Term<T>) -> bool {
        self.start.line >= term.topmost_line()
            && self.end.line <= term.bottommost_line()
            && self.start.column.max(self.end.column) <= term.last_column()
            && read(term, self.start, self.end).0 == self.text
    }
}

/// The pod at a cell. The lines above tell how to reach it, and `more` is asked for those that are
/// not in the grid.
pub fn pod<T>(term: &mut Term<T>, at: Point, mut more: impl FnMut(&mut Term<T>)) -> Option<Link> {
    let line = |term: &Term<T>, at: Point| {
        let (start, end) = whole_line(term, at.line);
        (read(term, start, end), start.line)
    };
    let ((text, points), top) = line(term, at);
    let at = points.iter().position(|p| *p == at)?;
    let mut next = top - 1;
    let above = std::iter::from_fn(|| {
        if next < term.topmost_line() {
            more(term);
        }
        (next >= term.topmost_line()).then(|| {
            let ((text, _), top) = line(term, Point::new(next, Column(0)));
            next = top - 1;
            text.into_iter().collect::<String>().trim_end().to_string()
        })
    });
    let (pod, range) = kube::pod_at(&text, at, above)?;
    Some(Link {
        target: Target::Pod(pod),
        start: points[range.start],
        end: points[range.end - 1],
        text: text[range].to_vec(),
    })
}

/// Whether the line in this row goes on in the next one. If the output before the prompt does not
/// end with a new line, zsh marks that and fills the row with blanks to get to the next one. That
/// looks the same, but the prompt is no part of the output.
pub fn goes_on<T>(term: &Term<T>, row: Line) -> bool {
    let (cells, last) = (&term.grid()[row], term.last_column());
    if !cells[last].flags.contains(Flags::WRAPLINE) {
        return false;
    }
    let is_blank = |column: &usize| {
        let cell = &cells[Column(*column)];
        cell.c == ' ' && !cell.flags.contains(Flags::WIDE_CHAR_SPACER)
    };
    let blanks = (0..=last.0).rev().take_while(is_blank).count();
    let is_mark = (last.0 + 1).checked_sub(blanks + 1).is_some_and(|i| {
        let cell = &cells[Column(i)];
        "%#".contains(cell.c) && cell.flags.contains(Flags::INVERSE)
    });
    // Without the mark, a few of them can just as well be between two words.
    blanks < 4 && !is_mark
}

/// Where the line begins and ends that has a part in this row.
pub fn whole_line<T>(term: &Term<T>, row: Line) -> (Point, Point) {
    let (mut top, mut bottom) = (row, row);
    while top > term.topmost_line() && goes_on(term, top - 1) {
        top -= 1;
    }
    while bottom < term.bottommost_line() && goes_on(term, bottom) {
        bottom += 1;
    }
    let (start, end) = (Column(0), term.last_column());
    (Point::new(top, start), Point::new(bottom, end))
}

/// The text of some rows, line by line.
pub fn rows<T>(term: &Term<T>, top: Line, bottom: Line) -> String {
    let (start, last) = (Column(0), term.last_column());
    let (mut text, mut from) = (String::new(), top);
    for row in (top.0..bottom.0).map(Line) {
        if term.grid()[row][last].flags.contains(Flags::WRAPLINE) && !goes_on(term, row) {
            let line = term.bounds_to_string(Point::new(from, start), Point::new(row, last));
            text += line.trim_end_matches(' ');
            text.push('\n');
            from = row + 1;
        }
    }
    text + &term.bounds_to_string(Point::new(from, start), Point::new(bottom, last))
}

/// The text around a cell, copied so that the terminal does not have to wait for the disk.
pub struct Excerpt {
    text: Vec<char>,
    points: Vec<Point>,
    at: usize,
    /// Address a program has attached to the text itself (OSC 8), and which part has it.
    attached: Option<(String, Range<usize>)>,
}

impl Excerpt {
    pub fn new<T>(term: &Term<T>, at: Point) -> Option<Excerpt> {
        let mut start = term.line_search_left(at);
        let mut end = term.line_search_right(at);
        start.line = start.line.max(at.line - ROWS);
        end.line = end.line.min(at.line + ROWS);
        let (text, points) = read(term, start, end);
        // The second half of a wide character belongs to the first.
        let at = points.partition_point(|p| *p <= at).checked_sub(1)?;

        let address = |i: usize| term.grid()[points[i]].hyperlink();
        let attached = address(at).map(|link| {
            let same = |i: &usize| address(*i).as_ref() == Some(&link);
            let first = (0..=at).rev().take_while(same).last().unwrap_or(at);
            let last = (at..text.len()).take_while(same).last().unwrap_or(at);
            (link.uri().to_string(), first..last + 1)
        });
        Some(Excerpt {
            text,
            points,
            at,
            attached,
        })
    }

    /// The link at the cell. File names count from the given directories. Without them the text is
    /// from another computer, where the same name is another file.
    pub fn link(self, directories: Option<&[PathBuf]>) -> Option<Link> {
        let exists = |name: &str| find_file(name, directories?);
        let (target, range) = match self.attached {
            Some((address, range)) => (address_target(&address)?, range),
            None => find(&self.text, self.at, &exists)?,
        };
        // An address can lead to a file as well.
        if directories.is_none() && matches!(target, Target::File(..)) {
            return None;
        }
        Some(Link {
            target,
            start: self.points[range.start],
            end: self.points[range.end - 1],
            text: self.text[range].to_vec(),
        })
    }
}

/// The text of some cells and where each character is. Those that are drawn on top of each other
/// share their cell.
pub fn read<T>(term: &Term<T>, start: Point, end: Point) -> (Vec<char>, Vec<Point>) {
    let (mut text, mut points) = (Vec::new(), Vec::new());
    for line in start.line.0..=end.line.0 {
        let row = &term.grid()[Line(line)];
        for column in 0..term.columns() {
            let point = Point::new(Line(line), Column(column));
            let cell = &row[Column(column)];
            let spacer = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
            if point >= start && point <= end && !cell.flags.intersects(spacer) {
                // The system writes the two dots of an umlaut as a character of its own in the names
                // of files. Others cannot be seen at all and belong to no name.
                let marks = cell.zerowidth().unwrap_or_default().iter();
                let marks = marks.filter(|c| !is_invisible(**c));
                text.extend(std::iter::once(&cell.c).chain(marks));
                points.resize(text.len(), point);
            }
        }
    }
    (text, points)
}

/// Places where a line may be broken, and signs for the direction of the text.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2060}' | '\u{feff}'
    )
}

type Found = (Target, Range<usize>);

fn find(text: &[char], at: usize, exists: &dyn Fn(&str) -> Option<PathBuf>) -> Option<Found> {
    if let Some(range) = find_address(text, at) {
        let address: String = text[range.clone()].iter().collect();
        return Some((address_target(&address)?, range));
    }
    find_path(text, at, exists).or_else(|| {
        // The pointer may be on the line number behind the name.
        let is_position = |c: char| c.is_ascii_digit() || ":,()".contains(c);
        let before = text.get(..=at)?.iter().rposition(|c| !is_position(*c))?;
        let found = find_path(text, before, exists)?;
        found.1.contains(&at).then_some(found)
    })
}

const SCHEMES: [&str; 4] = ["https://", "http://", "mailto:", "file://"];

fn find_address(text: &[char], at: usize) -> Option<Range<usize>> {
    let allowed = |c: &char| {
        !c.is_whitespace() && !c.is_control() && !"<>\"'`|\\^".contains(*c) && !is_frame(*c)
    };
    let begins = |i: usize| {
        let rest = &text[i..];
        let begins = |scheme: &&str| {
            rest.len() > scheme.len()
                && scheme
                    .chars()
                    .zip(rest)
                    .all(|(a, b)| a == b.to_ascii_lowercase())
        };
        (i == 0 || !text[i - 1].is_alphanumeric()) && SCHEMES.iter().any(begins)
    };
    let first = text.get(..=at)?.iter().rposition(|c| !allowed(c));
    let mut first = first.map_or(0, |i| i + 1);
    loop {
        let start = (first..=at).find(|i| begins(*i))?;

        // Brackets are fine as long as they were opened inside of the address.
        let (mut open, mut end) = (Vec::new(), start);
        for c in text[start..].iter().take_while(|c| allowed(c)) {
            match c {
                '(' => open.push(')'),
                '[' => open.push(']'),
                '{' => open.push('}'),
                ')' | ']' | '}' if open.pop() != Some(*c) => break,
                // The next one in a list. Behind other characters it is a part of this one.
                ',' | ';' if open.is_empty() && begins(end + 1) => break,
                _ => {}
            }
            end += 1;
        }
        while ".,;:!?*…".contains(text[end - 1]) {
            end -= 1;
        }
        // There has to be a name behind the scheme.
        let scheme = text[start..end].iter().position(|c| *c == ':')?;
        let named = text[start + scheme..end]
            .iter()
            .any(|c| c.is_alphanumeric());
        if at < end {
            return named.then_some(start..end);
        }
        // There may be another one behind it, without a space.
        first = end;
    }
}

/// Lines and corners programs draw their frames with.
fn is_frame(c: char) -> bool {
    ('\u{2500}'..='\u{259f}').contains(&c)
}

/// What an address leads to. Anything but the web, mail and files on this Mac is ignored, because
/// other schemes make apps do things.
fn address_target(address: &str) -> Option<Target> {
    let scheme = address.split(':').next()?.to_ascii_lowercase();
    match scheme.as_str() {
        "http" | "https" | "mailto" if !address.chars().any(char::is_control) => {
            Some(Target::Web(address.to_string()))
        }
        "file" => {
            let url = NSURL::URLWithString(&NSString::from_str(address))?;
            let host = url.host().map(|h| h.to_string()).unwrap_or_default();
            // Over ssh the same path would be a different file.
            let local = host.is_empty() || host == "localhost" || is_this_mac(&host);
            let path = PathBuf::from(url.path()?.to_string());
            (local && path.exists()).then_some(Target::File(path, None))
        }
        _ => None,
    }
}

fn is_this_mac(host: &str) -> bool {
    let mut name = [0u8; 256];
    // SAFETY: The last byte stays zero.
    unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len() - 1) };
    let name = name.split(|b| *b == 0).next().unwrap_or_default();
    let short = |s: &str| s.trim_end_matches(".local").to_ascii_lowercase();
    !name.is_empty() && short(host) == short(&String::from_utf8_lossy(name))
}

/// Finds the longest name around the cell that belongs to a file. Names may contain spaces and
/// brackets, so only the disk can tell where one ends.
fn find_path(text: &[char], at: usize, exists: &dyn Fn(&str) -> Option<PathBuf>) -> Option<Found> {
    // Without any text there is nothing at the cell.
    text.get(at)?;
    let edge = |c: char| c.is_whitespace() || is_frame(c) || "\"'`()[]{}<>,;:=|*@".contains(c);
    let starts = (0..=at)
        .rev()
        .filter(|&i| !text[i].is_whitespace() && (i == 0 || edge(text[i - 1])));
    let ends = (at + 1..=text.len()).filter(|&i| {
        let last = |i: usize| i == text.len() || edge(text[i]);
        !text[i - 1].is_whitespace() && (last(i) || text[i] == '.' && last(i + 1))
    });
    let ends: Vec<usize> = ends.take(EDGES).collect();
    let mut ranges: Vec<Range<usize>> = starts
        .take(EDGES)
        .flat_map(|start| ends.iter().map(move |end| start..*end))
        .collect();
    ranges.sort_by_key(|r| std::cmp::Reverse(r.len()));

    ranges.into_iter().find_map(|range| {
        let name: String = text[range.clone()].iter().collect();
        // A lone dot or slash is hardly ever meant as a file.
        let path = name
            .contains(char::is_alphanumeric)
            .then(|| exists(&name))??;
        let (position, length) = position(&text[range.end..]);
        Some((
            Target::File(path, position),
            range.start..range.end + length,
        ))
    })
}

/// Reads the line number behind a file name, in the ways compilers write it: `:12`, `:12:5`,
/// `(12,5)` and `", line 12`. Also returns how much of the text belongs to the link.
fn position(text: &[char]) -> (Option<Position>, usize) {
    let number = |from: usize| -> Option<(u32, usize)> {
        let digits = text.get(from..)?.iter().take_while(|c| c.is_ascii_digit());
        let digits: String = digits.collect();
        Some((digits.parse().ok().filter(|n| *n > 0)?, from + digits.len()))
    };
    let pair = |from: usize, between: char| {
        let (line, end) = number(from)?;
        let column = (text.get(end) == Some(&between))
            .then(|| number(end + 1))
            .flatten();
        let end = column.map_or(end, |c| c.1);
        let column = column.map(|c| c.0);
        Some((Position { line, column }, end))
    };
    let python: Vec<char> = "\", line ".chars().collect();
    let found = match text.first() {
        Some(':') => pair(1, ':'),
        Some('(') => pair(1, ',')
            .filter(|(_, end)| text.get(*end) == Some(&')'))
            .map(|(p, end)| (p, end + 1)),
        Some('"') if text.starts_with(&python) => pair(python.len(), ':').map(|(p, _)| (p, 0)),
        _ => None,
    };
    match found {
        Some((position, end)) => (Some(position), end),
        None => (None, 0),
    }
}

/// A file somebody has written about, perhaps with a line number: `src/main.rs:12`.
pub fn named_file(text: &str, directory: &Path) -> Option<Target> {
    let chars: Vec<char> = text.chars().collect();
    let here = [directory.to_path_buf()];
    let (target, range) = find_path(&chars, 0, &|name| find_file(name, &here))?;
    (range == (0..chars.len())).then_some(target)
}

fn find_file(name: &str, directories: &[PathBuf]) -> Option<PathBuf> {
    let look = |name: &str| {
        if let Some(rest) = name.strip_prefix('~') {
            let home = PathBuf::from(std::env::var_os("HOME")?);
            let path = match rest.strip_prefix('/') {
                Some(rest) => home.join(rest),
                None => return None,
            };
            return path.exists().then_some(path);
        }
        if name.starts_with('/') {
            return Path::new(name).exists().then(|| name.into());
        }
        let mut paths = directories.iter().map(|d| d.join(name));
        paths.find(|p| p.exists())
    };
    look(name)
        // The way a shell writes spaces.
        .or_else(|| name.contains('\\').then(|| look(&name.replace('\\', "")))?)
        // The way git writes the two sides of a change.
        .or_else(|| look(name.strip_prefix("a/").or(name.strip_prefix("b/"))?))
}

pub fn open(target: &Target) {
    let workspace = NSWorkspace::sharedWorkspace();
    match target {
        Target::Web(address) => {
            if let Some(url) = NSURL::URLWithString(&NSString::from_str(address)) {
                workspace.openURL(&url);
            }
        }
        Target::Pod(_) => {}
        Target::File(path, position) => {
            // A link leads to what it points to, whatever its own name looks like.
            let path = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            let url = file_url(&path);
            match way(&path) {
                Way::Open => {
                    workspace.openURL(&url);
                }
                Way::Show => {
                    workspace.activateFileViewerSelectingURLs(&NSArray::from_slice(&[&*url]));
                }
                Way::Edit => edit(&path, *position),
            }
        }
    }
}

fn file_url(path: &Path) -> objc2::rc::Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

#[derive(Debug, PartialEq, Eq)]
enum Way {
    /// With the app the system has for it.
    Open,
    /// As text, in an editor.
    Edit,
    /// In the Finder, without opening it.
    Show,
}

fn way(path: &Path) -> Way {
    let is_package = NSWorkspace::sharedWorkspace()
        .isFilePackageAtPath(&NSString::from_str(&path.to_string_lossy()));
    if path.is_dir() {
        return if is_package { Way::Show } else { Way::Open };
    }
    let extension = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    let kind = UTType::typeWithFilenameExtension(&NSString::from_str(extension));
    let is = |other: &UTType| kind.as_ref().is_some_and(|k| k.conformsToType(other));
    // SAFETY: Constants of the system.
    let (shortcut, pictures) = unsafe {
        (
            UTTypeInternetLocation,
            [UTTypeImage, UTTypePDF, UTTypeAudiovisualContent],
        )
    };
    if is(shortcut) {
        // These are text as well, but opening one follows it to wherever it leads.
        Way::Show
    } else if pictures.into_iter().any(is) {
        Way::Open
    } else if is_text(path) {
        Way::Edit
    } else {
        Way::Show
    }
}

fn is_text(path: &Path) -> bool {
    // Reading from a pipe or a device could take forever.
    if !path.is_file() {
        return false;
    }
    let mut start = Vec::new();
    let file = fs::File::open(path);
    file.and_then(|f| f.take(8192).read_to_end(&mut start))
        .is_ok()
        && !start.contains(&0)
}

/// Opens a file in the app that belongs to it, if that is an editor. For scripts it can also be a
/// terminal that would run them. Those apps do not claim to open plain text, which tells them
/// apart.
fn edit(path: &Path, position: Option<Position>) {
    let workspace = NSWorkspace::sharedWorkspace();
    let url = file_url(path);
    // SAFETY: Constants of the system.
    let (plain, source) = unsafe { (UTTypePlainText, UTTypeSourceCode) };
    let editors = workspace.URLsForApplicationsToOpenContentType(plain);
    let app = workspace
        .URLForApplicationToOpenURL(&url)
        .filter(|app| editors.iter().any(|e| e.path() == app.path()))
        // Only compilers and the like name lines, so this is source code.
        .or_else(|| {
            position?;
            workspace.URLForApplicationToOpenContentType(source)
        })
        .or_else(|| workspace.URLForApplicationToOpenContentType(plain));
    let Some(app) = app else {
        workspace.activateFileViewerSelectingURLs(&NSArray::from_slice(&[&*url]));
        return;
    };
    let id = NSBundle::bundleWithURL(&app).and_then(|b| b.bundleIdentifier());
    let place = app.path().map(|p| PathBuf::from(p.to_string()));
    let jump = position
        .zip(id)
        .zip(place)
        .and_then(|((position, id), app)| jump(&id.to_string(), &app, path, position));
    let Some(mut command) = jump else {
        return open_with(&url, &app);
    };
    let (path, app) = (path.to_path_buf(), app.path().map(|p| p.to_string()));
    std::thread::spawn(move || {
        if command.status().is_ok_and(|s| s.success()) {
            return;
        }
        // Better at the wrong line than not at all.
        DispatchQueue::main().exec_async(move || {
            if let Some(app) = app {
                open_with(&file_url(&path), &file_url(Path::new(&app)));
            }
        });
    });
}

fn open_with(url: &NSURL, app: &NSURL) {
    NSWorkspace::sharedWorkspace().openURLs_withApplicationAtURL_configuration_completionHandler(
        &NSArray::from_slice(&[url]),
        app,
        &NSWorkspaceOpenConfiguration::configuration(),
        None,
    );
}

/// The system has no way to name a line, so every editor needs its own.
fn jump(id: &str, app: &Path, file: &Path, position: Position) -> Option<Command> {
    let Position { line, column } = position;
    let column = column.unwrap_or(1);
    let mut joined = file.as_os_str().to_os_string();
    joined.push(format!(":{line}:{column}"));

    let tool = |path: &str| {
        app.join(path)
            .exists()
            .then(|| Command::new(app.join(path)))
    };
    if id == "com.apple.dt.Xcode" {
        let mut xed = tool("Contents/Developer/usr/bin/xed")?;
        // Otherwise it refuses to work where the command line tools are the selected ones.
        xed.env("DEVELOPER_DIR", app.join("Contents/Developer"));
        xed.arg("--line").arg(line.to_string()).arg(file);
        Some(xed)
    } else if id.starts_with("com.jetbrains.") || id == "com.google.android.studio" {
        let mut open = Command::new("/usr/bin/open");
        open.arg("-na").arg(app).arg("--args");
        open.args(["--line", &line.to_string(), "--column", &column.to_string()]);
        open.arg(file);
        Some(open)
    } else if id.starts_with("dev.zed.") {
        let mut zed = tool("Contents/MacOS/cli")?;
        zed.arg(joined);
        Some(zed)
    } else if id.starts_with("com.sublimetext.") {
        let mut sublime = tool("Contents/SharedSupport/bin/subl")?;
        sublime.arg(joined);
        Some(sublime)
    } else {
        // Visual Studio Code and everything built on it bring their command along.
        let tools = fs::read_dir(app.join("Contents/Resources/app/bin")).ok()?;
        let tools = tools.flatten().map(|entry| entry.path());
        let mut code = Command::new(tools.into_iter().find(|t| {
            let name = t.file_name().unwrap_or_default().as_bytes();
            t.is_file() && !name.ends_with(b"tunnel")
        })?);
        code.arg("--goto").arg(joined);
        Some(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Place = Option<(u32, Option<u32>)>;

    /// Looks at the character marked by a caret in the second line.
    fn at(lines: &str) -> Option<(String, Target)> {
        let (text, marker) = lines.split_once('\n').unwrap();
        let text: Vec<char> = text.chars().collect();
        let known = ["src/app.rs", "/a b/c (1).txt", "Makefile", "x.py", "notes."];
        let exists = |name: &str| known.contains(&name).then(|| PathBuf::from(name));
        let (target, range) = find(&text, marker.find('^').unwrap(), &exists)?;
        Some((text[range].iter().collect(), target))
    }

    fn web(lines: &str) -> Option<String> {
        let (text, target) = at(lines)?;
        assert_eq!(target, Target::Web(text.clone()));
        Some(text)
    }

    fn file(lines: &str) -> Option<(String, String, Place)> {
        match at(lines)? {
            (text, Target::File(path, position)) => {
                let position = position.map(|p| (p.line, p.column));
                Some((text, path.to_string_lossy().into_owned(), position))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn addresses_end_where_a_reader_would_end_them() {
        let web = |s| web(s).unwrap();
        assert_eq!(
            web("see https://a.de/b?c=d#e.\n        ^"),
            "https://a.de/b?c=d#e"
        );
        assert_eq!(web("(http://localhost:3000)\n ^"), "http://localhost:3000");
        assert_eq!(web("https://a.de/x_(y), z\n^"), "https://a.de/x_(y)");
        assert_eq!(web("[a](https://a.de/b) c\n        ^"), "https://a.de/b");
        assert_eq!(web("[https://a.de](https://a.de)\n  ^"), "https://a.de");
        assert_eq!(web("│https://a.de/ä│\n   ^"), "https://a.de/ä");
        assert_eq!(web("'HTTPS://a.de','x'\n   ^"), "HTTPS://a.de");
        assert_eq!(web("mailto:a@b.de!\n^"), "mailto:a@b.de");
        let nested = "https://web.archive.org/web/2020/https://a.de/";
        assert_eq!(web(&format!("{nested}\n{:40}^", "")), nested);
    }

    #[test]
    fn other_text_is_no_address() {
        assert_eq!(at("see https://a.de now\n ^"), None);
        assert_eq!(at("see https://a.de now\n                 ^"), None);
        assert_eq!(at("https:// and more\n  ^"), None);
        assert_eq!(at("ssh://a.de javascript:x\n  ^"), None);
        assert_eq!(at("https://a.de.\n            ^"), None);
    }

    #[test]
    fn schemes_that_start_apps_are_ignored() {
        assert_eq!(address_target("x-apple.systempreferences:com.apple"), None);
        assert_eq!(address_target("ssh://a.de"), None);
        assert_eq!(address_target("file://elsewhere/usr/bin"), None);
        assert_eq!(address_target("file:///no/such/file"), None);
        let bin = Some(Target::File("/usr/bin".into(), None));
        assert_eq!(address_target("file:///usr/b%69n"), bin);
        assert_eq!(address_target("file://localhost/usr/bin"), bin);
    }

    #[test]
    fn files_with_line_numbers() {
        let app = |text: &str, position| Some((text.into(), "src/app.rs".into(), position));
        assert_eq!(file("in src/app.rs.\n     ^"), app("src/app.rs", None));
        assert_eq!(
            file("  --> src/app.rs:12:5\n         ^"),
            app("src/app.rs:12:5", Some((12, Some(5))))
        );
        assert_eq!(
            file("  --> src/app.rs:12:5\n                   ^"),
            app("src/app.rs:12:5", Some((12, Some(5))))
        );
        assert_eq!(
            file("src/app.rs:7:let x = 1;\n^"),
            app("src/app.rs:7", Some((7, None)))
        );
        assert_eq!(
            file("src/app.rs(3,14): error\n^"),
            app("src/app.rs(3,14)", Some((3, Some(14))))
        );
        assert_eq!(
            file("  File \"x.py\", line 9, in y\n        ^"),
            Some(("x.py".into(), "x.py".into(), Some((9, None))))
        );
        assert_eq!(file("src/app.rs:0\n^"), app("src/app.rs", None));
    }

    #[test]
    fn file_names_may_contain_spaces_and_brackets() {
        let long = "/a b/c (1).txt";
        let found = Some((long.to_string(), long.to_string(), None));
        assert_eq!(file(&format!("open {long} now\n         ^")), found);
        assert_eq!(file(&format!("open '{long}'\n             ^")), found);
        assert_eq!(file("make Makefile\n ^"), None);
        assert_eq!(file("a 12:30 b\n   ^"), None);
    }

    #[test]
    fn file_names_count_from_the_directory() {
        let here = [PathBuf::from("/usr"), PathBuf::from("/System")];
        let find = |name: &str| find_file(name, &here);
        let named = |text| named_file(text, Path::new("/usr"));
        let place = Some(Position {
            line: 12,
            column: None,
        });
        let env = Target::File("/usr/bin/env".into(), place);
        assert_eq!(named("bin/env:12"), Some(env));
        assert_eq!((named("bin/env -i"), named("ls")), (None, None));
        assert_eq!((named(""), named("  ")), (None, None));
        assert_eq!(find("bin/env"), Some("/usr/bin/env".into()));
        assert_eq!(find("b/bin/env"), Some("/usr/bin/env".into()));
        assert_eq!(find("Library/Fonts"), Some("/System/Library/Fonts".into()));
        assert_eq!(find("/bin"), Some("/bin".into()));
        assert_eq!(
            find("/Library/Application\\ Support"),
            Some("/Library/Application Support".into())
        );
        assert_eq!(find("nothing"), None);
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        assert_eq!(find("~/Library"), Some(home.join("Library")));
    }

    #[test]
    fn nothing_gets_started() {
        let folder = std::env::temp_dir().join(format!("crust-links-{}", std::process::id()));
        fs::create_dir_all(folder.join("Evil.app/Contents")).unwrap();
        let way = |name: &str, content: &[u8]| {
            fs::write(folder.join(name), content).unwrap();
            super::way(&folder.join(name))
        };
        assert_eq!(way("a.rs", b"fn main() {}"), Way::Edit);
        assert_eq!(way("run.command", b"#!/bin/sh\n"), Way::Edit);
        assert_eq!(way("Makefile", b""), Way::Edit);
        assert_eq!(way("a.png", b"\x89PNG\0"), Way::Open);
        assert_eq!(way("a.inetloc", b"<plist>"), Way::Show);
        assert_eq!(way("a.webloc", b"<plist>"), Way::Show);
        assert_eq!(way("a.dmg", b"\0\0"), Way::Show);
        assert_eq!(way("program", b"\xcf\xfa\xed\xfe\0"), Way::Show);
        assert_eq!(super::way(&folder), Way::Open);
        assert_eq!(super::way(&folder.join("Evil.app")), Way::Show);
        assert_eq!(super::way(Path::new("/dev/null")), Way::Show);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn editors_are_told_the_line() {
        let position = Position {
            line: 12,
            column: None,
        };
        let app = Path::new("/Applications/IDEA.app");
        let command = jump(
            "com.jetbrains.intellij",
            app,
            Path::new("/a b.rs"),
            position,
        )
        .unwrap();
        let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy()).collect();
        assert_eq!(
            args,
            [
                "-na",
                "/Applications/IDEA.app",
                "--args",
                "--line",
                "12",
                "--column",
                "1",
                "/a b.rs"
            ]
        );
        assert!(jump("com.apple.TextEdit", app, Path::new("/a"), position).is_none());
    }

    #[test]
    fn several_addresses_without_a_space_are_told_apart() {
        let list = "https://a.de:1,https://b.de:1;http://c.de";
        let markdown = "[https://a.de/b](https://a.de)";
        let nested = "https://a.de/?b=(https://b.de,https://c.de)";
        for (text, place, wanted) in [
            (list, 1, Some("https://a.de:1")),
            (list, 14, None),
            (list, 15, Some("https://b.de:1")),
            (list, 40, Some("http://c.de")),
            (markdown, 3, Some("https://a.de/b")),
            (markdown, 16, None),
            (markdown, 20, Some("https://a.de")),
            ("https://,https://a.de", 10, Some("https://a.de")),
            // These belong to the address around them.
            (nested, 20, Some(nested)),
            (nested, 35, Some(nested)),
        ] {
            let found = web(&format!("{text}\n{:place$}^", ""));
            assert_eq!(found.as_deref(), wanted, "{text} at {place}");
        }
    }

    /// The text on a screen around its first cell.
    fn excerpt(text: &str) -> Excerpt {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{Config, test::TermSize};
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
        let mut term = Term::new(Config::default(), &TermSize::new(60, 2), VoidListener);
        Processor::<StdSyncHandler>::new().advance(&mut term, text.as_bytes());
        Excerpt::new(&term, Point::new(Line(0), Column(0))).unwrap()
    }

    #[test]
    fn what_is_on_another_computer_is_no_file_of_this_one() {
        let attached = "\x1b]8;;file:///usr/bin\x1b\\bin\x1b]8;;\x1b\\";
        let here = [PathBuf::from("/usr")];
        for text in ["/usr/bin", "bin", "file:///usr/bin", attached] {
            let target = excerpt(text).link(Some(&here)).map(|l| l.target);
            assert_eq!(target, Some(Target::File("/usr/bin".into(), None)));
            assert_eq!(excerpt(text).link(None), None, "{text}");
        }
        let target = excerpt("https://a.de").link(None).map(|l| l.target);
        assert_eq!(target, Some(Target::Web("https://a.de".into())));
    }

    #[test]
    fn letters_with_marks_are_read_as_a_whole() {
        let folder = std::env::temp_dir().join(format!("crust-marks-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        // The way the system itself writes them.
        let name = "fu\u{308}r.txt";
        fs::write(folder.join(name), "").unwrap();
        fs::write(folder.join("fur.txt"), "").unwrap();
        let find = |text: &str| excerpt(text).link(Some(std::slice::from_ref(&folder)));
        let link = find(&format!("{name}:12 a")).unwrap();
        let place = Some(Position {
            line: 12,
            column: None,
        });
        assert_eq!(link.target, Target::File(folder.join(name), place));
        let cells = (link.start.column.0, link.end.column.0);
        assert_eq!(cells, (0, "für.txt:12".chars().count() - 1));
        let plain = find("fur.txt").unwrap().target;
        assert_eq!(plain, Target::File(folder.join("fur.txt"), None));
        fs::remove_dir_all(&folder).unwrap();

        let web = |text: &str| excerpt(text).link(None).unwrap().target;
        assert_eq!(
            web("https://a.de/u\u{308}/b c"),
            Target::Web("https://a.de/u\u{308}/b".into())
        );
        // Nobody sees that one, and it is not meant.
        let cut = "https://a.de/b\u{200b} c";
        assert_eq!(web(cut), Target::Web("https://a.de/b".into()));
    }
}
