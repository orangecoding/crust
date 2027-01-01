//! What the files say that a shell reads at its start, with those they read in turn. Nothing in them
//! is run. What cannot be understood without that stays open, and is not guessed.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Nobody writes more than that by hand, neither in a file nor in a line.
const LARGE: u64 = 0x10_0000;
const LONG: usize = 2000;
/// All files together, no matter which one reads which.
const MOST: usize = 50;
/// The files a start file reads, and those that they read.
const DEEP: usize = 2;

pub struct StartFiles<'a> {
    /// The start files themselves, and the others. Without comments.
    pub own: String,
    pub others: String,
    /// Names for commands. Nothing stands for those that are not clear.
    pub aliases: Vec<(String, String)>,
    /// Whether no start file reads anything that cannot be found from here.
    pub is_complete: bool,
    home: &'a Path,
    /// What the shell gets from Crust.
    given: &'a dyn Fn(&str) -> Option<String>,
    /// What the files set. Nothing for values that are not clear.
    variables: HashMap<String, Option<String>>,
    count: usize,
}

impl<'a> StartFiles<'a> {
    /// `shell` is the one that will read them. A word in the files of the others counts as well,
    /// because one shell often starts another.
    pub fn read(
        home: &'a Path,
        shell: &str,
        given: &'a dyn Fn(&str) -> Option<String>,
    ) -> StartFiles<'a> {
        let mut files = StartFiles {
            own: String::new(),
            others: String::new(),
            aliases: Vec::new(),
            is_complete: true,
            home,
            given,
            variables: HashMap::new(),
            count: 0,
        };
        let shell = shell.rsplit('/').next().unwrap_or_default();
        files.take(&files.zsh_folder().join(".zshenv"), 0, shell == "zsh");
        // It is the one that may say where the rest is.
        let is_said = |text: &str| text.contains("ZDOTDIR=") || text.contains("ZDOTDIR:=");
        if matches!(files.variables.get("ZDOTDIR"), None | Some(None)) && shell == "zsh" {
            files.is_complete &= !is_said(&files.own) && !is_said(&files.others);
        }
        let zsh = files.zsh_folder();
        for name in [".zprofile", ".zshrc", ".zlogin"] {
            files.take(&zsh.join(name), 0, shell == "zsh");
        }
        for name in [".bash_profile", ".bash_login", ".bashrc", ".profile"] {
            files.take(&home.join(name), 0, shell == "bash");
        }
        let fish = home.join(".config/fish/config.fish");
        files.take(&fish, 0, shell == "fish");
        files
    }

    fn zsh_folder(&self) -> PathBuf {
        let folder = self.value("ZDOTDIR").filter(|f| !f.is_empty());
        folder.map_or_else(|| self.home.into(), PathBuf::from)
    }

    /// Reads a file. `follows` says whether the files in there count, too.
    fn take(&mut self, file: &Path, depth: usize, follows: bool) {
        let Ok(about) = fs::metadata(file) else {
            return;
        };
        if !about.is_file() || about.len() > LARGE || self.count == MOST {
            return;
        }
        self.count += 1;
        let text = fs::read(file).unwrap_or_default();
        for line in String::from_utf8_lossy(&text).lines() {
            let line = line.trim_start();
            if line.starts_with('#') || line.len() > LONG {
                continue;
            }
            let all = if depth == 0 {
                &mut self.own
            } else {
                &mut self.others
            };
            all.push_str(line);
            all.push('\n');
            for command in commands(line).into_iter().filter(|_| follows) {
                self.learn_variables(command);
                self.learn_alias(command);
                self.follow(command, depth);
            }
        }
    }

    /// Goes on with the file that a command reads.
    fn follow(&mut self, command: &str, depth: usize) {
        // It can also be at the end of a loop, or in a function.
        let begins = |start: &str| command.starts_with(start).then_some(start.len());
        let inside = || command.find(" source ").map(|at| at + 8);
        let starts = ["source ", ". ", "\\. "].into_iter().find_map(begins);
        let Some(start) = starts.or_else(inside) else {
            return;
        };
        let file = first_word(command[start..].trim_start());
        let is_argument = ["$1", "${1", "$@", "$*"].iter().any(|a| file.contains(a));
        // What a program prints there, such as the completions of kubectl.
        if is_argument || file.starts_with("<(") {
            return;
        }
        match self.expand(file) {
            Some(file) if depth < DEEP => {
                let file = self.home.join(file);
                self.take(&file, depth + 1, true);
                if file.ends_with("oh-my-zsh.sh") {
                    self.take_plugins(&file, depth + 1);
                }
            }
            Some(_) => {}
            // Ready-made ones are full of such places, and those do not matter.
            None => self.is_complete &= depth > 0,
        }
    }

    /// Oh My Zsh reads the files of the user in a loop, and most people have their aliases for
    /// kubectl from there.
    fn take_plugins(&mut self, main: &Path, depth: usize) {
        let folder = main.parent().unwrap_or(self.home).to_path_buf();
        let custom = self.value("ZSH_CUSTOM").map(PathBuf::from);
        let custom = fs::read_dir(custom.unwrap_or_else(|| folder.join("custom")));
        let mut files: Vec<PathBuf> = custom
            .into_iter()
            .flatten()
            .flatten()
            .map(|f| f.path())
            .collect();
        files.retain(|f| f.extension().is_some_and(|e| e == "zsh"));
        files.sort();
        let plugins = self.own.split("plugins=(").nth(1).unwrap_or_default();
        let plugins = plugins.split(')').next().unwrap_or_default();
        if plugins.split_whitespace().any(|p| p == "kubectl") {
            files.push(folder.join("plugins/kubectl/kubectl.plugin.zsh"));
        }
        for file in files {
            self.take(&file, depth, true);
        }
    }

    fn learn_variables(&mut self, command: &str) {
        let export = command.strip_prefix("export ");
        let (mut rest, mut found) = (export.unwrap_or(command).trim_start(), Vec::new());
        while let Some((name, _)) = rest.split_once('=').filter(|(name, _)| is_variable(name)) {
            let value = first_word(&rest[name.len() + 1..]);
            found.push((name.to_string(), self.expand(value)));
            rest = rest[name.len() + 1 + value.len()..].trim_start();
        }
        // In front of a command they are only for that one.
        if export.is_none() && !rest.is_empty() {
            return;
        }
        for (name, value) in found {
            let before = self.variables.get(&name);
            // One of them is for another case, and nobody knows which.
            let is_clear = before.is_none_or(|b| *b == value);
            self.variables.insert(name, value.filter(|_| is_clear));
        }
    }

    fn learn_alias(&mut self, command: &str) {
        let Some((name, value)) = command
            .strip_prefix("alias ")
            .and_then(|a| a.trim_start().split_once('='))
        else {
            return;
        };
        let value = self.expand(first_word(value)).unwrap_or_default();
        match self.aliases.iter_mut().find(|(known, _)| known == name) {
            Some((_, known)) if *known != value => known.clear(),
            Some(_) => {}
            None => self.aliases.push((name.into(), value)),
        }
    }

    fn value(&self, name: &str) -> Option<String> {
        match self.variables.get(name) {
            _ if name == "HOME" => Some(self.home.to_string_lossy().into()),
            Some(value) => value.clone(),
            None => (self.given)(name),
        }
    }

    /// What a shell makes of a word. `None` if that takes a shell.
    fn expand(&self, word: &str) -> Option<String> {
        // What Homebrew and Powerlevel10k tell people to write.
        let brew = match cfg!(target_arch = "aarch64") {
            true => "/opt/homebrew",
            false => "/usr/local",
        };
        let word = word.replace("$(brew --prefix)", brew);
        let word = word.replace("${(%):-%n}", "${USER}");
        let (mut text, mut rest) = (String::new(), word.as_str());
        if let Some(behind) = rest.strip_prefix('~') {
            if !behind.is_empty() && !behind.starts_with('/') {
                return None;
            }
            (text, rest) = (self.value("HOME")?, behind);
        }
        self.expand_into(&mut text, rest, false)?;
        Some(text)
    }

    fn expand_into(&self, text: &mut String, word: &str, is_quoted: bool) -> Option<()> {
        let mut rest = word;
        while let Some(first) = rest.chars().next() {
            let mut end = match first {
                '\'' | '"' if is_quoted => 1,
                _ => piece(rest),
            };
            let inside = |n: usize| rest.get(n..end - 1).unwrap_or_default();
            match first {
                '\'' if !is_quoted => text.push_str(inside(1)),
                '"' if !is_quoted => self.expand_into(text, inside(1), true)?,
                '\\' => text.push_str(&rest[1..end]),
                '$' if rest.starts_with("${") => {
                    let (name, usual) = match inside(2).split_once(":-") {
                        Some((name, usual)) => (name, Some(usual)),
                        None => (inside(2), None),
                    };
                    let value = self
                        .value(name)
                        .filter(|v| usual.is_none() || !v.is_empty());
                    let is_open = self.variables.get(name) == Some(&None);
                    let value = match usual.filter(|_| value.is_none() && !is_open) {
                        Some(usual) => Some(self.expand(usual)?),
                        None => value,
                    };
                    text.push_str(&value?);
                }
                '$' => {
                    let is_letter = |c: &char| c.is_ascii_alphanumeric() || *c == '_';
                    end = 1 + rest[1..].chars().take_while(is_letter).count();
                    text.push_str(&self.value(&rest[1..end])?);
                }
                '`' => return None,
                // Those can be several files.
                '*' | '?' | '[' if !is_quoted => return None,
                c => text.push(c),
            }
            rest = &rest[end..];
        }
        Some(())
    }
}

