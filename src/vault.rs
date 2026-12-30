//! Keeps a token in the keychain.
//!
//! The program `security` does it, not Crust itself. The keychain remembers which app has stored
//! something. A Crust that somebody has built has no certificate, so every build is another app, and
//! macOS would ask for the password after each one.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const SECURITY: &str = "/usr/bin/security";
const ACCOUNT: &str = "token";

/// One entry in the keychain.
#[derive(Clone)]
pub struct Vault {
    service: String,
    /// Another one than that of the user, for tests.
    keychain: Option<PathBuf>,
}

impl Vault {
    /// `service` is the name of the entry and must not contain quotes.
    pub fn new(service: &str) -> Vault {
        Vault {
            service: service.into(),
            keychain: None,
        }
    }

    pub fn within(service: &str, keychain: PathBuf) -> Vault {
        Vault {
            service: service.into(),
            keychain: Some(keychain),
        }
    }

    fn call(&self, action: &str, options: &[&str]) -> Option<String> {
        let out = Command::new(SECURITY)
            .args([action, "-s", &self.service, "-a", ACCOUNT])
            .args(options)
            .args(&self.keychain)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        out.status.success().then_some(text)
    }

    pub fn read(&self) -> Option<String> {
        let token = self.call("find-generic-password", &["-w"])?;
        Some(token.trim().into()).filter(|t: &String| !t.is_empty())
    }

    /// Returns whether it is there now. What cannot be a token is not stored.
    pub fn save(&self, token: &str) -> bool {
        let token = token.trim();
        let fits = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
        if token.is_empty() || !token.chars().all(fits) {
            return false;
        }
        let keychain = match &self.keychain {
            Some(path) => format!(" \"{}\"", path.display()),
            None => String::new(),
        };
        let service = &self.service;
        let line =
            format!("add-generic-password -U -s \"{service}\" -a {ACCOUNT} -w {token}{keychain}\n");
        // It goes in this way because everybody can see the arguments of a program.
        let child = Command::new(SECURITY)
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else { return false };
        let is_written = child
            .stdin
            .take()
            .is_some_and(|mut input| input.write_all(line.as_bytes()).is_ok());
        let _ = child.wait();
        // It reports success in any case.
        is_written && self.read().as_deref() == Some(token)
    }

    pub fn remove(&self) {
        self.call("delete-generic-password", &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A keychain of its own. The one of the user stays out of it.
    struct Temporary(PathBuf);

    impl Temporary {
        fn new() -> Temporary {
            let name = format!("crust-vault-{}.keychain-db", std::process::id());
            let path = std::env::temp_dir().join(name);
            let made = Command::new(SECURITY)
                .args(["create-keychain", "-p", "x"])
                .arg(&path)
                .status();
            assert!(made.unwrap().success());
            Temporary(path)
        }
    }

    impl Drop for Temporary {
        fn drop(&mut self) {
            let _ = Command::new(SECURITY)
                .arg("delete-keychain")
                .arg(&self.0)
                .status();
        }
    }

    #[test]
    fn keeps_a_token() {
        let temporary = Temporary::new();
        let vault = Vault::within("Crust Test", temporary.0.clone());
        assert_eq!(vault.read(), None);
        let token = format!("eyJhbGciOiJIUzI1NiJ9.{}.x_-9", "a".repeat(150));
        assert!(vault.save(&format!(" {token}\n")));
        assert_eq!(vault.read(), Some(token));
        assert!(vault.save("second"));
        assert_eq!(vault.read().as_deref(), Some("second"));
        for bad in ["", "two words", "a\"b", "a\nb", "····"] {
            assert!(!vault.save(bad), "{bad}");
        }
        assert_eq!(vault.read().as_deref(), Some("second"));
        vault.remove();
        assert_eq!(vault.read(), None);
        let nowhere = Vault::within("Crust Test", "/no/such.keychain".into());
        assert!(!nowhere.save("token"));
    }
}
