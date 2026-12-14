//! Directory walking, filtering, archive traversal and run control.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::SystemTime;

use chrono::TimeZone;
use flate2::read::MultiGzDecoder;
use ignore::{DirEntry, WalkBuilder, WalkState};

use crate::content::{self, Line, Matches};
use crate::extract;
use crate::matcher::Matcher;

/// The run stops after this many results to keep memory bounded.
pub const MAX_RESULTS: u64 = 100_000;
const MAX_ERRORS_KEPT: usize = 200;

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub root: PathBuf,
    pub name: Option<Matcher>,
    pub content: Option<Matcher>,
    pub subfolders: bool,
    pub archives: bool,
    /// Inclusive bounds in bytes.
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    /// Keeps files with `from <= modified < until`.
    pub modified_from: Option<SystemTime>,
    pub modified_until: Option<SystemTime>,
}

impl Query {
    fn metadata_ok(&self, name: &str, size: u64, modified: Option<SystemTime>) -> bool {
        self.name.as_ref().is_none_or(|m| m.is_match(name))
            && self.min_size.is_none_or(|min| size >= min)
            && self.max_size.is_none_or(|max| size <= max)
            && self
                .modified_from
                .is_none_or(|from| modified.is_some_and(|t| t >= from))
            && self
                .modified_until
                .is_none_or(|until| modified.is_some_and(|t| t < until))
    }
}

#[derive(Clone, Debug)]
pub struct Found {
    /// File on disk. For archive members this is the archive.
    pub path: PathBuf,
    /// Path inside the archive, if this is a member.
    pub member: Option<String>,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub hits: u64,
    pub lines: Vec<Line>,
}

/// Counters and controls shared between a running search and its caller.
#[derive(Default)]
pub struct Shared {
    pub checked: AtomicU64,
    pub checked_bytes: AtomicU64,
    pub found: AtomicU64,
    pub errors: AtomicU64,
    pub error_log: Mutex<Vec<String>>,
    pub truncated: AtomicBool,
    finished: AtomicBool,
    stopped: AtomicBool,
    paused: Mutex<bool>,
    resume: Condvar,
}

impl Shared {
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        self.set_paused(false);
    }

    pub fn set_paused(&self, paused: bool) {
        *self.paused.lock().unwrap() = paused;
        self.resume.notify_all();
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    /// Blocks while paused. False means the search should end.
    fn checkpoint(&self) -> bool {
        let mut paused = self.paused.lock().unwrap();
        while *paused {
            paused = self.resume.wait(paused).unwrap();
        }
        !self.is_stopped()
    }

    fn error(&self, context: impl std::fmt::Display, error: impl std::fmt::Display) {
        self.errors.fetch_add(1, Ordering::Relaxed);
        let mut log = self.error_log.lock().unwrap();
        if log.len() < MAX_ERRORS_KEPT {
            log.push(format!("{context}: {error}"));
        }
    }
}

/// A running search. Dropping it stops the workers.
pub struct Handle {
    pub results: Receiver<Found>,
    pub shared: Arc<Shared>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

pub fn spawn(query: Query) -> Handle {
    let (tx, rx) = sync_channel(1024);
    let shared = Arc::new(Shared::default());
    let worker = Arc::clone(&shared);
    std::thread::spawn(move || {
        run(&query, &worker, &tx);
        drop(tx);
        worker.finished.store(true, Ordering::Release);
    });
    Handle {
        results: rx,
        shared,
    }
}

struct Run<'a> {
    query: &'a Query,
    shared: &'a Shared,
    tx: &'a SyncSender<Found>,
}

fn run(query: &Query, shared: &Shared, tx: &SyncSender<Found>) {
    let ctx = Run { query, shared, tx };
    // Kernel pseudo-filesystems can block or never end. Search them only when
    // the chosen folder is inside one.
    let root = query
        .root
        .canonicalize()
        .unwrap_or_else(|_| query.root.clone());
    let pseudo: Vec<&Path> = ["/proc", "/sys", "/dev"]
        .into_iter()
        .map(Path::new)
        .filter(|p| !root.starts_with(p))
        .collect();

    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    let mut builder = WalkBuilder::new(&root);
    builder
        .standard_filters(false)
        .follow_links(false)
        .max_depth((!query.subfolders).then_some(1))
        .threads(threads)
        .filter_entry(move |e| !pseudo.iter().any(|p| e.path() == *p));
    builder.build_parallel().run(|| {
        Box::new(|entry| {
            if !ctx.shared.checkpoint() {
                return WalkState::Quit;
            }
            match entry {
                Ok(entry) => ctx.visit(&entry),
                Err(e) => ctx.shared.error("walk", e),
            }
            WalkState::Continue
        })
    });
}

