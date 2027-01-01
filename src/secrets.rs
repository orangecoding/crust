//! Blacks out passwords and keys before anything is sent to an assistant.
//!
//! Nobody can recognize every secret. This looks for names that say what they are, for the forms
//! well-known services give their keys, and for long random strings. When in doubt it is a secret,
//! because a word too few in a question does less harm than a password too many.

use std::ops::Range;

/// Stands in for a secret. Always the same, so that not even the length gets out.
pub const BLACK: &str = "██████";

/// Returns the text without secrets, and how many there were.
pub fn black_out(text: &str) -> (String, usize) {
    let (text, places) = black_out_ends(text, usize::MAX, 0);
    (text, places.len())
}

/// The same for a long text of which only so many of the first and the last lines are needed. What
/// is between them counts if it belongs to a secret of several lines, but it may keep its own.
/// Returns where in the new text something stands in for a secret.
pub fn black_out_ends(text: &str, first: usize, last: usize) -> (String, Vec<usize>) {
    let mut found = Vec::new();
    private_keys(text, &mut found);
    headless_keys(text, &mut found);
    cluster_secrets(text, &mut found);
    netrc(text, &mut found);
    // A key of many lines becomes a single one, and then more of them are among the first or the
    // last ones.
    let inside = found.iter().map(|r| text[r.clone()].matches('\n').count());
    let inside: usize = inside.sum();
    let (first, last) = (first.saturating_add(inside), last.saturating_add(inside));
    let middle = first..text.lines().count().saturating_sub(last);
    let mut start = 0;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        if middle.contains(&i) {
            start += line.len();
            continue;
        }
        let mut here = Vec::new();
        let plain = line.trim_end();
        named(plain, &mut here);
        options(plain, SHELLS, &mut here);
        addresses(plain, &mut here);
        tags(plain, &mut here);
        known_forms(plain, &mut here);
        found.extend(here.into_iter().map(|r| start + r.start..start + r.end));
        start += line.len();
    }
    found.retain(|r| !r.is_empty());
    found.sort_by_key(|r| (r.start, r.end));
    let mut all: Vec<Range<usize>> = Vec::new();
    for range in found {
        match all.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => all.push(range),
        }
    }
    let mut result = String::new();
    let mut places = Vec::new();
    let mut from = 0;
    for range in &all {
        result.push_str(&text[from..range.start]);
        places.push(result.len());
        result.push_str(BLACK);
        from = range.end;
    }
    result.push_str(&text[from..]);
    (result, places)
}

/// What is between the lines around a private key.
fn private_keys(text: &str, found: &mut Vec<Range<usize>>) {
    let mut from = 0;
    while let Some(at) = text[from..].find("-----BEGIN ") {
        let begin = from + at + 11;
        let Some(length) = text[begin..].find("-----") else {
            return;
        };
        let start = begin + length + 5;
        if text[begin..begin + length].contains("PRIVATE KEY") {
            let end = text[start..].find("-----END ");
            let end = end.map_or(text.len(), |e| start + e);
            // The line breaks stay.
            let inside = &text[start..end];
            let left = inside.len() - inside.trim_start().len();
            found.push(start + left..(start + inside.trim_end().len()).max(start + left));
            from = end;
        } else {
            from = start;
        }
    }
}

/// The lines of a private key that began further up than the text does.
fn headless_keys(text: &str, found: &mut Vec<Range<usize>>) {
    for (end, sign) in text.match_indices("-----END ") {
        let label = text[end + sign.len()..].split("-----").next();
        if !label.is_some_and(|l| l.contains("PRIVATE KEY")) {
            continue;
        }
        let before = &text[..end];
        let last = before.rfind(sign).unwrap_or(0);
        if before[last..].contains("-----BEGIN ") {
            continue;
        }
        // In a string all of it can be on one line.
        let outside = |c: char| c.is_whitespace() || "\"'".contains(c);
        let mut start = before.trim_end_matches(|c| !outside(c)).len();
        let mut at = before.rfind('\n').map_or(0, |i| i + 1);
        for line in before[..at].lines().rev() {
            let inside = line.trim().trim_start_matches(['-', '>', '|', ' ']);
            let is_part = |c: char| c.is_ascii_alphanumeric() || "+/=".contains(c);
            if inside.is_empty() || !inside.chars().all(is_part) {
                break;
            }
            at = before[..at].trim_end_matches(['\r', '\n']).len() - line.len();
            start = at + line.len() - line.trim_start().len();
        }
        found.push(start..start + text[start..end].trim_end().len());
    }
}

