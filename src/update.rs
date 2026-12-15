//! Updating the AppImage from the main menu: the latest release is fetched
//! from GitHub and checked against its SHA256SUMS before it takes the place of
//! the running file. Only when asked: Ransack never looks by itself. Downloads
//! go through `curl` or `wget`, so no network code is built in. Copies installed
//! by a package manager are left to it.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use eframe::egui;
use nix::sys::{prctl, signal::Signal};

const RELEASES: &str = "https://github.com/a-kurczyn/ransack/releases";

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Latest,
    Updated(String),
}

/// What the update window shows.
enum State {
    Checking,
    Downloading(String),
    Done(Result<Outcome, String>),
}

#[derive(Default)]
pub struct Update {
    /// The AppImage this copy runs from, if it does.
    appimage: Option<PathBuf>,
    /// Whether the window is up. Closing it does not stop an update.
    open: bool,
    running: Option<Receiver<State>>,
    state: Option<State>,
    worker: Option<JoinHandle<()>>,
    downloader: Arc<Downloader>,
}

impl Update {
    pub fn detect() -> Self {
        let mut update = Self::default();
        update.appimage = own_appimage();
        update
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the window and, in an AppImage, looks for a newer release, unless
    /// one is being fetched or has already been put in place.
    pub fn ask(&mut self, ctx: &egui::Context) {
        self.open = true;
        let Some(appimage) = self.appimage.clone() else {
            return;
        };
        let updated = matches!(self.state, Some(State::Done(Ok(Outcome::Updated(_)))));
        if self.running.is_some() || updated {
            return;
        }
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        let downloader = Arc::clone(&self.downloader);
        self.worker = Some(std::thread::spawn(move || {
            let tell = |state| {
                let _ = tx.send(state);
                ctx.request_repaint();
            };
            let downloading = |version: &str| tell(State::Downloading(version.to_owned()));
            let current = env!("CARGO_PKG_VERSION");
            let fetch = |url: &str, to: &Path| downloader.download(url, to);
            tell(State::Done(update(
                &appimage,
                current,
                &fetch,
                &downloading,
            )));
        }));
        self.running = Some(rx);
        self.state = Some(State::Checking);
    }

    /// Draws the window while it is open.
    pub fn show(&mut self, ctx: &egui::Context) {
        while let Some(rx) = &self.running
            && let Ok(state) = rx.try_recv()
        {
            if matches!(state, State::Done(_)) {
                self.running = None;
            }
            self.state = Some(state);
        }
        if !self.open {
            return;
        }
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("update")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading("Check for updates");
            ui.add_space(8.0);
            let busy = |ui: &mut egui::Ui, text: String| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(text);
                });
            };
            match &self.state {
                _ if self.appimage.is_none() => {
                    ui.label("This copy was installed with a package manager; update it there.");
                }
                Some(State::Downloading(version)) => {
                    busy(ui, format!("Downloading version {version}…"));
                }
                Some(State::Done(Ok(Outcome::Latest))) => {
                    ui.label("This is the latest version.");
                }
                Some(State::Done(Ok(Outcome::Updated(version)))) => {
                    ui.strong(format!("Updated to version {version}"));
                }
                Some(State::Done(Err(why))) => {
                    ui.label("Could not update. Nothing was changed:");
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
                Some(State::Checking) | None => busy(ui, "Checking for updates…".into()),
            }
            ui.add_space(12.0);
            close = ui.button("Close").clicked();
        });
        if close || modal.should_close() {
            self.open = false;
        }
    }
}

/// Quitting in the middle of a download stops the downloader, and waits for the
/// partial file to be removed.
impl Drop for Update {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.downloader.quit();
            let _ = worker.join();
        }
    }
}

/// The AppImage holding the running program. `APPIMAGE` alone could be left in
/// the environment by another AppImage that started an installed Ransack, and
/// that file must not be replaced.
fn own_appimage() -> Option<PathBuf> {
    let appimage = PathBuf::from(std::env::var_os("APPIMAGE")?);
    let appdir = fs::canonicalize(std::env::var_os("APPDIR")?).ok()?;
    let exe = std::env::current_exe().ok()?;
    exe.starts_with(appdir)
        .then(|| fs::canonicalize(appimage).ok())
        .flatten()
}

/// Where the download goes: beside the AppImage, so that the final rename stays
/// on one filesystem.
fn partial_path(appimage: &Path) -> PathBuf {
    let folder = appimage.parent().unwrap_or(Path::new("/"));
    folder.join(format!(".Ransack-update-{}", std::process::id()))
}