fn is_variable(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Takes a line apart into its commands, without what belongs to loops and conditions.
fn commands(line: &str) -> Vec<&str> {
    let (mut commands, mut start, mut at) = (Vec::new(), 0, 0);
    while let Some(c) = line[at..].chars().next() {
        if c == '#' && line[..at].ends_with(char::is_whitespace) {
            break;
        }
        let end = at + piece(&line[at..]);
        if ";&|".contains(c) {
            commands.push(&line[start..at]);
            start = end;
        }
        at = end;
    }
    commands.push(&line[start..at]);
    for command in &mut commands {
        const AROUND: [&str; 8] = ["if", "then", "else", "do", "{", "!", "builtin", "command"];
        *command = command.trim();
        while let Some((word, rest)) = command.split_once(char::is_whitespace)
            && AROUND.contains(&word)
        {
            *command = rest.trim_start();
        }
    }
    commands.retain(|c| !c.is_empty());
    commands
}

/// The first word of a text, as a shell would see it, with its quotes.
pub fn first_word(text: &str) -> &str {
    let mut end = 0;
    while let Some(c) = text[end..].chars().next()
        && !c.is_whitespace()
        && !";&|)".contains(c)
    {
        end += piece(&text[end..]);
    }
    &text[..end]
}

/// How long the piece at the start of a text is: a character, or everything in quotes or brackets.
/// A shell does not look for the end of a word in there.
fn piece(text: &str) -> usize {
    let mut chars = text.chars();
    let first = chars.next().map_or(0, char::len_utf8);
    let second = chars.next();
    let up_to = |c| text[1..].find(c).map_or(text.len(), |i| i + 2);
    match text.chars().next() {
        Some('\\') => first + second.map_or(0, char::len_utf8),
        Some('\'') => up_to('\''),
        Some('`') => up_to('`'),
        Some('"') => enclosed(text, '"', |rest| match rest.starts_with(['\\', '$', '`']) {
            true => piece(rest),
            false => rest.chars().next().map_or(0, char::len_utf8),
        }),
        Some('$' | '<') if second == Some('(') => 1 + enclosed(&text[1..], ')', piece),
        Some('$') if second == Some('{') => 1 + enclosed(&text[1..], '}', piece),
        _ => first,
    }
}

/// The length of everything up to the character that closes what the first one has opened.
fn enclosed(text: &str, close: char, next: impl Fn(&str) -> usize) -> usize {
    let mut at = 1;
    while at < text.len() {
        if text[at..].starts_with(close) {
            return at + 1;
        }
        at += next(&text[at..]);
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Home {
            let folder = format!("crust-start-{name}-{}", std::process::id());
            Home(std::env::temp_dir().join(folder))
        }

        fn write(&self, name: &str, text: &str) {
            let file = self.0.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }

        fn read(&self) -> StartFiles<'_> {
            StartFiles::read(&self.0, "/bin/zsh", &|_| None)
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn finds_the_folder_of_zsh() {
        for line in [
            "export ZDOTDIR=$HOME/.config/zsh",
            "ZDOTDIR=~/.config/zsh",
            "export ZDOTDIR=\"${ZDOTDIR:-${XDG_CONFIG_HOME:-$HOME/.config}/zsh}\" # here",
            "if true; then export ZDOTDIR='/.'\"$HOME/.config/zsh\"; fi",
            "source ~/.where",
        ] {
            let home = Home::new("folder");
            home.write(".zshenv", line);
            home.write(".where", "ZDOTDIR=$HOME/.config/zsh\n");
            home.write(".zshrc", "echo nobody reads this\n");
            home.write(".config/zsh/.zshrc", "echo here\n");
            let files = home.read();
            assert!(files.own.contains("here"), "{line}");
            assert!(!files.own.contains("nobody"), "{line}");
            assert!(files.is_complete, "{line}");
        }
        for line in [
            "ZDOTDIR=$(where-is-it)",
            "typeset -x ZDOTDIR=/a",
            ": \"${ZDOTDIR:=/a}\"",
            "[ -e /x ] && ZDOTDIR=/a || ZDOTDIR=/b",
        ] {
            let home = Home::new("nowhere");
            home.write(".zshenv", line);
            assert!(!home.read().is_complete, "{line}");
        }
        // This is the business of another shell.
        let home = Home::new("other");
        home.write(".zshrc", "echo here\n");
        home.write(".bashrc", "source $NOBODY_KNOWS\n");
        let files = home.read();
        assert!(files.own.contains("here") && files.is_complete);
    }

    #[test]
    fn goes_on_with_the_files_that_others_read() {
        let home = Home::new("others");
        home.write(
            ".zshrc",
            "export TOOLS=\"$HOME/my tools\"\n\
             [ -s \"$TOOLS/one.sh\" ] && \\. \"$TOOLS/one.sh\"  # source $NOT_THIS\n\
             [[ ! -f ~/two.zsh ]] || source ~/two.zsh\n\
             source <(kubectl completion zsh)\n\
             alias again='source ~/.zshrc'\n\
             activate() { source \"$1/bin/activate\" }\n\
             source four\n\
             source $(brew --prefix)/no/such/file\n\
             # source $NOT_THIS\n",
        );
        home.write("my tools/one.sh", "echo one; . \"$SOMETHING\"; . ~/three\n");
        home.write("two.zsh", "echo two\n");
        home.write("three", "echo three; source ~/five; source ~/three\n");
        home.write("four", "echo four\n");
        home.write("five", "echo five\n");
        let files = home.read();
        for name in ["one", "two", "three", "four"] {
            assert!(files.others.contains(&format!("echo {name}")), "{name}");
        }
        assert!(!files.others.contains("echo five"), "that is far enough");
        assert!(files.is_complete);
        for line in [
            "source $NOBODY_KNOWS/x",
            "for f in ~/.zsh/*.zsh; do source $f; done",
            "for f (~/.zsh/*.zsh) source $f",
            "source ~/.zsh/*.zsh",
        ] {
            home.write(".zshrc", line);
            assert!(!home.read().is_complete, "{line}");
        }
    }

    #[test]
    fn knows_what_an_alias_stands_for() {
        let home = Home::new("alias");
        home.write(
            ".zshrc",
            "alias k=kubectl\nalias kn=\"kubectl -n $HOME\"; alias kd='KUBECONFIG=$X k'\n\
             alias kx=\"kubectl -n $X\"\n\
             if here; then alias w=a; else alias w=b; fi\n\
             plugins=(git\n  kubectl)\nexport ZSH=\"$HOME/.oh-my-zsh\"\nsource $ZSH/oh-my-zsh.sh\n",
        );
        home.write(".oh-my-zsh/oh-my-zsh.sh", "source \"$ZSH/lib/$file\"\n");
        home.write(".oh-my-zsh/custom/mine.zsh", "echo mine\n");
        let plugin = ".oh-my-zsh/plugins/kubectl/kubectl.plugin.zsh";
        home.write(plugin, "alias kgp='kubectl get pods'\n");
        let files = home.read();
        let of = |name: &str| {
            let alias = files.aliases.iter().find(|(known, _)| known == name);
            alias.map(|(_, value)| value.as_str())
        };
        assert_eq!(of("k"), Some("kubectl"));
        let here = format!("kubectl -n {}", home.0.display());
        assert_eq!(of("kn"), Some(here.as_str()));
        assert_eq!(of("kd"), Some("KUBECONFIG=$X k"));
        assert_eq!((of("kx"), of("w"), of("x")), (Some(""), Some(""), None));
        assert_eq!(of("kgp"), Some("kubectl get pods"));
        assert!(files.others.contains("echo mine") && files.is_complete);
    }

    #[test]
    fn strange_lines_do_no_harm() {
        for line in [
            "",
            "'",
            "\"",
            "`",
            "$",
            "${",
            "$(",
            "\\",
            "~",
            "a=",
            "=",
            ". ",
            ".",
            "alias =",
            "x=\"${y:-\"",
            "é='ü",
            "<(",
            "\"\\",
            "export",
            "alias é=\"ü$",
            "${:-}",
            "source ~é",
        ] {
            let home = Home::new("strange");
            home.write(
                ".zshrc",
                &format!("{line}\nsource {line}\nx={line}\nalias x={line}"),
            );
            home.read();
            first_word(line);
        }
        assert_eq!(first_word("\"a b\"'; c'\\ d e"), "\"a b\"'; c'\\ d");
        assert_eq!(first_word("$(a; b \"c)\")/d;e"), "$(a; b \"c)\")/d");
    }
}