/// The values of a Kubernetes Secret, which are encoded but not encrypted. Its keys can have any
/// name.
fn cluster_secrets(text: &str, found: &mut Vec<Range<usize>>) {
    if !["data", "stringData", "kind"]
        .iter()
        .any(|w| text.contains(w))
    {
        return;
    }
    let bare = |l: &str| -> String {
        let is_part = |c: &char| !c.is_whitespace() && *c != '\\';
        l.chars().filter(is_part).collect()
    };
    let is_secret = |l: &str| bare(l).contains(r#""kind":"Secret""#);
    let indent = |l: &str| l.len() - l.trim_start().len();
    let (mut has_kind, mut has_secret) = (false, false);
    // The block, and whether everything in it is a secret. The text can begin in the middle of one.
    let mut block: Option<(usize, bool)> = None;
    for line in text.lines().filter(|l| l.contains("kind")) {
        let own = bare(line).replace(['"', '\'', ',', '-'], "");
        has_kind |= own.starts_with("kind:") || bare(line).contains(r#""kind":"#);
        has_secret |= own == "kind:Secret" || is_secret(line);
        if own == "kind:Secret" && block.is_none() {
            block = Some((indent(line), true));
        }
    }
    // Without any kind the part that names it may be missing.
    if has_kind && !has_secret {
        return;
    }
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if line.contains('{') && (is_secret(line) || !has_kind) {
            let mut here = Vec::new();
            secret_in_line(line.trim_end(), has_kind, &mut here);
            found.extend(here.into_iter().map(|r| start + r.start..start + r.end));
        }
        let inside = line.trim();
        let indent = indent(line);
        if let Some((outer, is_sure)) = block
            && indent > outer
            && !inside.is_empty()
        {
            let value = match inside.split_once(": ") {
                Some((_, value)) => value.trim().trim_end_matches(','),
                None => inside,
            };
            let at = start + line.rfind(value).unwrap_or(0);
            let text = value.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
            // Without quotes it can also be a number or a short word.
            let is_long = value.len() >= 8 && !value.chars().all(|c| c.is_ascii_digit());
            let is_value = is_sure
                || text.is_some_and(|t| is_encoded(t, true))
                || is_long && is_encoded(value, true);
            if !value.ends_with(':') && is_value {
                found.push(at..at + value.len());
            }
        } else if !inside.is_empty() {
            let key = inside.trim_start_matches("- ");
            let key = key.replace(['"', '\'', ' '], "");
            let opens = ["data:", "stringData:", "data:{", "stringData:{"];
            // Many services begin their answers with `data`, and other files have it as well.
            let is_sure = has_kind || key.starts_with("stringData");
            block = opens.contains(&key.as_str()).then_some((indent, is_sure));
        }
        start += line.len();
    }
}

/// The same in JSON on a single line, which can also be a string in other JSON. If nobody has named
/// a kind, only what looks like the value of a Secret is one.
fn secret_in_line(line: &str, is_sure: bool, found: &mut Vec<Range<usize>>) {
    for key in ["data", "stringData"] {
        for (at, _) in line.match_indices(key) {
            let Some(before) = line[..at].strip_suffix('"') else {
                continue;
            };
            let level = before.len() - before.trim_end_matches('\\').len();
            let at = before.len() - level;
            let mut json = Json { line, at, level };
            let is_it = json.string().is_some_and(|k| &line[k] == key);
            if !is_it || !json.takes(':') || !json.takes('{') {
                continue;
            }
            let (values, is_read) = json.values();
            if is_sure && !is_read {
                // Whatever this is, it belongs to a Secret.
                let last = line.rfind('}').filter(|end| *end >= json.at);
                let end = last.map_or(line.len(), |end| end + 1);
                found.push(line.find('{').unwrap_or(0)..end);
                return;
            }
            let is_value =
                |r: &Range<usize>| is_sure || is_encoded(&line[r.clone()], r.end < line.len());
            found.extend(values.into_iter().filter(is_value));
        }
    }
}

/// Whether it can be a value of a Secret, or the beginning of one.
fn is_encoded(value: &str, is_complete: bool) -> bool {
    let is_part = |c: char| c.is_ascii_alphanumeric() || "+/=".contains(c);
    let is_whole = !is_complete || value.len() % 4 == 0;
    !value.is_empty() && is_whole && value.chars().all(is_part)
}

/// Reads JSON on a single line, piece by piece.
struct Json<'a> {
    line: &'a str,
    at: usize,
    /// How many backslashes are in front of its quotes.
    level: usize,
}

impl Json<'_> {
    /// Goes on behind a sign, if that comes next.
    fn takes(&mut self, sign: char) -> bool {
        let rest = self.line[self.at..].trim_start().strip_prefix(sign);
        if let Some(rest) = rest {
            self.at = self.line.len() - rest.len();
        }
        rest.is_some()
    }

    /// What is in the quotes that come next. The line can end before the string does.
    fn string(&mut self) -> Option<Range<usize>> {
        let rest = self.line[self.at..].trim_start();
        let quote = rest.trim_start_matches('\\');
        let inside = quote.strip_prefix('"')?;
        if rest.len() - quote.len() != self.level {
            return None;
        }
        let start = self.line.len() - inside.len();
        let end = string_end(inside, '"', self.level).map(|end| start + end);
        self.at = end.map_or(self.line.len(), |end| {
            // The second quote can have fewer backslashes than the first one.
            let quote = self.line[end..].trim_start_matches('\\');
            self.line.len() - quote.len() + 1
        });
        Some(start..end.unwrap_or(self.line.len()))
    }

    /// The values of an object, and whether all of it was understood. In a Secret they are strings.
    fn values(&mut self) -> (Vec<Range<usize>>, bool) {
        let mut values = Vec::new();
        while !self.takes('}') {
            if self.string().is_none() || !self.takes(':') {
                return (values, false);
            }
            values.extend(self.string());
            if !self.takes(',') && !self.line[self.at..].trim_start().starts_with('}') {
                return (values, false);
            }
        }
        (values, true)
    }
}

