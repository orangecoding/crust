//! Keeps a token in the keychain.
//!
//! The program `security` does it, not Crust itself. The keychain remembers which app has stored
//! something. A Crust that somebody has built has no certificate, so every build is another app, and
//! macOS would ask for the password after each one.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const SECURITY: &str = "/usr/bin/security";
const ACCOUNT: &str = "token";

/// What that program ends with if there is no such entry.
const NOT_FOUND: i32 = 44;

/// Whether this can be a token. Nothing else is stored.
pub fn is_token(text: &str) -> bool {
    let fits = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    !text.is_empty() && text.chars().all(fits)
}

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

    fn call(&self, action: &str, options: &[&str]) -> Option<Output> {
        Command::new(SECURITY)
            .args([action, "-s", &self.service, "-a", ACCOUNT])
            .args(options)
            .args(&self.keychain)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
    }

    /// This and the others take as long as the user does if the keychain is locked.
    pub fn read(&self) -> Option<String> {
        let out = self.call("find-generic-password", &["-w"])?;
        let token = String::from_utf8(out.stdout).ok()?;
        let is_there = out.status.success() && !token.trim().is_empty();
        is_there.then(|| token.trim().into())
    }

    /// Returns whether it is there now.
    pub fn save(&self, token: &str) -> bool {
        let token = token.trim();
        if !is_token(token) {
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

    /// Returns whether there is none any more.
    pub fn remove(&self) -> bool {
        let out = self.call("delete-generic-password", &[]);
        out.is_some_and(|o| o.status.success() || o.status.code() == Some(NOT_FOUND))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    /// A keychain of its own. The one of the user stays out of it.
    struct Temporary(PathBuf);

    impl Temporary {
        fn new() -> Temporary {
            Temporary::within(&std::env::temp_dir())
        }

        fn within(folder: &Path) -> Temporary {
            let name = format!("crust-vault-{}.keychain-db", std::process::id());
            let path = folder.join(name);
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
            assert!(!is_token(bad) && !vault.save(bad), "{bad}");
        }
        assert_eq!(vault.read().as_deref(), Some("second"));
        assert!(vault.remove());
        assert_eq!(vault.read(), None);
        assert!(vault.remove(), "there is nothing left to remove");
        let nowhere = Vault::within("Crust Test", "/no/such.keychain".into());
        assert!(!nowhere.save("token"));
    }

    #[test]
    fn notices_a_keychain_that_refuses() {
        let folder = std::env::temp_dir().join(format!("crust-vault-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let allow = |mode: u32| {
            std::fs::set_permissions(&folder, PermissionsExt::from_mode(mode)).unwrap();
        };
        let temporary = Temporary::within(&folder);
        let vault = Vault::within("Crust Test", temporary.0.clone());
        assert!(vault.save("first"));
        // A keychain is written anew with every change, which is not possible here.
        allow(0o500);
        let (is_saved, is_removed) = (vault.save("second"), vault.remove());
        allow(0o700);
        assert!(is_token("second") && !is_saved);
        assert!(!is_removed);
        assert_eq!(vault.read().as_deref(), Some("first"));
        drop(temporary);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