/// Replaces `appimage` with the latest release if that is newer than `current`.
/// `fetch` writes what is at a URL to a file; `downloading` hears the version
/// about to be fetched.
fn update(
    appimage: &Path,
    current: &str,
    fetch: &dyn Fn(&str, &Path) -> Result<(), String>,
    downloading: &dyn Fn(&str),
) -> Result<Outcome, String> {
    let scratch = tempfile::tempdir().map_err(|e| format!("Cannot make a temporary file: {e}"))?;
    let list = scratch.path().join("SHA256SUMS");
    fetch(&format!("{RELEASES}/latest/download/SHA256SUMS"), &list)?;
    let list =
        fs::read_to_string(&list).map_err(|e| format!("Cannot read the release list: {e}"))?;
    let (latest, expected) =
        released(&list).ok_or("The latest release lists no AppImage with a checksum.")?;
    if !is_newer(&latest, current) {
        return Ok(Outcome::Latest);
    }

    let partial = Partial::create(partial_path(appimage)).map_err(|e| {
        let folder = appimage.parent().unwrap_or(Path::new("/"));
        format!("Cannot write in {}: {e}", folder.display())
    })?;
    downloading(&latest);
    let name = format!("Ransack-{latest}-x86_64.AppImage");
    fetch(
        &format!("{RELEASES}/download/v{latest}/{name}"),
        &partial.path,
    )?;
    if !sha256(&partial.path)?.eq_ignore_ascii_case(&expected) {
        return Err("The download does not match its checksum. Nothing was changed.".into());
    }
    let permissions = fs::metadata(appimage)
        .map_err(|e| format!("Cannot read {}: {e}", appimage.display()))?
        .permissions();
    fs::set_permissions(&partial.path, permissions)
        .and_then(|()| fs::rename(&partial.path, appimage))
        .map_err(|e| format!("Cannot replace {}: {e}", appimage.display()))?;
    Ok(Outcome::Updated(latest))
}

/// The download in progress. Removed when dropped; after the rename there is
/// nothing left to remove.
struct Partial {
    path: PathBuf,
}