/// Where a string ends, without its second quote. `level` is how many backslashes are in front of
/// the first one, as in JSON that is a string in other JSON.
fn string_end(text: &str, quote: char, level: usize) -> Option<usize> {
    let mut slashes = 0;
    let mut from = 0;
    for (i, c) in text.char_indices() {
        if c == quote && i >= from {
            // The shell has no other way to put a quote in quotes.
            if level == 0 && text[i..].starts_with(r"'\''") {
                from = i + 4;
            } else if slashes < level || (slashes - level).is_multiple_of(2 * level + 2) {
                return Some(i - slashes.min(level));
            }
        }
        slashes = if c == '\\' { slashes + 1 } else { 0 };
    }
    None
}

/// The passwords in a .netrc, on one line or on several. The same words mean nothing anywhere else.
fn netrc(text: &str, found: &mut Vec<Range<usize>>) {
    if !text.contains("machine ") {
        return;
    }
    let (mut machine, mut login) = (false, false);
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let words = words(line);
        for pair in words.chunks(2) {
            let value = pair.get(1).cloned();
            match &line[pair[0].clone()] {
                "machine" => (machine, login) = (value.is_some(), false),
                "login" => login = machine && value.is_some(),
                "account" => {}
                "password" if login => {
                    found.extend(value.map(|v| start + v.start..start + v.end));
                }
                _ => {
                    (machine, login) = (false, false);
                    break;
                }
            }
        }
        start += line.len();
    }
}

/// How sure a name makes that a secret follows.
#[derive(Clone, Copy, PartialEq)]
enum Hint {
    None,
    /// It is also used for harmless things.
    Weak,
    Sure,
}

fn hint(name: &str) -> Hint {
    let plain: String = name.chars().filter(|c| c.is_alphanumeric()).collect();
    let lower = plain.to_lowercase();
    // Not the secret itself, but where it is or how it is made.
    let about = [
        "name", "ref", "file", "path", "dir", "count", "type", "length", "ttl", "expires",
        "expiry", "policy", "url", "endpoint", "enabled",
    ];
    if about.iter().any(|a| lower.ends_with(a)) || ["pwd", "oldpwd"].contains(&lower.as_str()) {
        return Hint::None;
    }
    let sure = [
        "password",
        "passwd",
        "passphrase",
        "passwort",
        "secret",
        "apikey",
        "accesskey",
        "privatekey",
        "credential",
        "authorization",
        "authtoken",
        "accesstoken",
        "refreshtoken",
        "bearer",
        "sessionid",
        "signature",
    ];
    if sure.iter().any(|s| lower.contains(s))
        || ["auth", "cookie", "setcookie", "pass", "pw", "sig", "psk"].contains(&lower.as_str())
        || lower.ends_with("pwd")
        || name.to_lowercase().ends_with("_pass")
    {
        return Hint::Sure;
    }
    let harmless = ["public", "primary", "foreign", "sort", "partition", "cache"];
    let is_key = name.to_lowercase().ends_with("_key")
        || name.to_lowercase().ends_with("-key")
        || name.ends_with("Key");
    if lower.contains("token") || is_key && !harmless.iter().any(|h| lower.contains(h)) {
        return Hint::Weak;
    }
    Hint::None
}

/// `NAME=value`, `name: value` and `"name": "value"`, and in PHP `'name' => 'value'` and
/// `define('NAME', 'value')`.
fn named(line: &str, found: &mut Vec<Range<usize>>) {
    for (at, sign) in line.char_indices().filter(|(_, c)| "=:,".contains(*c)) {
        let before = line[..at].trim_end();
        // JSON in a string has a backslash in front of its quotes.
        let quoted = before.strip_suffix(['"', '\'']);
        let before = quoted.map_or(before, |b| b.trim_end_matches('\\'));
        let is_part = |c: char| c.is_alphanumeric() || "_-.".contains(c);
        let start = before.trim_end_matches(is_part).len();
        let is_call = || {
            let open = line[..start].strip_suffix(['"', '\'']);
            open.is_some_and(|o| o.trim_end().ends_with('('))
        };
        if sign == ',' && (quoted.is_none() || !is_call()) {
            continue;
        }
        let rest = &line[at + 1..];
        let name = before[start..].trim_start_matches('-');
        // The folder in a shell, but a password in an address or a connection string.
        let is_pwd = name.eq_ignore_ascii_case("pwd")
            && sign == '='
            && !rest.starts_with(char::is_whitespace);
        let hint = if is_pwd { Hint::Sure } else { hint(name) };
        if hint == Hint::None {
            continue;
        }
        let arrow = rest.strip_prefix('>').filter(|_| sign == '=');
        let rest = arrow.unwrap_or(rest);
        // `://`, `::`, `==` and `:=` mean something else.
        if rest.starts_with(['/', ':', '=']) {
            continue;
        }
        let value = rest.trim_start();
        let from = line.len() - value.len();
        // Everything below or behind it belongs to such a header, whatever is in it.
        let short = name.to_lowercase();
        let is_header = sign == ':'
            && ["authorization", "cookie"]
                .iter()
                .any(|w| short.ends_with(w));
        // In a configuration a value goes on until the end of the line.
        let is_first = line[..start].chars().all(|c| " \t-\"'{".contains(c));
        let level = value.len() - value.trim_start_matches('\\').len();
        let quote = value[level..].chars().next();
        let quote = quote.filter(|c| "\"'".contains(*c));
        // Without one it is code.
        if quote.is_none() && (sign == ',' || arrow.is_some()) {
            continue;
        }
        let (skip, length) = if let Some(quote) = quote {
            let inside = &value[level + 1..];
            let end = string_end(inside, quote, level);
            (level + 1, end.unwrap_or(inside.len()))
        } else if is_header {
            (0, value.find(['"', '\'']).unwrap_or(value.len()))
        } else if sign == ':' && is_first {
            (0, value.trim_end_matches(',').len())
        } else {
            let ends = |c: char| c.is_whitespace() || "\"',;&)".contains(c);
            (0, value.find(ends).unwrap_or(value.len()))
        };
        let text = &value[skip..skip + length];
        if is_pwd && text.starts_with(['/', '~']) {
            continue;
        }
        if is_harmless(text, hint, sign == ':' && !is_first && quote.is_none()) {
            continue;
        }
        found.push(from + skip..from + skip + length);
    }
}