impl Run<'_> {
    fn visit(&self, entry: &DirEntry) {
        // Regular files only: FIFOs and devices would block.
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            return;
        }
        let path = entry.path();
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(e) => return self.shared.error(path.display(), e),
        };
        let name = entry.file_name().to_string_lossy();
        let (size, modified) = (meta.len(), meta.modified().ok());
        self.count(size);

        if self.query.metadata_ok(&name, size, modified) {
            let matches = match &self.query.content {
                None => Some(Matches::default()),
                Some(matcher) => match File::open(path) {
                    Ok(file) => self.search_stream(&name, file, matcher, path.display()),
                    Err(e) => {
                        self.shared.error(path.display(), e);
                        None
                    }
                },
            };
            if let Some(matches) = matches {
                self.emit(path, None, size, modified, matches);
            }
        }

        if self.query.archives
            && let Some(archive) = archive_kind(&name)
            && let Err(e) = self.search_archive(path, archive)
        {
            self.shared.error(path.display(), e);
        }
    }

    fn count(&self, size: u64) {
        self.shared.checked.fetch_add(1, Ordering::Relaxed);
        self.shared.checked_bytes.fetch_add(size, Ordering::Relaxed);
    }

    /// `Some` only if the content matched.
    fn search_stream(
        &self,
        name: &str,
        reader: impl Read,
        matcher: &Matcher,
        context: impl std::fmt::Display,
    ) -> Option<Matches> {
        let keep_going = || self.shared.checkpoint();
        let result = match extract::kind(name) {
            Some(kind) => extract::read_limited(reader)
                .and_then(|data| extract::text(kind, &data))
                .and_then(|text| {
                    content::scan(text.as_bytes(), matcher, &keep_going).map_err(|e| e.to_string())
                }),
            None => content::scan(reader, matcher, &keep_going).map_err(|e| e.to_string()),
        };
        match result {
            Ok(found) => found.filter(|m| m.hits > 0),
            Err(e) => {
                self.shared.error(context, e);
                None
            }
        }
    }

    fn emit(
        &self,
        path: &Path,
        member: Option<String>,
        size: u64,
        modified: Option<SystemTime>,
        matches: Matches,
    ) {
        if self.shared.is_stopped() {
            return;
        }
        if self.shared.found.fetch_add(1, Ordering::Relaxed) >= MAX_RESULTS {
            self.shared.found.fetch_sub(1, Ordering::Relaxed);
            self.shared.truncated.store(true, Ordering::Relaxed);
            self.shared.stop();
            return;
        }
        // Fails only when the caller has gone away.
        let _ = self.tx.send(Found {
            path: path.to_owned(),
            member,
            size,
            modified,
            hits: matches.hits,
            lines: matches.lines,
        });
    }

    fn search_member(
        &self,
        archive: &Path,
        member: String,
        size: u64,
        modified: Option<SystemTime>,
        reader: impl Read,
    ) {
        let name = member.rsplit('/').next().unwrap_or(&member).to_owned();
        self.count(size);
        if !self.query.metadata_ok(&name, size, modified) {
            return;
        }
        let matches = match &self.query.content {
            None => Some(Matches::default()),
            Some(matcher) => {
                let context = format!("{} [{member}]", archive.display());
                self.search_stream(&name, reader, matcher, context)
            }
        };
        if let Some(matches) = matches {
            self.emit(archive, Some(member), size, modified, matches);
        }
    }

    fn search_archive(&self, path: &Path, kind: Archive) -> Result<(), String> {
        let file = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
        match kind {
            Archive::Zip => {
                let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
                for i in 0..zip.len() {
                    if !self.shared.checkpoint() {
                        break;
                    }
                    let entry = match zip.by_index(i) {
                        Ok(entry) => entry,
                        // Encrypted or unsupported members do not end the archive.
                        Err(e) => {
                            self.shared.error(path.display(), e);
                            continue;
                        }
                    };
                    if !entry.is_file() {
                        continue;
                    }
                    let member = entry.name().map_err(|e| e.to_string())?.into_owned();
                    let modified = entry.last_modified().and_then(zip_time);
                    self.search_member(path, member, entry.size(), modified, entry);
                }
                Ok(())
            }
            Archive::Tar => self.search_tar(path, file),
            Archive::TarGz => self.search_tar(path, MultiGzDecoder::new(file)),
        }
    }

    fn search_tar(&self, path: &Path, reader: impl Read) -> Result<(), String> {
        let mut tar = tar::Archive::new(reader);
        for entry in tar.entries().map_err(|e| e.to_string())? {
            if !self.shared.checkpoint() {
                break;
            }
            let entry = entry.map_err(|e| e.to_string())?;
            if !entry.header().entry_type().is_file() {
                continue;
            }
            let member = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
            let modified = entry
                .header()
                .mtime()
                .ok()
                .map(|s| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s));
            let size = entry.size();
            self.search_member(path, member, size, modified, entry);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Archive {
    Zip,
    Tar,
    TarGz,
}

fn archive_kind(name: &str) -> Option<Archive> {
    let name = name.to_ascii_lowercase();
    if name.ends_with(".zip") || name.ends_with(".jar") {
        Some(Archive::Zip)
    } else if name.ends_with(".tar") {
        Some(Archive::Tar)
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Some(Archive::TarGz)
    } else {
        None
    }
}

/// Zip stores local wall-clock time.
fn zip_time(t: zip::DateTime) -> Option<SystemTime> {
    chrono::Local
        .with_ymd_and_hms(
            t.year().into(),
            t.month().into(),
            t.day().into(),
            t.hour().into(),
            t.minute().into(),
            t.second().into(),
        )
        .earliest()
        .map(SystemTime::from)
}