impl Partial {
    fn create(path: PathBuf) -> std::io::Result<Self> {
        fs::File::create(&path)?;
        Ok(Self { path })
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// The `curl` or `wget` at work, kept where quitting can stop it.
#[derive(Default)]
struct Downloader(Mutex<Running>);

#[derive(Default)]
struct Running {
    child: Option<Child>,
    quitting: bool,
}

const QUITTING: &str = "Ransack is closing.";

impl Downloader {
    fn lock(&self) -> MutexGuard<'_, Running> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes what is at `url` to `to`.
    fn download(&self, url: &str, to: &Path) -> Result<(), String> {
        // Both give up on a connection that stalls, and neither takes plain http.
        let tools: [(&str, &[&str]); 2] = [
            (
                "curl",
                &[
                    "-fsSL",
                    "--proto",
                    "=https",
                    "--connect-timeout",
                    "20",
                    "--speed-limit",
                    "1",
                    "--speed-time",
                    "30",
                    "-o",
                ],
            ),
            (
                "wget",
                &["-q", "--https-only", "--timeout=30", "--tries=1", "-O"],
            ),
        ];
        for (tool, args) in tools {
            let mut command = Command::new(tool);
            command.args(args).arg(to).arg(url);
            match self.run(command) {
                Ok(status) if status.success() => return Ok(()),
                Ok(_) => {
                    return Err("Could not download from GitHub. Is there a connection?".into());
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(format!("Could not run {tool}: {e}")),
            }
        }
        Err("Updating needs curl or wget, and neither was found.".into())
    }

    /// Runs `command` to its end, or until [`Self::quit`].
    fn run(&self, mut command: Command) -> std::io::Result<ExitStatus> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Should Ransack be killed, the downloader goes with it.
        // SAFETY: between fork and exec this makes one system call, which
        // neither allocates nor takes a lock.
        unsafe {
            command.pre_exec(|| Ok(prctl::set_pdeathsig(Signal::SIGKILL)?));
        }
        {
            let mut running = self.lock();
            if running.quitting {
                return Err(std::io::Error::other(QUITTING));
            }
            running.child = Some(command.spawn()?);
        }
        loop {
            {
                let mut running = self.lock();
                let Some(child) = running.child.as_mut() else {
                    return Err(std::io::Error::other(QUITTING));
                };
                if let Some(status) = child.try_wait()? {
                    running.child = None;
                    return Ok(status);
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Stops the download in progress, and any that would follow.
    fn quit(&self) {
        let mut running = self.lock();
        running.quitting = true;
        if let Some(mut child) = running.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The file's SHA-256, as hex.
fn sha256(path: &Path) -> Result<String, String> {
    let out = Command::new("sha256sum")
        .arg(path)
        .output()
        .map_err(|e| format!("Checking the download needs sha256sum: {e}"))?;
    String::from_utf8_lossy(&out.stdout)
        .trim_start_matches('\\')
        .split_whitespace()
        .next()
        .filter(|_| out.status.success())
        .map(str::to_owned)
        .ok_or_else(|| "Checking the download failed.".into())
}

/// The version and checksum of the AppImage a SHA256SUMS lists.
fn released(list: &str) -> Option<(String, String)> {
    list.lines().find_map(|line| {
        let (hash, name) = line.split_once(char::is_whitespace)?;
        let version = name
            .trim_start()
            .trim_start_matches('*')
            .strip_prefix("Ransack-")?
            .strip_suffix("-x86_64.AppImage")?;
        version_numbers(version)?;
        (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| (version.to_owned(), hash.to_owned()))
    })
}

/// "1.2.3" as numbers, or None if it is not one.
fn version_numbers(version: &str) -> Option<Vec<u64>> {
    version.split('.').map(|n| n.parse().ok()).collect()
}

fn is_newer(latest: &str, current: &str) -> bool {
    matches!(
        (version_numbers(latest), version_numbers(current)),
        (Some(latest), Some(current)) if latest > current
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// The SHA-256 of "new".
    const NEW: &str = "11507a0e2f5e69d5dfa40a62a1bd7b6ee57e6bcd85c67c9b8431b36fff21c437";

    /// An installed "old" AppImage, and an update from a release of `version`
    /// whose list gives `hash` and whose AppImage holds "new".
    fn run(version: &str, hash: &str) -> (Result<Outcome, String>, String, usize) {
        let folder = tempfile::tempdir().unwrap();
        let appimage = folder.path().join("Ransack-x86_64.AppImage");
        fs::write(&appimage, "old").unwrap();
        fs::set_permissions(&appimage, fs::Permissions::from_mode(0o750)).unwrap();
        let fetch = |url: &str, to: &Path| {
            let body = if url.ends_with("SHA256SUMS") {
                format!("{hash}  Ransack-{version}-x86_64.AppImage\n")
            } else {
                assert!(url.ends_with(&format!("/v{version}/Ransack-{version}-x86_64.AppImage")));
                "new".into()
            };
            fs::write(to, body).map_err(|e| e.to_string())
        };
        let outcome = update(&appimage, "1.0.1", &fetch, &|_| {});
        assert_eq!(
            fs::metadata(&appimage).unwrap().permissions().mode() & 0o777,
            0o750
        );
        let files = fs::read_dir(folder.path()).unwrap().count();
        (outcome, fs::read_to_string(&appimage).unwrap(), files)
    }

    #[test]
    fn a_newer_release_replaces_the_appimage() {
        let (outcome, content, files) = run("1.0.10", NEW);
        assert_eq!(outcome, Ok(Outcome::Updated("1.0.10".into())));
        assert_eq!((content.as_str(), files), ("new", 1));
    }

    #[test]
    fn the_same_or_an_older_release_changes_nothing() {
        for version in ["1.0.1", "1.0.0"] {
            let (outcome, content, files) = run(version, NEW);
            assert_eq!(outcome, Ok(Outcome::Latest));
            assert_eq!((content.as_str(), files), ("old", 1));
        }
    }

    #[test]
    fn a_wrong_checksum_changes_nothing_and_leaves_nothing() {
        let (outcome, content, files) = run("2.0.0", &"0".repeat(64));
        assert!(outcome.unwrap_err().contains("checksum"));
        assert_eq!((content.as_str(), files), ("old", 1));
    }

    #[test]
    fn quitting_stops_the_downloader_and_any_after_it() {
        let downloader = Arc::new(Downloader::default());
        let other = Arc::clone(&downloader);
        let sleep = || {
            let mut command = Command::new("sleep");
            command.arg("60");
            command
        };
        let worker = std::thread::spawn(move || other.run(sleep()).is_err());
        while downloader.lock().child.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let started = std::time::Instant::now();
        downloader.quit();
        assert!(worker.join().unwrap(), "the download should report failure");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(downloader.run(sleep()).is_err());
    }

    #[test]
    fn only_the_appimage_line_of_the_list_counts() {
        let list =
            format!("{NEW}  ransack_9.9.9-1_amd64.deb\n{NEW} *Ransack-1.2.0-x86_64.AppImage");
        assert_eq!(released(&list), Some(("1.2.0".into(), NEW.into())));
        assert_eq!(released("abc  Ransack-1.2.0-x86_64.AppImage"), None);
        assert_eq!(
            released(&format!("{NEW}  Ransack-new-x86_64.AppImage")),
            None
        );
    }
}