/// `in_prose` means that it can as well be a sentence, such as "unexpected token: foo".
fn is_harmless(value: &str, hint: Hint, in_prose: bool) -> bool {
    let words = [
        "true", "false", "null", "nil", "none", "yes", "no", "{}", "[]", "{", "[", "|", ">", "-",
        BLACK,
    ];
    if value.is_empty() || words.contains(&value.to_lowercase().as_str()) {
        return true;
    }
    // Only the name of a variable. What some hashes begin with looks similar.
    let mut start = value.chars();
    if start.next() == Some('$')
        && start
            .next()
            .is_some_and(|c| c.is_alphabetic() || "_{(".contains(c))
    {
        return true;
    }
    let digits = value.chars().filter(char::is_ascii_digit).count();
    hint == Hint::Weak && (digits == value.len() || in_prose && (digits == 0 || value.len() < 8))
}

/// The words of a command. What is in quotes belongs together, but an apostrophe is no quote.
fn words(line: &str) -> Vec<Range<usize>> {
    let mut words: Vec<Range<usize>> = Vec::new();
    let mut start = None;
    let mut at = 0;
    while let Some(c) = line[at..].chars().next() {
        let next = at + c.len_utf8();
        if c.is_whitespace() {
            words.extend(start.take().map(|s| s..at));
            at = next;
            continue;
        }
        let before = &line[*start.get_or_insert(at)..at];
        let opens = before.starts_with('-') || !before.ends_with(char::is_alphanumeric);
        at = match c {
            '\\' => next + line[next..].chars().next().map_or(0, char::len_utf8),
            '"' | '\'' if opens => next + string_end(&line[next..], c, 0).map_or(0, |end| end + 1),
            _ => next,
        };
    }
    words.extend(start.map(|s| s..line.len()));
    words
}

/// A word without its quotes. All of it if something follows them, as in `"$USER"123`.
fn unquoted(line: &str, word: Range<usize>) -> Range<usize> {
    let inside = in_quotes(line, word.clone());
    let rest = line.get(inside.end + 1..word.end).unwrap_or_default();
    match rest.contains(char::is_alphanumeric) {
        true => word,
        false => inside,
    }
}

/// What is in the quotes of a word. If there is no second one, it goes on in the next line.
fn in_quotes(line: &str, word: Range<usize>) -> Range<usize> {
    let text = &line[word.clone()];
    match text.chars().next().filter(|c| "\"'".contains(*c)) {
        Some(quote) => {
            let end = text.rfind(quote).filter(|end| *end > 0);
            word.start + 1..end.map_or(line.len(), |end| word.start + end)
        }
        None => word,
    }
}

/// How many shells can be inside of each other in one command. Somewhere this has to end, because a
/// long line of JSON looks like many thousands of them.
const SHELLS: usize = 3;

