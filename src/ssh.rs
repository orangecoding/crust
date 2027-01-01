//! Connections over SSH: which server a tab is on, and how to get back there.

use crate::connection::Ending;
use crate::input::{self, quote};

/// Options that come with a value, see `man ssh`.
const WITH_VALUE: &str = "BbcDEeFIiJLlmOoPpQRSWw";

/// How ssh was called, ready to be typed again. `arguments` begins with the name of the program.
pub fn command(arguments: &[String]) -> String {
    let words: Vec<String> = arguments.iter().map(|a| quote(a)).collect();
    words.join(" ")
}

/// The command for another shell on the same server: without the program that was started there,
/// and without the ports, because the first connection already has them. `None` if this is not a
/// connection to type in, such as a tunnel.
pub fn another(arguments: &[String]) -> Option<String> {
    let (program, rest) = arguments.split_first()?;
    let mut rest = rest.iter();
    let mut words = vec![program.clone()];
    let mut server = None;
    while let Some(argument) = rest.next() {
        let options = match argument.strip_prefix('-') {
            Some("-") => {
                server = server.or_else(|| rest.next());
                break;
            }
            Some(options) if !options.is_empty() => options,
            // Behind the server there may be more options, and then the program to start.
            _ if server.is_some() => break,
            _ => {
                server = Some(argument);
                continue;
            }
        };
        for (i, option) in options.char_indices() {
            if WITH_VALUE.contains(option) {
                let joined = &options[i + 1..];
                let value = match joined {
                    "" => rest.next()?,
                    value => value,
                };
                match option {
                    'O' | 'Q' | 'W' => return None,
                    'D' | 'L' | 'R' | 'w' => {}
                    'o' if forwards(value) => {}
                    _ => words.extend([format!("-{option}"), value.to_string()]),
                }
                break;
            }
            match option {
                'f' | 'G' | 'N' | 'n' | 's' | 'T' | 'V' => return None,
                'M' => {}
                _ => words.push(format!("-{option}")),
            }
        }
    }
    words.push(server?.clone());
    Some(command(&words))
}

/// The server in such a command, without the user.
pub fn server(command: &str) -> Option<String> {
    let mut words = input::words(command).into_iter().skip(1);
    while let Some(word) = words.next() {
        let Some(options) = word.strip_prefix('-') else {
            let host = word.strip_prefix("ssh://").unwrap_or(&word);
            return host.rsplit('@').next().map(String::from);
        };
        let with_value = options.find(|c| WITH_VALUE.contains(c));
        if with_value.is_some_and(|i| i + 1 == options.len()) {
            words.next();
        }
    }
    None
}

fn forwards(option: &str) -> bool {
    let name = option.split(['=', ' ']).next().unwrap_or_default();
    ["LocalForward", "RemoteForward", "DynamicForward"]
        .iter()
        .any(|f| f.eq_ignore_ascii_case(name.trim()))
}

