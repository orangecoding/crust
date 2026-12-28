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
    let mut found = Vec::new();
    private_keys(text, &mut found);
    cluster_secrets(text, &mut found);
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let mut here = Vec::new();
        let plain = line.trim_end();
        named(plain, &mut here);
        options(plain, &mut here);
        addresses(plain, &mut here);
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
    let mut from = 0;
    for range in &all {
        result.push_str(&text[from..range.start]);
        result.push_str(BLACK);
        from = range.end;
    }
    result.push_str(&text[from..]);
    (result, all.len())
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

/// The values of a Kubernetes Secret, which are encoded but not encrypted. Its keys can have any
/// name.
fn cluster_secrets(text: &str, found: &mut Vec<Range<usize>>) {
    let is_kind = |l: &str| {
        let l = l.replace(['"', '\'', ',', '-'], "");
        l.split_once(':')
            .is_some_and(|(k, v)| k.trim() == "kind" && v.trim() == "Secret")
    };
    if !text.lines().any(is_kind) {
        return;
    }
    let mut block: Option<usize> = None;
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let inside = line.trim();
        let indent = line.len() - line.trim_start().len();
        if let Some(outer) = block
            && indent > outer
            && !inside.is_empty()
        {
            let value = match inside.split_once(": ") {
                Some((_, value)) => value.trim().trim_end_matches(','),
                None => inside,
            };
            let at = start + line.rfind(value).unwrap_or(0);
            if !value.ends_with(':') {
                found.push(at..at + value.len());
            }
        } else if !inside.is_empty() {
            let key = inside.trim_start_matches("- ").replace('"', "");
            let opens = ["data:", "stringData:", "data: {", "stringData: {"];
            block = opens.contains(&key.as_str()).then_some(indent);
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

/// `NAME=value`, `name: value` and `"name": "value"`.
fn named(line: &str, found: &mut Vec<Range<usize>>) {
    for (at, sign) in line.char_indices().filter(|(_, c)| "=:".contains(*c)) {
        let before = line[..at].trim_end();
        let before = before.strip_suffix(['"', '\'']).unwrap_or(before);
        let is_part = |c: char| c.is_alphanumeric() || "_-.".contains(c);
        let start = before.trim_end_matches(is_part).len();
        let name = before[start..].trim_start_matches('-');
        let hint = hint(name);
        if hint == Hint::None {
            continue;
        }
        let rest = &line[at + 1..];
        // `://`, `::`, `==` and `:=` mean something else.
        if rest.starts_with(['/', ':', '=']) {
            continue;
        }
        let from = at + 1 + (rest.len() - rest.trim_start().len());
        let value = &line[from..];
        // Everything below or behind it belongs to such a header, whatever is in it.
        let whole = ["authorization", "cookie", "setcookie"];
        let short: String = name.chars().filter(|c| c.is_alphanumeric()).collect();
        let is_header = sign == ':' && whole.contains(&short.to_lowercase().as_str());
        // In a configuration a value goes on until the end of the line.
        let is_first = line[..start].chars().all(|c| " \t-\"'{".contains(c));
        let quote = value.chars().next().filter(|c| "\"'".contains(*c));
        let (skip, length) = if let Some(quote) = quote {
            let inside = &value[1..];
            (1, inside.find(quote).unwrap_or(inside.len()))
        } else if is_header {
            (0, value.find(['"', '\'']).unwrap_or(value.len()))
        } else if sign == ':' && is_first {
            (0, value.trim_end_matches(',').len())
        } else {
            let ends = |c: char| c.is_whitespace() || "\"',;&)".contains(c);
            (0, value.find(ends).unwrap_or(value.len()))
        };
        let text = &value[skip..skip + length];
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

/// `--password value`, and the short ones of some programs.
fn options(line: &str, found: &mut Vec<Range<usize>>) {
    let mut words = Vec::new();
    let mut at = 0;
    for part in line.split_inclusive(char::is_whitespace) {
        let word = part.trim_end();
        if !word.is_empty() {
            words.push(at..at + word.len());
        }
        at += part.len();
    }
    let runs = |names: &[&str]| {
        let mut all = words.iter().map(|w| &line[w.clone()]);
        all.any(|w| names.contains(&w.rsplit('/').next().unwrap_or(w)))
    };
    let mysql = runs(&["mysql", "mysqldump", "mysqladmin", "mariadb"]);
    let sshpass = runs(&["sshpass"]);
    let login = runs(&["login"]) && runs(&["docker", "podman", "helm", "oc", "az"]);
    let curl = runs(&["curl"]);
    for (i, word) in words.iter().enumerate() {
        let text = &line[word.clone()];
        let next = words.get(i + 1).cloned();
        let next = next.filter(|n| !line[n.clone()].starts_with('-'));
        let short = text.strip_prefix("-p").filter(|p| !p.is_empty());
        if (mysql || sshpass) && short.is_some() {
            found.push(word.start + 2..word.end);
        } else if (sshpass || login) && text == "-p"
            || text.starts_with("--") && !text.contains('=') && hint(text) == Hint::Sure
            || text == "--token"
        {
            found.extend(next);
        } else if curl
            && ["-u", "--user"].contains(&text)
            && let Some(next) = next
            && let Some((user, _)) = line[next.clone()].split_once(':')
        {
            found.push(next.start + user.len() + 1..next.end);
        }
    }
}

/// `https://user:password@host`.
fn addresses(line: &str, found: &mut Vec<Range<usize>>) {
    for (at, _) in line.match_indices("://") {
        let start = at + 3;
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
        if is_jwt || has_digit && PREFIXES.iter().any(known) {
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
        if is_random {
            found.push(run);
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
}