/// `--password value`, and the short ones of some programs.
fn options(line: &str, shells: usize, found: &mut Vec<Range<usize>>) {
    let words = words(line);
    let runs = |names: &[&str]| {
        let mut all = words.iter().map(|w| &line[w.clone()]);
        all.any(|w| names.contains(&w.rsplit('/').next().unwrap_or(w)))
    };
    let mysql = runs(&["mysql", "mysqldump", "mysqladmin", "mariadb"]);
    let mongo = runs(&[
        "mongo",
        "mongosh",
        "mongodump",
        "mongorestore",
        "mongoexport",
        "mongoimport",
    ]);
    let sshpass = runs(&["sshpass"]);
    let login = runs(&["login"]) && runs(&["docker", "podman", "helm", "oc", "az"]);
    let redis = runs(&["redis-cli"]);
    let curl = runs(&["curl"]);
    for (i, word) in words.iter().enumerate() {
        let text = &line[word.clone()];
        if shells > 0
            && text.contains(char::is_whitespace)
            && let Some(quote) = text.find(['"', '\''])
        {
            // It can be a command for another shell.
            let inside = in_quotes(line, word.start + quote..word.end);
            let mut here = Vec::new();
            options(&line[inside.clone()], shells - 1, &mut here);
            let start = inside.start;
            found.extend(here.into_iter().map(|r| start + r.start..start + r.end));
        }
        let next = words.get(i + 1).cloned();
        let next = next.filter(|n| !line[n.clone()].starts_with('-'));
        let next = next.map(|n| unquoted(line, n));
        let short = text.strip_prefix("-p").filter(|p| !p.is_empty());
        if (mysql || sshpass) && short.is_some() {
            found.push(unquoted(line, word.start + 2..word.end));
        } else if (sshpass || login || mongo) && text == "-p"
            || redis && text == "-a"
            || text.starts_with("--") && !text.contains('=') && hint(text) == Hint::Sure
            || text == "--token"
        {
            found.extend(next);
        } else if curl
            && let Some(start) = curl_user(text)
            && let Some(user) = match start {
                0 => next,
                _ => Some(unquoted(line, word.start + start..word.end)),
            }
            && let Some((name, _)) = line[user.clone()].split_once(':')
        {
            found.push(unquoted(line, user.start + name.len() + 1..user.end));
        }
    }
}

/// Where the user and the password begin in an option of curl. 0 if they are the next word.
fn curl_user(option: &str) -> Option<usize> {
    for name in ["--user", "--proxy-user"] {
        match option.strip_prefix(name) {
            Some("") => return Some(0),
            Some(rest) if rest.starts_with('=') => return Some(name.len() + 1),
            _ => {}
        }
    }
    // Short ones without a value can be in front of it, as in `-sSu`.
    let letters = option.strip_prefix('-')?;
    let end = letters.find(|c| !"#012346BGIJLMNORSVZafgijklnpqsv".contains(c))?;
    let is_last = end + 1 == letters.len();
    letters[end..]
        .starts_with(['u', 'U'])
        .then_some(if is_last { 0 } else { end + 2 })
}

/// `https://user:password@host`.
fn addresses(line: &str, found: &mut Vec<Range<usize>>) {
    for (at, _) in line.match_indices("://") {
        let start = at + 3;
        // Whoever knows such an address can write into the channel.
        if let Some(path) = line[start..].strip_prefix("hooks.slack.com/")
            && let Some((kind, rest)) = path.split_once('/')
        {
            let ends = |c: char| c.is_whitespace() || "\"'<>)".contains(c);
            let from = line.len() - rest.len();
            if !kind.contains(ends) {
                found.push(from..from + rest.find(ends).unwrap_or(rest.len()));
            }
        }
        let ends = |c: char| c.is_whitespace() || "/?#\"'<>".contains(c);
        let end = line[start..].find(ends).map_or(line.len(), |e| start + e);
        let Some(length) = line[start..end].rfind('@') else {
            continue;
        };
        let user = &line[start..start + length];
        match user.find(':') {
            Some(colon) => found.push(start + colon + 1..start + length),
            // Some services take a key for a name.
            None if length >= 20 => found.push(start..start + length),
            None => {}
        }
    }
}

/// `<password>value</password>`.
fn tags(line: &str, found: &mut Vec<Range<usize>>) {
    for (end, _) in line.match_indices("</") {
        let name = &line[end + 2..];
        let is_part = |c: char| c.is_alphanumeric() || "_-.:".contains(c);
        let name = &name[..name.find(|c| !is_part(c)).unwrap_or(name.len())];
        let hint = hint(name);
        if hint == Hint::None {
            continue;
        }
        let open = line[..end].rfind(&format!("<{name}"));
        let Some(start) = open.and_then(|o| Some(o + line[o..end].find('>')? + 1)) else {
            continue;
        };
        if !is_harmless(&line[start..end], hint, false) {
            found.push(start..end);
        }
    }
}

/// What the keys of well-known services begin with, and how long they are at least.
const PREFIXES: [(&str, usize); 34] = [
    ("sk-", 20),
    ("sk_live_", 16),
    ("sk_test_", 16),
    ("rk_live_", 16),
    ("whsec_", 16),
    ("ghp_", 20),
    ("gho_", 20),
    ("ghu_", 20),
    ("ghs_", 20),
    ("ghr_", 20),
    ("github_pat_", 20),
    ("glpat-", 16),
    ("gldt-", 16),
    ("xoxa-", 15),
    ("xoxb-", 15),
    ("xoxe-", 15),
    ("xoxp-", 15),
    ("xoxr-", 15),
    ("xoxs-", 15),
    ("xapp-", 15),
    ("AKIA", 16),
    ("ASIA", 16),
    ("AIza", 30),
    ("ya29", 20),
    ("npm_", 24),
    ("pypi-", 24),
    ("hf_", 20),
    ("dop_v1_", 20),
    ("shpat_", 20),
    ("dckr_pat_", 16),
    ("figd_", 16),
    ("lin_api_", 16),
    ("tok_", 12),
    ("AGE-SECRET-KEY-", 20),
];