/// Finds out from the last lines on the screen how a connection has ended. Its exit code would be
/// the better source, but only the shell gets to see that.
pub fn ending(screen: &str) -> Ending {
    // A connection breaks in the middle of things, so the message comes right behind the prompt of
    // the server.
    let of_ssh = |line: &&str| {
        let line = line.trim_end();
        let says = |start: &str, end: &str| {
            let at = line.find(start);
            at.is_some_and(|at| line[at + start.len()..].ends_with(end))
        };
        if says("Connection to ", " closed by remote host.")
            || says("client_loop: send disconnect: ", "")
            || says("Read from remote host ", "")
            || says("Timeout, server ", " not responding.")
        {
            Some(Ending::Lost)
        } else if [
            "ssh: ",
            "kex_exchange_identification: ",
            "Connection closed by ",
            "Connection reset by ",
            "Connection timed out during banner exchange",
        ]
        .iter()
        .any(|start| line.starts_with(start))
        {
            Some(Ending::Refused)
        } else if says("Connection to ", " closed.") {
            Some(Ending::Normal)
        } else {
            None
        }
    };
    // Below them is only the prompt. What is further up belongs to an earlier connection.
    let below = screen.lines().rev().skip_while(|l| of_ssh(l).is_none());
    let block: Vec<Ending> = below.map_while(|l| of_ssh(&l)).collect();
    for ending in [Ending::Lost, Ending::Refused] {
        if block.contains(&ending) {
            return ending;
        }
    }
    Ending::Normal
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(String::from).collect()
    }

    fn another_for(line: &str) -> Option<String> {
        another(&words(line))
    }

    #[test]
    fn another_shell_on_the_same_server() {
        for (first, second) in [
            ("ssh web1", "ssh web1"),
            ("ssh -p 2222 me@web1", "ssh -p 2222 me@web1"),
            ("ssh -p2222 -4C me@web1", "ssh -p 2222 -4 -C me@web1"),
            ("ssh -vi key web1", "ssh -v -i key web1"),
            ("ssh web1 -l me", "ssh -l me web1"),
            ("ssh -t web1 -A tmux attach -t x", "ssh -t -A web1"),
            ("ssh web1 tail -f -N log", "ssh web1"),
            ("ssh -- web1 ls", "ssh web1"),
            ("ssh -L 8080:db:80 -D 1080 -J jump web1", "ssh -J jump web1"),
            (
                "ssh -o localforward=1 -o User=me web1",
                "ssh -o User=me web1",
            ),
        ] {
            assert_eq!(another_for(first).as_deref(), Some(second), "{first}");
        }
    }

    #[test]
    fn finds_the_server() {
        for (command, wanted) in [
            ("ssh web1", Some("web1")),
            ("ssh -A -p 2222 me@web1 tail -f log", Some("web1")),
            ("ssh -vp2222 -i ~/key ssh://me@web1", Some("web1")),
            ("ssh -V", None),
        ] {
            assert_eq!(server(command).as_deref(), wanted, "{command}");
        }
        for option in [
            "ProxyCommand=cloudflared access ssh --hostname %h",
            "IdentityFile=/Users/me/My Keys/it's $mine",
            "SetEnv=A=\n\u{9b} '\\x",
            "",
        ] {
            let arguments = ["ssh", "-o", option, "-i", "/a b/id", "me@web1", "ls"];
            let arguments = arguments.map(String::from);
            let command = command(&arguments);
            assert_eq!(input::words(&command), arguments);
            assert_eq!(server(&command).as_deref(), Some("web1"), "{command}");
        }
    }

    #[test]
    fn not_everything_is_a_shell() {
        for line in [
            "ssh",
            "ssh -p",
            "ssh -N -L 8080:db:80 web1",
            "ssh -fN web1",
            "ssh -T git@github.com",
            "ssh -W db:22 jump",
            "ssh -O exit web1",
            "ssh -V",
        ] {
            assert_eq!(another_for(line), None, "{line}");
        }
    }

    #[test]
    fn commands_survive_the_shell() {
        let arguments = [
            "ssh",
            "-o",
            "ProxyCommand=nc -X 5 %h %p",
            "a\\=b",
            "=ls",
            "",
        ];
        let line = command(&arguments.map(String::from));
        let out = std::process::Command::new("/bin/zsh")
            .args(["-fc", &format!("printf '%s|' {line}")])
            .output()
            .unwrap();
        let read = String::from_utf8(out.stdout).unwrap();
        assert_eq!(read, "ssh|-o|ProxyCommand=nc -X 5 %h %p|a\\=b|=ls||");
        let plain = ["ssh", "-o", "ServerAliveInterval=5", "me@web1"];
        assert_eq!(command(&plain.map(String::from)), plain.join(" "));
    }

    const PROMPT: &str = "\n~/dev on main\n> \n\n";

    #[test]
    fn tells_a_lost_connection_from_a_closed_one() {
        let ending = |lines: &str| ending(&format!("{lines}{PROMPT}"));
        assert_eq!(
            ending("$ exit\nlogout\nConnection to web1 closed."),
            Ending::Normal
        );
        assert_eq!(ending("$ ls\nnotes"), Ending::Normal);
        for lost in [
            "$ sudo reboot\nConnection to web1 closed by remote host.\nConnection to web1 closed.",
            "$ client_loop: send disconnect: Broken pipe\nclient_loop: send disconnect: Broken pipe",
            "Read from remote host web1: Operation timed out\nConnection to web1 closed.\nclient_loop: send disconnect: Broken pipe",
            "Timeout, server web1 not responding.",
            "me in web1 in ~ ❯ Timeout, server web1 not responding.",
            "me@web1:~$ client_loop: send disconnect: Broken pipe",
            "me@web1:~$ Connection to web1 closed by remote host.\nConnection to web1 closed.",
        ] {
            assert_eq!(ending(lost), Ending::Lost, "{lost}");
        }
        // Ctrl+D leaves no line of its own either.
        let before = "Timeout, server web1 not responding.\nme@web1:~$ Connection to web1 closed.";
        assert_eq!(
            ending("me@web1:~$ Connection to web1 closed."),
            Ending::Normal
        );
        assert_eq!(
            ending(&before.replace("\nme", "\n> ssh web1\nme")),
            Ending::Normal
        );
        assert_eq!(
            ending("ssh: connect to host web1 port 22: Connection refused"),
            Ending::Refused
        );
        // The first one was lost, but the one after it was not.
        let twice = "Timeout, server web1 not responding.\n> ssh web1\nWelcome\n$ exit\nConnection to web1 closed.";
        assert_eq!(ending(twice), Ending::Normal);
    }
}
