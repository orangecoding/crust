//! Puts a new version in the place of the one that is running.
//!
//! What comes from GitHub has to be signed with the same certificate as this app, otherwise it is
//! thrown away. codesign checks that, the same way macOS decides whether two versions are the same
//! app. An app somebody has built has no certificate. There, and where Crust may not write, the
//! browser has to do.

use std::ffi::{CString, OsStr};
use std::fs::{File, TryLockError};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use objc2_foundation::{NSBundle, NSOperatingSystemVersion, NSProcessInfo};

/// What the app is called in the zip, whatever the user has made of its name.
const NAME: &str = "Crust.app";
/// Next to the app, because changing places only works on the same disk. Points hide it.
const ASIDE: &str = ".Crust.update";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Download,
    /// Not signed like this app, or not the version it should be.
    Wrong,
    /// macOS is too old for it.
    System,
    Folder,
    /// Another Crust is at it.
    Busy,
}

impl Failure {
    pub fn text(self) -> &'static str {
        match self {
            Failure::Download => "The download did not work. You can get it in the browser.",
            Failure::Wrong => {
                "The download is not signed like the Crust you have, so it was not installed."
            }
            Failure::System => "This version needs a newer macOS.",
            Failure::Folder => "Crust may not replace itself in its folder.",
            Failure::Busy => "Another Crust is already installing it.",
        }
    }
}

/// The installed app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    app: PathBuf,
    /// What codesign has to confirm about another version.
    requirement: String,
}

impl Installed {
    pub fn new(app: PathBuf, requirement: &str) -> Installed {
        let requirement = requirement.into();
        Installed { app, requirement }
    }

    /// Where this app is, if it can be replaced there.
    pub fn find() -> Option<Installed> {
        let app = PathBuf::from(NSBundle::mainBundle().bundlePath().to_string());
        Installed::at(app)
    }

    fn at(app: PathBuf) -> Option<Installed> {
        let own = |path: &Path| {
            let path = CString::new(path.as_os_str().as_bytes()).ok()?;
            // SAFETY: Plain question about a path that ends with a zero.
            (unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0).then_some(())
        };
        if app.extension()? != "app" {
            return None;
        }
        // The same goes for an app that macOS has moved to a secret place, because it still counts
        // as downloaded.
        own(&app)?;
        own(app.parent()?)?;
        let answer = ask("/usr/bin/codesign", &["--display", "-r-"], &app)?;
        Some(Installed::new(app, designated(&answer)?))
    }

    fn aside(&self) -> PathBuf {
        self.app.with_file_name(ASIDE)
    }

    /// Only one Crust at a time may load a version. The lock is on the app, which they have in
    /// common, and goes away with the program that has it, however that ends.
    fn lock(&self) -> Result<Lock, TryLockError> {
        let app = File::open(&self.app).map_err(TryLockError::Error)?;
        app.try_lock()?;
        Ok(Lock(app))
    }

    fn tidy_up(&self) {
        let aside = self.aside();
        if aside.exists()
            && let Ok(_lock) = self.lock()
        {
            let _ = std::fs::remove_dir_all(aside);
        }
    }
}

/// Removes what is left of an update if somebody has quit Crust in the middle of it. Not while
/// another Crust is loading one.
pub fn tidy_up() {
    let app = PathBuf::from(NSBundle::mainBundle().bundlePath().to_string());
    Installed::new(app, "").tidy_up();
}

/// Only there to be held.
#[derive(Debug)]
struct Lock(File);

impl Drop for Lock {
    // Closing the file is not enough: a program that starts at this moment has it as well.
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// A new version that has been checked. It is gone again if nobody takes it.
#[derive(Debug)]
pub struct Ready(Installed, #[allow(dead_code)] Option<Lock>);

impl Drop for Ready {
    // After it was installed, the old version is in there.
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.aside());
    }
}

/// Loads a version from GitHub. Takes a few seconds.
pub fn load(place: &Installed, version: &str) -> Result<Ready, Failure> {
    let ready = Ready::begin(place)?;
    let zip = place.aside().join("crust.zip");
    let to = zip.to_string_lossy();
    let address = format!(
        "https://github.com/orangecoding/crust/releases/download/v{version}/Crust-{version}-arm64.zip"
    );
    let safe = ["--proto", "=https", "--proto-redir", "=https"];
    let limits = ["--max-time", "300", "--max-filesize", "100000000"];
    let options = [&["-fsSL", "-o", &to], &safe[..], &limits[..]].concat();
    ask("/usr/bin/curl", &options, address).ok_or(Failure::Download)?;
    ready.unpack(&zip, version)
}