fn known_forms(line: &str, found: &mut Vec<Range<usize>>) {
    let runs = |inside: fn(char) -> bool| {
        let mut runs: Vec<Range<usize>> = Vec::new();
        for (i, c) in line.char_indices().filter(|(_, c)| inside(*c)) {
            match runs.last_mut() {
                Some(last) if last.end == i => last.end += c.len_utf8(),
                _ => runs.push(i..i + c.len_utf8()),
            }
        }
        runs
    };
    for run in runs(|c| c.is_ascii_alphanumeric() || "_-.".contains(c)) {
        let text = &line[run.clone()];
        let has_digit = text.contains(|c: char| c.is_ascii_digit());
        let known =
            |(prefix, least): &(&str, usize)| text.starts_with(prefix) && text.len() >= *least;
        // Header, content and signature, all of them encoded JSON at first.
        let is_jwt = text.starts_with("eyJ") && text.matches('.').count() == 2 && text.len() > 40;
        // Short tokens of Vault can do without a digit.
        let is_vault = text.starts_with("hvs.") && text.len() >= 24;
        if is_jwt || is_vault || has_digit && PREFIXES.iter().any(known) {
            found.push(run);
        }
    }
    for run in runs(|c| c.is_ascii_alphanumeric() || "_-+/=".contains(c)) {
        let text = &line[run.clone()];
        let count = |is: fn(&char) -> bool| text.chars().filter(is).count();
        let is_random = text.len() >= 32
            && count(char::is_ascii_uppercase) >= 3
            && count(char::is_ascii_lowercase) >= 3
            && count(char::is_ascii_digit) >= 3
            && count(|c| "_-/".contains(*c)) <= 2;
        // The only ones with an equals sign in the middle.
        let atlassian = text.find("ATATT").filter(|at| text.len() - at >= 20);
        if is_random {
            found.push(run);
        } else if let Some(at) = atlassian {
            found.push(run.start + at..run.end);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Black out what is in brackets, and nothing else.
    fn check(marked: &str) {
        let text = marked.replace(['⟦', '⟧'], "");
        let mut wanted = String::new();
        let mut rest = marked;
        while let Some((before, after)) = rest.split_once('⟦') {
            let (_, after) = after.split_once('⟧').unwrap();
            wanted += before;
            wanted += BLACK;
            rest = after;
        }
        wanted += rest;
        let count = marked.matches('⟦').count();
        assert_eq!(black_out(&text), (wanted, count), "{text}");
    }

    #[test]
    fn names_tell_what_is_secret() {
        for line in [
            "API_TOKEN=⟦tok_example_51c09e⟧",
            "export DB_PASSWORD='⟦two words⟧' DEBUG=1",
            "password: ⟦correct horse battery⟧",
            "  \"clientSecret\": \"⟦abc⟧\",",
            "login with password=⟦hunter2⟧, then go on",
            "Authorization: ⟦Bearer abc.def⟧",
            "curl -H \"Authorization: ⟦Basic dXNlcjpwYXNz⟧\" https://example.com",
            "curl -u me:⟦geheim⟧ https://example.com",
            "https://example.com/?user=me&token=⟦a1b2c3d4⟧&page=2",
            "//registry.npmjs.org/:_authToken=⟦0a1b2c⟧",
            "ENCRYPTION_KEY=⟦0a1b2c⟧",
            "mysql -u root -p⟦geheim⟧ shop",
            "sshpass -p ⟦geheim⟧ ssh web1",
            "docker login -u me -p ⟦geheim⟧",
            "vault login --token ⟦abc⟧",
            "psql --password ⟦abc⟧ shop",
            "PASSWORD=⟦$2b$10$abcdefghijk⟧",
        ] {
            check(line);
        }
    }

    #[test]
    fn harmless_text_stays() {
        for line in [
            "PWD=/Users/me/dev",
            "max_tokens=4096, tokens: 123",
            "error: unexpected token: foo",
            "password: null",
            "secretName: web-tls",
            "TOKEN_FILE=/run/token",
            "password=$DB_PASSWORD",
            "let key = map.get(&token)?;",
            "primary_key: id",
            "commit c92a509f4ec1f8f3f0c4b1e0a2d3c4b5a6978869",
            "sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "web-7d9f8c4b5-k8w2n    1/1     Running            0              3d",
            "https://example.com:8080/path@v2",
            "ssh://git@github.com/orangecoding/crust",
            "/Users/me/Library/Developer/Xcode/DerivedData/Crust-a1B2c3D4e5F6g7H8",
            "std::fs::read_to_string(password_file)",
        ] {
            check(line);
        }
    }

    #[test]
    fn keys_are_known_by_their_form() {
        for line in [
            "git clone https://⟦ghp_0123456789abcdefghijABCDEFGHIJ012345⟧@github.com/a/b",
            "DATABASE_URL=postgres://shop:⟦example-pw⟧@db:5432/shop",
            "using ⟦sk-ant-api03-abcdefghijklmnop⟧ now",
            "id ⟦AKIAIOSFODNN7EXAMPLE⟧ found",
            "got ⟦eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N⟧",
            "blob ⟦wJalrXUtnFEMI7K7MDENGbPxRfiCYEXAMPLEKEY9⟧ end",
        ] {
            check(line);
        }
    }

    #[test]
    fn whole_blocks() {
        check(
            "$ cat id\n-----BEGIN OPENSSH PRIVATE KEY-----\n⟦b3BlbnNza\nabc⟧\n-----END OPENSSH PRIVATE KEY-----\n$ ls",
        );
        // The rest of it is above or below what can be seen.
        check("-----BEGIN PRIVATE KEY-----\n⟦MIIEvQ⟧");
        let certificate = "-----BEGIN CERTIFICATE-----\nMIIEvQ\n-----END CERTIFICATE-----";
        check(certificate);
        check(
            "apiVersion: v1\ndata:\n  a.txt: ⟦aGFsbG8=⟧\n  user: ⟦bWU=⟧\nkind: Secret\nmetadata:\n  name: web\n",
        );
        check(
            "{\n  \"data\": {\n    \"a\": ⟦\"aGFsbG8=\"⟧\n  },\n  \"kind\": \"Secret\",\n  \"type\": \"Opaque\"\n}",
        );
        check("data:\n  color: blue\nkind: ConfigMap\n");
    }

    #[test]
    fn a_secret_of_a_cluster_on_one_line() {
        check(
            r#"{"apiVersion":"v1","data":{"pin":"⟦NDcxMQ==⟧","smtp":"⟦Z2VoZWlt⟧"},"kind":"Secret","type":"Opaque"}"#,
        );
        check(
            r#"{"kind": "Secret", "metadata": {"name": "web"}, "stringData": {"pin": "⟦say \"made up\", {}⟧"}}"#,
        );
        // What `kubectl apply` leaves behind, in YAML and as a string in JSON.
        check(
            "apiVersion: v1\ndata:\n  pin: ⟦NDcxMQ==⟧\nkind: Secret\nmetadata:\n  annotations:\n    last-applied: |\n      {\"data\":{\"pin\":\"⟦NDcxMQ==⟧\"},\"kind\":\"Secret\"}\n  name: web\n",
        );
        check(
            r#"  "last-applied": "{\"data\":{\"pin\":\"⟦NDcxMQ==⟧\"},\"kind\":\"Secret\",\"name\":\"web\"}\n","#,
        );
        check(
            r#"  "nested": "{\"kind\":\"Secret\",\"stringData\":{\"pin\":\"⟦a \\\"quote\\\" in it⟧\",\"b\":\"⟦c⟧\"}}""#,
        );
        // Cut off, or something that does not belong there: then all of it goes.
        check(r#"x ⟦{"metadata":{},"kind":"Secret","data":{"pin":"NDcx⟧"#);
        check(r#"x ⟦{"kind":"Secret","data":{"pin":["made up"]}}⟧ y"#);
        check(r#"{"kind":"Secret","type":"Opaque"}"#);
        check(r#"{"data":{"color":"blue"},"kind":"ConfigMap"}"#);
        check(
            "{\"data\":{\"color\":\"blue\"},\"kind\":\"ConfigMap\"}\n  \"data\": {\n    \"a\": \"blue\"\n",
        );
    }

    #[test]
    fn the_part_that_names_the_kind_is_missing() {
        check(
            "$ kubectl get secret web -o yaml | head -4\napiVersion: v1\ndata:\n  pin: ⟦NDcxMQ==⟧",
        );
        check("stringData:\n  pin: ⟦made up words⟧\n");
        check("{\n    \"data\": {\n        \"pin\": ⟦\"NDcxMQ==\"⟧,\n");
        check(r#"{"apiVersion":"v1","data":{"pin":"⟦NDcxMQ==⟧","smtp":"⟦Z2Vob⟧"#);
        // What any other service answers.
        check("{\n  \"data\": {\n    \"title\": \"two words\",\n    \"count\": 1234\n  }\n}");
        check(r#"{"data":{"user":{"name":"Ann Example"}}}"#);
    }

    #[test]
    fn a_secret_that_began_further_up() {
        check("  pin: ⟦NDcxMQ==⟧\n  smtp: ⟦Z2VoZWlt⟧\nkind: Secret\nmetadata:\n  name: web\n");
        check("        \"pin\": ⟦\"NDcxMQ==\"⟧\n    },\n    \"kind\": \"Secret\",\n");
        check("  color: blue\nkind: ConfigMap\n");
    }

    #[test]
    fn a_key_without_its_first_line() {
        check("$ tail -3 id\n⟦MIIEvQ+/\nabc=⟧\n-----END PRIVATE KEY-----\n$ ls");
        check("  key: |\n    ⟦MIIEvQ\n    abc⟧\n    -----END RSA PRIVATE KEY-----\n");
        check(r#""⟦MIIEvQ\nabc\n⟧-----END PRIVATE KEY-----\n""#);
        check("MIIEvQ\nabc=\n-----END CERTIFICATE-----");
        check(
            "-----BEGIN PRIVATE KEY-----\n⟦abc⟧\n-----END PRIVATE KEY-----\n⟦def⟧\n-----END PRIVATE KEY-----",
        );
    }

    #[test]
    fn passwords_behind_options() {
        for line in [
            "curl -sSu me:⟦made-up⟧ https://example.com",
            "curl -ume:⟦made-up⟧ https://example.com",
            "curl --user=me:⟦made-up⟧ https://example.com",
            "curl -x proxy:3128 --proxy-user me:⟦made-up⟧ https://example.com",
            "curl -u 'me:⟦made up words⟧' https://example.com",
            "curl -u me:\"⟦made up⟧\" https://example.com",
            "psql --password '⟦made up words⟧' shop",
            r#"psql --password "⟦made \"up\" words⟧" shop"#,
            r"psql --password '⟦it'\''s made up⟧' shop",
            "sshpass -p '⟦made up words⟧' ssh web1",
            "mysql -u root -p'⟦made up words⟧' shop",
            "redis-cli -h db -a ⟦made-up⟧ ping",
            "mongosh -u me -p ⟦made-up⟧ shop",
            // The command is for another shell.
            "ssh web1 \"mysql -u root -p⟦made-up⟧ shop\"",
            "run(\"psql --password ⟦made-up⟧ shop\")",
            "I don't know, psql --password ⟦made-up⟧ isn't right",
            // The rest is in the next line.
            "psql --password '⟦made up⟧",
        ] {
            check(line);
        }
    }

    #[test]
    fn values_in_other_forms() {
        for line in [
            "> Proxy-Authorization: ⟦Basic bWU6bWFkZS11cA==⟧",
            r#"DB_PASSWORD="⟦made\"up⟧""#,
            r#"  "password": "⟦made \"up\"⟧","#,
            r#""{\"user\":\"me\",\"password\":\"⟦made-up⟧\"}""#,
            "Server=db;User Id=sa;Pwd=⟦made-up⟧;",
            "https://example.com/?user=me&pwd=⟦made-up⟧",
            "<user>me</user><password>⟦made up⟧</password>",
            "  'password' => '⟦made-up⟧',",
            "define('DB_PASSWORD', '⟦made-up⟧');",
            "define( \"DB_PASSWORD\", \"⟦made-up⟧\" );",
            "machine example.com login me password ⟦made-up⟧",
            "machine example.com\n  login me\n  password ⟦made-up⟧\n",
            "post to https://hooks.slack.com/services/⟦T0MADE0UP/B0MADE0UP/madeUpMadeUp⟧ now",
            "token    ⟦hvs.madeUpMadeUpMadeUpMa⟧",
            "using ⟦ATATT3xMade_Up-Made_Up-Made_Up=0A1B2C3D⟧ now",
        ] {
            check(line);
        }
        for line in [
            "PWD=/Users/me/dev",
            "export PWD=\"/Users/me/dev\"",
            "let pwd = env::current_dir();",
            "pwd: print the name of the folder",
            "FATAL: password authentication failed for user me",
            "the machine asked for a login and a password twice",
            "  password authentication is off",
            "\"password\" => check(value),",
            "fn read(a: Option<Password>) -> Vec<Secret> {",
            "<password></password>",
            "const NAMES: [&str; 2] = [\"password\", \"secret\"];",
            "docker run -p 8080:80 -u me:staff web",
            "grep -a password file",
            "mkdir -p 'two words'",
            "curl -u me https://example.com",
            "curl -Xu me:staff",
            "see https://hooks.slack.com/services for more",
            "the host hvs.example.com",
        ] {
            check(line);
        }
    }

    #[test]
    fn a_string_can_be_cut_off_in_front_of_its_second_quote() {
        let line = r#"level=error body="{\"data\":{\"user\":\"Ann Exam""#;
        for end in ["", "é", " x", "\\", "}"] {
            black_out(&format!("{line}{end}"));
        }
    }

    #[test]
    fn a_long_line_takes_no_longer_than_many_short_ones() {
        let pairs = (0..8000).map(|i| format!("\"k{i}\":\"some text {i}\""));
        let line = format!("{{{}}}", pairs.collect::<Vec<_>>().join(","));
        let start = std::time::Instant::now();
        assert_eq!(black_out(&line).0, line);
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
        check("ssh web \"sh -c 'mysql -p⟦geheim⟧ shop'\"");
    }

    #[test]
    fn what_moves_up_behind_a_key_is_looked_at() {
        let key = "x7Gq".repeat(16) + "\n";
        let key = format!(
            "-----BEGIN PRIVATE KEY-----\n{}-----END PRIVATE KEY-----\n",
            key.repeat(30)
        );
        let passwords = "PASSWORD=geheim1\n".repeat(40);
        let text = format!("{key}{passwords}{}", "a line\n".repeat(400));
        let (black, _) = black_out_ends(&text, 20, 60);
        let first: Vec<_> = black.lines().take(20).collect();
        assert!(!first.join("\n").contains("geheim1"), "{first:?}");
    }

    #[test]
    fn a_password_can_go_on_behind_the_quotes() {
        check("mysql --password ⟦\"$USER\"geheim⟧ shop");
        check("mysql --password \"⟦geheim⟧\", and more");
    }

    #[test]
    fn data_is_often_something_else() {
        check(
            "action: light.turn_on\ndata:\n  brightness: 120\n  color: blue\n  since: 20270101\n",
        );
        check("volumes:\n  data:\n    driver: local\n");
        check("data:\n  user: ⟦bWUgYW5kIHlvdQ==⟧\n");
    }
}