impl Ready {
    /// Makes an empty folder for it.
    fn begin(place: &Installed) -> Result<Ready, Failure> {
        let lock = match place.lock() {
            Err(TryLockError::WouldBlock) => return Err(Failure::Busy),
            // Not every disk knows locks.
            lock => lock.ok(),
        };
        // One that was interrupted may have left something behind.
        let _ = std::fs::remove_dir_all(place.aside());
        std::fs::create_dir(place.aside()).map_err(|_| Failure::Folder)?;
        Ok(Ready(place.clone(), lock))
    }

    fn app(&self) -> PathBuf {
        self.0.aside().join("new").join(NAME)
    }

    fn unpack(self, zip: &Path, version: &str) -> Result<Ready, Failure> {
        let (app, zip) = (self.app(), zip.to_string_lossy());
        let folder = self.0.aside().join("new");
        ask("/usr/bin/ditto", &["-x", "-k", &zip], &folder).ok_or(Failure::Download)?;
        // codesign follows a link, but installing moves the link itself. Without one, and with
        // nothing beside the app, what gets installed is what was checked. The app that is
        // released has no links.
        let is_alone = inside(&folder).is_some_and(|all| all == [app.clone()]);
        if !is_alone || !app.is_dir() || !has_no_links(&app) {
            return Err(Failure::Wrong);
        }
        let requirement = format!("-R={}", self.0.requirement);
        let options = ["--verify", "--strict", &requirement];
        ask("/usr/bin/codesign", &options, &app).ok_or(Failure::Wrong)?;
        // An old one has the right signature as well, but it must not come back.
        if info(&app, VERSION).as_deref() != Some(version) {
            return Err(Failure::Wrong);
        }
        match info(&app, "LSMinimumSystemVersion") {
            Some(system) if !runs(&system) => Err(Failure::System),
            _ => Ok(self),
        }
    }

    /// Takes the place of the old version, which is gone after that.
    pub fn install(self) -> Result<(), Failure> {
        let path = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(|_| Failure::Folder);
        let (new, old) = (path(&self.app())?, path(&self.0.app)?);
        // Both change places in one step, so there is an app at any time.
        // SAFETY: Both are paths that end with a zero.
        let done = unsafe { libc::renamex_np(new.as_ptr(), old.as_ptr(), libc::RENAME_SWAP) };
        (done == 0).then_some(()).ok_or(Failure::Folder)
    }
}

/// Whether something is a file, or a folder with nothing but files and folders in it.
fn has_no_links(path: &Path) -> bool {
    // Tells about a link itself and not about what it leads to.
    let Ok(about) = path.symlink_metadata() else {
        return false;
    };
    let all_inside = || inside(path).is_some_and(|all| all.iter().all(|p| has_no_links(p)));
    about.is_file() || about.is_dir() && all_inside()
}

fn inside(folder: &Path) -> Option<Vec<PathBuf>> {
    let all = std::fs::read_dir(folder).ok()?;
    all.map(|entry| entry.ok().map(|e| e.path())).collect()
}

/// Whether this macOS is at least the given one, such as `14.0`.
fn runs(system: &str) -> bool {
    let mut parts = system.split('.').map(|n| n.parse().unwrap_or(0));
    let mut next = || parts.next().unwrap_or(0);
    let wanted = NSOperatingSystemVersion {
        majorVersion: next(),
        minorVersion: next(),
        patchVersion: next(),
    };
    NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(wanted)
}

/// Opens the app again as soon as this program has ended.
pub fn start_again(place: &Installed) {
    let wait = "while kill -0 \"$1\" 2> /dev/null; do sleep 0.1; done; exec /usr/bin/open \"$0\"";
    let mut command = Command::new("/bin/sh");
    command.args(["-c", wait]).arg(&place.app);
    command.arg(std::process::id().to_string());
    // On its own, so that it stays when everything here ends.
    let _ = command.process_group(0).stdin(Stdio::null()).spawn();
}

/// Reads what macOS recognizes the app by from the answer of codesign. Without a certificate that
/// is only the content of this one version.
fn designated(answer: &str) -> Option<&str> {
    let mut lines = answer.lines();
    let requirement = lines.find_map(|l| l.strip_prefix("designated => "))?;
    requirement
        .contains("certificate leaf = ")
        .then_some(requirement)
}

const VERSION: &str = "CFBundleShortVersionString";

/// Reads an entry from the Info.plist of an app.
fn info(app: &Path, key: &str) -> Option<String> {
    let list = app.join("Contents/Info.plist");
    let answer = ask("/usr/bin/plutil", &["-extract", key, "raw"], list)?;
    Some(answer.trim().into())
}

/// Runs a program of macOS and returns what it says, unless it fails.
fn ask(program: &str, options: &[&str], last: impl AsRef<OsStr>) -> Option<String> {
    let mut command = Command::new(program);
    command.args(options).arg(last);
    let out = command.stdin(Stdio::null()).stderr(Stdio::null()).output();
    let out = out.ok().filter(|o| o.status.success())?;
    String::from_utf8(out.stdout).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    /// A folder with an installed app, and room for a zip. Gone at the end.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let name = format!("crust-install-{name}-{}", std::process::id());
            let folder = Folder(std::env::temp_dir().join(name));
            folder.app("apps", "1.0.0", "14.0");
            folder
        }

        /// Makes an app that is signed, although without a certificate.
        fn app(&self, place: &str, version: &str, system: &str) -> PathBuf {
            let app = self.0.join(place).join(NAME);
            fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
            fs::copy("/usr/bin/true", app.join("Contents/MacOS/crust")).unwrap();
            let entry =
                |key: &str, value: &str| format!("<key>{key}</key><string>{value}</string>");
            let list = [
                entry("CFBundleIdentifier", "test.crust"),
                entry("CFBundleExecutable", "crust"),
                entry("CFBundlePackageType", "APPL"),
                entry("CFBundleShortVersionString", version),
                entry("LSMinimumSystemVersion", system),
            ];
            let list = format!(
                "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>{}</dict></plist>",
                list.concat()
            );
            fs::write(app.join("Contents/Info.plist"), list).unwrap();
            run("/usr/bin/codesign", &["--force", "--sign", "-"], &app);
            app
        }

        fn zip(&self, version: &str) -> PathBuf {
            self.zipped(&self.app("new", version, "14.0"))
        }

        fn zipped(&self, app: &Path) -> PathBuf {
            let zip = self.0.join("crust.zip");
            let options = ["-c", "-k", "--keepParent", &app.to_string_lossy()];
            run("/usr/bin/ditto", &options, &zip);
            zip
        }

        fn place(&self) -> Installed {
            Installed::new(self.0.join("apps").join(NAME), "identifier \"test.crust\"")
        }

        /// Like `zipped`, but with everything in a folder.
        fn zipped_all(&self, folder: &str) -> PathBuf {
            let zip = self.0.join("crust.zip");
            let folder = self.0.join(folder);
            run(
                "/usr/bin/ditto",
                &["-c", "-k", &folder.to_string_lossy()],
                &zip,
            );
            zip
        }

        /// Everything next to the installed app, and its version.
        fn state(&self) -> (Vec<String>, Option<String>) {
            let all = fs::read_dir(self.0.join("apps")).unwrap();
            let names = all.map(|e| e.unwrap().file_name().into_string().unwrap());
            (names.collect(), info(&self.place().app, VERSION))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn unpack(place: &Installed, zip: &Path, version: &str) -> Result<Ready, Failure> {
        Ready::begin(place)?.unpack(zip, version)
    }

    fn run(program: &str, options: &[&str], last: &Path) {
        let mut command = Command::new(program);
        let done = command.args(options).arg(last).stderr(Stdio::null());
        assert!(done.status().unwrap().success(), "{program} {options:?}");
    }

    fn only(version: &str) -> (Vec<String>, Option<String>) {
        (vec![NAME.into()], Some(version.into()))
    }

    #[test]
    fn a_new_version_takes_the_place_of_the_old_one() {
        let folder = Folder::new("takes");
        let zip = folder.zip("2.0.0");
        // Left behind by one that was interrupted.
        fs::create_dir_all(folder.place().aside().join("rest")).unwrap();
        let ready = unpack(&folder.place(), &zip, "2.0.0").unwrap();
        assert_eq!(folder.state().1.as_deref(), Some("1.0.0"), "not yet");
        assert_eq!(ready.install(), Ok(()));
        assert_eq!(folder.state(), only("2.0.0"));
    }

    #[test]
    fn nothing_is_left_if_nobody_wants_it() {
        let folder = Folder::new("nobody");
        let zip = folder.zip("2.0.0");
        drop(unpack(&folder.place(), &zip, "2.0.0").unwrap());
        assert_eq!(folder.state(), only("1.0.0"));
    }

    #[test]
    fn only_takes_what_has_the_right_signature() {
        let folder = Folder::new("signature");
        let zip = folder.zip("2.0.0");
        let result = |place: &Installed, zip: &Path, version| unpack(place, zip, version).err();
        let other = Installed::new(folder.place().app, "identifier \"somebody.else\"");
        assert_eq!(result(&other, &zip, "2.0.0"), Some(Failure::Wrong));
        assert_eq!(
            result(&folder.place(), &zip, "2.0.1"),
            Some(Failure::Wrong),
            "an older one that was signed once must not come back"
        );
        let app = folder.app("new", "2.0.0", "14.0");
        fs::write(app.join("Contents/MacOS/crust"), "changed").unwrap();
        let zip = folder.zipped(&app);
        assert_eq!(
            result(&folder.place(), &zip, "2.0.0"),
            Some(Failure::Wrong),
            "changed after it was signed"
        );
        assert_eq!(folder.state(), only("1.0.0"));
    }

    #[test]
    fn what_would_not_start_is_not_installed() {
        let folder = Folder::new("start");
        let zip = folder.zipped(&folder.app("new", "2.0.0", "99.1"));
        let result = |zip: &Path| unpack(&folder.place(), zip, "2.0.0").err();
        assert_eq!(result(&zip), Some(Failure::System));
        fs::write(&zip, "half a down").unwrap();
        assert_eq!(result(&zip), Some(Failure::Download));
        assert_eq!(folder.state(), only("1.0.0"));
    }

    #[test]
    fn needs_a_certificate() {
        let signed = "designated => identifier \"a\" and certificate leaf = H\"05e5\"\n";
        let wanted = "identifier \"a\" and certificate leaf = H\"05e5\"";
        assert_eq!(designated(signed), Some(wanted));
        assert_eq!(designated("# designated => cdhash H\"eb01\"\n"), None);
        assert_eq!(designated("designated => identifier \"a\"\n"), None);
        assert_eq!(designated(""), None);
        // Neither has the one made here, nor has a program outside of an app.
        let folder = Folder::new("certificate");
        assert!(Installed::at(folder.place().app).is_none());
        assert!(Installed::at("/usr/bin/true".into()).is_none());
        assert!(Installed::find().is_none());
    }

    #[test]
    fn installs_only_what_was_checked() {
        let folder = Folder::new("links");
        let result = |zip: &Path| unpack(&folder.place(), zip, "2.0.0").err();
        // The signature of what the link leads to is right, but only the link would be installed.
        let app = folder.app("new", "2.0.0", "14.0");
        fs::rename(&app, app.with_file_name("Other.app")).unwrap();
        symlink("Other.app", &app).unwrap();
        assert_eq!(result(&folder.zipped_all("new")), Some(Failure::Wrong));
        fs::remove_file(&app).unwrap();
        symlink(app.with_file_name("Other.app"), &app).unwrap();
        fs::create_dir(folder.0.join("alone")).unwrap();
        fs::rename(&app, folder.0.join("alone").join(NAME)).unwrap();
        assert_eq!(result(&folder.zipped_all("alone")), Some(Failure::Wrong));
        let app = folder.app("inside", "2.0.0", "14.0");
        assert_eq!(result(&folder.zipped(&app)), None);
        let resources = app.join("Contents/Resources");
        fs::create_dir(&resources).unwrap();
        fs::write(resources.join("text"), "").unwrap();
        symlink("text", resources.join("link")).unwrap();
        run("/usr/bin/codesign", &["--force", "--sign", "-"], &app);
        let zip = folder.zipped(&app);
        assert_eq!(
            result(&zip),
            Some(Failure::Wrong),
            "although signed with it"
        );
        let app = folder.app("beside", "2.0.0", "14.0");
        fs::write(app.with_file_name("more"), "").unwrap();
        assert_eq!(result(&folder.zipped_all("beside")), Some(Failure::Wrong));
        assert_eq!(folder.state(), only("1.0.0"));
    }

    #[test]
    fn tidies_up_unless_another_one_is_loading() {
        let folder = Folder::new("tidy");
        let (place, zip) = (folder.place(), folder.zip("2.0.0"));
        // Quit in the middle of it.
        fs::create_dir_all(place.aside().join("new")).unwrap();
        place.tidy_up();
        assert_eq!(folder.state(), only("1.0.0"));
        let ready = Ready::begin(&place).unwrap();
        fs::write(place.aside().join("crust.zip"), "half a down").unwrap();
        place.tidy_up();
        assert!(place.aside().join("crust.zip").exists(), "still loading");
        assert_eq!(unpack(&place, &zip, "2.0.0").err(), Some(Failure::Busy));
        assert!(place.aside().join("crust.zip").exists());
        drop(ready);
        assert_eq!(folder.state(), only("1.0.0"));
        assert!(unpack(&place, &zip, "2.0.0").is_ok(), "it is done by now");
    }
}
