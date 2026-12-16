//! Directory walking, filtering, archive traversal and run control.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata, OpenOptions};
use std::hash::{BuildHasher, RandomState};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::SystemTime;

use bzip2::read::MultiBzDecoder;
use chrono::TimeZone;
use flate2::read::MultiGzDecoder;
use ignore::{DirEntry, WalkBuilder, WalkParallel, WalkState};
use lzma_rust2::XzReader;
use rars::ArchiveReadOptions;
use sevenz_rust2::{ArchiveReader, EntryDecision, NtTime, Password};
use tempfile::SpooledTempFile;

use crate::volumes::{self, Joined, Volumes};

use crate::content::{self, Line, Matches, Resume, split};
use crate::disk;
use crate::extract;
use crate::matcher::Matcher;
use crate::ownership::Permissions;

/// The run stops after this many results to keep memory bounded.
const MAX_ERRORS_KEPT: usize = 200;
/// Archives inside archives are opened this deep. Some are built to contain
/// themselves, so there has to be an end.
pub const MAX_DEPTH: usize = 16;
/// Unless the query says otherwise, the most that is unpacked from one file.
pub const UNPACK_LIMIT: u64 = 4 << 30;
/// An inner archive up to this size is held in memory, a larger one on disk.
const NESTED_IN_MEMORY: usize = 32 << 20;
/// Most memory a 7z archive may ask for to be decompressed, in KiB.
const SEVENZ_MEMORY_KIB: usize = 1 << 20;

/// Files picked out of an earlier result list, searched instead of a folder.
#[derive(Debug, Default)]
pub struct Selection {
    items: Vec<Item>,
    entries: usize,
}

#[derive(Debug)]
struct Item {
    path: PathBuf,
    /// The file itself was picked.
    whole: bool,
    /// Picked from inside it, when it is an archive.
    members: HashSet<String>,
}

impl Selection {
    /// Takes `(file, archive member)` pairs, merging repeats of a file.
    pub fn new<'a>(entries: impl IntoIterator<Item = (&'a Path, Option<&'a str>)>) -> Self {
        let mut selection = Self::default();
        let mut index = HashMap::new();
        for (path, member) in entries {
            let i = *index.entry(path).or_insert_with(|| {
                selection.items.push(Item {
                    path: path.to_owned(),
                    whole: false,
                    members: HashSet::new(),
                });
                selection.items.len() - 1
            });
            let item = &mut selection.items[i];
            let new = match member {
                Some(member) => item.members.insert(member.to_owned()),
                None => !std::mem::replace(&mut item.whole, true),
            };
            selection.entries += usize::from(new);
        }
        selection
    }

    /// How many files and archive members were picked.
    pub fn len(&self) -> usize {
        self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries == 0
    }

    fn on_hard_disk(&self) -> bool {
        let folders: HashSet<&Path> = self.items.iter().filter_map(|i| i.path.parent()).collect();
        folders.into_iter().any(disk::is_rotational)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub root: PathBuf,
    /// Further folders searched in the same run.
    pub more_roots: Vec<PathBuf>,
    /// When set, only these are searched; `root` and `subfolders` are ignored.
    pub selection: Option<Arc<Selection>>,
    pub name: Option<Matcher>,
    pub content: Option<Matcher>,
    pub subfolders: bool,
    /// Stop reading a text file at its first match, leaving its hits and lines
    /// for [`details`]. Documents, archive members, binaries, UTF-16 files and
    /// boolean or hex searches are read in full all the same.
    pub first_only: bool,
    /// Extract text from PDF and office files; otherwise their contents are skipped.
    pub documents: bool,
    /// Also search the text inside binary files.
    pub binaries: bool,
    pub archives: bool,
    /// Largest file that is unpacked to be searched: an archive inside an
    /// archive, or a file in a solid or split RAR. `None` for [`UNPACK_LIMIT`].
    pub unpack_limit: Option<u64>,
    /// Inclusive bounds in bytes.
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    pub modified: DateRange,
    pub created: DateRange,
    pub accessed: DateRange,
    pub owner: Option<u32>,
    pub group: Option<u32>,
    pub permissions: Option<Permissions>,
}

/// Keeps files with `from <= time < until`. A file whose time is unknown is
/// dropped when either bound is set.
#[derive(Clone, Copy, Debug, Default)]
pub struct DateRange {
    pub from: Option<SystemTime>,
    pub until: Option<SystemTime>,
}

impl DateRange {
    fn contains(&self, time: Option<SystemTime>) -> bool {
        self.from.is_none_or(|from| time.is_some_and(|t| t >= from))
            && self
                .until
                .is_none_or(|until| time.is_some_and(|t| t < until))
    }
}

#[derive(Clone, Copy, Default)]
struct Facts {
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    accessed: Option<SystemTime>,
    uid: Option<u32>,
    gid: Option<u32>,
    mode: Option<u32>,
}

impl Facts {
    fn of(meta: &Metadata) -> Self {
        Self {
            modified: meta.modified().ok(),
            created: meta.created().ok(),
            accessed: meta.accessed().ok(),
            uid: Some(meta.uid()),
            gid: Some(meta.gid()),
            mode: Some(meta.mode()),
        }
    }
}

impl Query {
    fn metadata_ok(&self, name: &str, size: u64, facts: Facts) -> bool {
        self.name.as_ref().is_none_or(|m| m.is_match(name))
            && self.min_size.is_none_or(|min| size >= min)
            && self.max_size.is_none_or(|max| size <= max)
            && self.modified.contains(facts.modified)
            && self.created.contains(facts.created)
            && self.accessed.contains(facts.accessed)
            && self.owner.is_none_or(|id| facts.uid == Some(id))
            && self.group.is_none_or(|id| facts.gid == Some(id))
            && self
                .permissions
                .is_none_or(|p| facts.mode.is_some_and(|mode| p.matches(mode)))
    }

    fn skips_contents(&self, name: &str) -> bool {
        // A byte search reads files as they are, so none need extracting.
        self.content.as_ref().is_some_and(|m| !m.is_bytes())
            && !self.documents
            && extract::kind(name).is_some()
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
    /// Unknown for archive members, and on some filesystems.
    pub created: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub hits: u64,
    pub lines: Vec<Line>,
    /// Set when the hits and lines have not been collected yet.
    pub partial: Option<Resume>,
    /// Why it could not be read. Such an entry is not known to match.
    pub error: Option<String>,
}

/// Counters and controls shared between a running search and its caller.
#[derive(Default)]
pub struct Shared {
    pub checked: AtomicU64,
    /// How much of the search is done, out of [`WHOLE`].
    done: AtomicU64,
    pub found: AtomicU64,
    pub errors: AtomicU64,
    pub error_log: Mutex<Vec<String>>,
    /// How many threads are searching, and whether that was cut for a hard disk.
    pub threads: AtomicUsize,
    pub hard_disk: AtomicBool,
    /// Threads reading file contents now.
    busy: AtomicUsize,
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

    /// How much of the search is done, from 0 to 1. Every folder's share is
    /// split evenly among what it holds, so this needs no count of the files
    /// beforehand, and moves faster through some folders than others.
    pub fn progress(&self) -> f32 {
        // Files can appear while the search runs.
        let done = self.done.load(Ordering::Relaxed).min(WHOLE);
        (done as f64 / WHOLE as f64) as f32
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
        // A read that fails after Stop is no part of what is on screen.
        if self.is_stopped() {
            return;
        }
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

/// Collects the hits and lines of a result that `query` left partial. The
/// handle yields at most one result for it: none if it no longer matches.
pub fn details(query: &Query, found: &Found) -> Handle {
    // Only what decides how contents are read: it has passed the filters.
    let only = Query {
        root: found.path.clone(),
        content: query.content.clone(),
        documents: query.documents,
        binaries: query.binaries,
        unpack_limit: query.unpack_limit,
        selection: Some(Arc::new(Selection::new([(
            found.path.as_path(),
            found.member.as_deref(),
        )]))),
        ..Query::default()
    };
    let resume = found.partial.filter(|from| from.offset > 0);
    match resume {
        Some(from) if found.member.is_none() => resume_file(only, found, from),
        _ => spawn(only),
    }
}

/// Reads a text file on from the first match.
fn resume_file(query: Query, found: &Found, from: Resume) -> Handle {
    let (tx, rx) = sync_channel(1);
    let shared = Arc::new(Shared::default());
    let worker = Arc::clone(&shared);
    let found = found.clone();
    std::thread::spawn(move || {
        // Looked at here, as it can stall. A changed file is read afresh.
        let unchanged = std::fs::metadata(&found.path)
            .is_ok_and(|m| m.len() == found.size && m.modified().ok() == found.modified);
        if !unchanged {
            run(&query, &worker, &tx);
            drop(tx);
            worker.finished.store(true, Ordering::Release);
            return;
        }
        let ctx = Run {
            query: &query,
            shared: &worker,
            tx: &tx,
        };
        let facts = Facts {
            modified: found.modified,
            created: found.created,
            accessed: found.accessed,
            ..Facts::default()
        };
        let threads = if disk::is_rotational(&found.path) {
            1
        } else {
            std::thread::available_parallelism().map_or(4, |n| n.get())
        };
        worker.threads.store(threads, Ordering::Relaxed);
        // The thread doing this is one of them.
        worker.busy.store(1, Ordering::Relaxed);
        let matches = match &query.content {
            Some(matcher) if threads > 1 && found.size >= SPLIT_FROM => {
                ctx.split_scan(&found.path, found.size, matcher, Some(from))
            }
            Some(matcher) => open(&found.path).and_then(|mut file| {
                file.seek(SeekFrom::Start(from.offset))?;
                content::scan_rest(file, matcher, from, &|| worker.checkpoint())
            }),
            None => Ok(None),
        };
        match matches {
            Ok(Some(matches)) => ctx.emit(&found.path, None, found.size, facts, matches),
            Ok(None) => {}
            Err(e) => ctx.unreadable(&found.path, None, found.size, facts, e.to_string()),
        }
        drop(tx);
        worker.finished.store(true, Ordering::Release);
    });
    Handle {
        results: rx,
        shared,
    }
}

/// Files this large are read on several threads.
const SPLIT_FROM: u64 = 2 * split::PIECE;

struct Run<'a> {
    query: &'a Query,
    shared: &'a Arc<Shared>,
    tx: &'a SyncSender<Found>,
}

fn run(query: &Query, shared: &Arc<Shared>, tx: &SyncSender<Found>) {
    let ctx = Run { query, shared, tx };
    let roots = distinct_roots(query);
    // A hard disk loses time seeking between files, so it gets a single
    // reader. Anything else gets every core.
    let hard_disk = match &query.selection {
        Some(selection) => selection.on_hard_disk(),
        None => std::iter::once(&query.root)
            .chain(&query.more_roots)
            .any(|root| disk::is_rotational(root)),
    };
    let threads = if hard_disk {
        1
    } else {
        std::thread::available_parallelism().map_or(4, |n| n.get())
    };
    shared.hard_disk.store(hard_disk, Ordering::Relaxed);
    shared.threads.store(threads, Ordering::Relaxed);
    if let Some(selection) = &query.selection {
        return ctx.run_selection(selection, threads);
    }
    walk(query, shared, tx, &roots, threads);
}

/// The whole of a search, in the units its progress is kept in.
const WHOLE: u64 = 1 << 62;

fn walker(query: &Query, roots: &[PathBuf], threads: usize) -> WalkParallel {
    let mut builder = WalkBuilder::new(&roots[0]);
    for root in &roots[1..] {
        builder.add(root);
    }
    builder
        .standard_filters(false)
        .follow_links(false)
        .max_depth((!query.subfolders).then_some(1))
        // A folder asked for by name is searched even if it is one.
        .filter_entry(|e| e.depth() == 0 || !is_pseudo(e.path()))
        .threads(threads);
    builder.build_parallel()
}

fn is_pseudo(path: &Path) -> bool {
    // Compared as text: splitting every path into parts is slow.
    PSEUDO.iter().any(|p| path.as_os_str() == *p)
}

/// What each entry of a walk is worth towards its progress.
struct Shares {
    root: u64,
    /// By folder, what each thing directly in it is worth. Keyed by a hash of
    /// the path, to stay small on a drive with a million folders.
    of: RwLock<HashMap<u64, u64>>,
    hasher: RandomState,
}

impl Shares {
    fn new(roots: usize) -> Self {
        Self {
            root: WHOLE / roots as u64,
            of: RwLock::default(),
            hasher: RandomState::new(),
        }
    }

    /// Called once for every entry, a folder before what is in it. Returns
    /// what is finished with the entry itself: all of its share, unless it is
    /// a folder whose contents are still to come and will bring it in.
    fn finished(&self, entry: &DirEntry, subfolders: bool) -> u64 {
        let path = entry.path();
        let share = match path.parent() {
            _ if entry.depth() == 0 => self.root,
            Some(parent) => {
                let key = self.hasher.hash_one(parent);
                self.of.read().unwrap().get(&key).copied().unwrap_or(0)
            }
            None => 0,
        };
        let entered =
            entry.file_type().is_some_and(|t| t.is_dir()) && (subfolders || entry.depth() == 0);
        if !entered {
            return share;
        }
        let inside = std::fs::read_dir(path).map_or(0, |entries| {
            // Only the top of the filesystem has any to leave out.
            let top = path.parent().is_none();
            let walked = |e: &std::fs::DirEntry| !(top && is_pseudo(&e.path()));
            entries.filter(|e| e.as_ref().is_ok_and(walked)).count() as u64
        });
        if inside == 0 {
            return share;
        }
        let key = self.hasher.hash_one(path);
        self.of.write().unwrap().insert(key, share / inside);
        0
    }
}

fn walk(
    query: &Query,
    shared: &Arc<Shared>,
    tx: &SyncSender<Found>,
    roots: &[PathBuf],
    threads: usize,
) {
    let shares = &Shares::new(roots.len());
    walker(query, roots, threads).run(|| {
        // Threads sharing a regex wait on each other for its scratch memory.
        let own = query.clone();
        Box::new(move |entry| {
            let ctx = Run {
                query: &own,
                shared,
                tx,
            };
            if !ctx.shared.checkpoint() {
                return WalkState::Quit;
            }
            match entry {
                Ok(entry) => {
                    ctx.visit(&entry);
                    let finished = shares.finished(&entry, own.subfolders);
                    if finished > 0 {
                        shared.done.fetch_add(finished, Ordering::Relaxed);
                    }
                }
                Err(e) => ctx.unwalkable(&e),
            }
            WalkState::Continue
        })
    });
}

/// Kernel pseudo-filesystems can block or never end. They are searched only
/// when asked for.
const PSEUDO: [&str; 3] = ["/proc", "/sys", "/dev"];

/// The folders to walk, without those another one already covers, so that no
/// file is checked twice. Never empty.
fn distinct_roots(query: &Query) -> Vec<PathBuf> {
    // Device and inode also see through bind mounts.
    let identity = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    let same = |a: &Path, b: &Path| a == b || identity(a).is_some_and(|id| Some(id) == identity(b));
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in std::iter::once(&query.root).chain(&query.more_roots) {
        let root = root.canonicalize().unwrap_or_else(|_| root.clone());
        if !roots.iter().any(|seen| same(seen, &root)) {
            roots.push(root);
        }
    }
    let covers = |outer: &Path, inner: &Path| {
        query.subfolders
            && inner.ancestors().skip(1).any(|above| same(above, outer))
            // The walk of `outer` would not enter these.
            && !PSEUDO
                .iter()
                .any(|p| inner.starts_with(p) && !outer.starts_with(p))
    };
    roots
        .iter()
        .filter(|inner| !roots.iter().any(|outer| covers(outer, inner)))
        .cloned()
        .collect()
}

/// Opens without updating the access time where the system allows it, so that
/// searching does not disturb the "accessed" filter.
pub(crate) fn open(path: &Path) -> std::io::Result<File> {
    const O_NOATIME: i32 = 0o1000000;
    OpenOptions::new()
        .read(true)
        .custom_flags(O_NOATIME)
        .open(path)
        // Only the owner may ask for it.
        .or_else(|_| File::open(path))
}

impl Run<'_> {
    fn run_selection(&self, selection: &Selection, threads: usize) {
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    while self.shared.checkpoint() {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = selection.items.get(i) else {
                            break;
                        };
                        self.visit_item(item);
                        let share = WHOLE / selection.items.len() as u64;
                        self.shared.done.fetch_add(share, Ordering::Relaxed);
                    }
                });
            }
        });
    }

    /// Picked members need their own pass, unless the whole archive is about
    /// to be searched anyway.
    fn searches_members(&self, item: &Item) -> bool {
        !item.members.is_empty() && !(item.whole && self.query.archives)
    }

    fn visit_item(&self, item: &Item) {
        let path = item.path.as_path();
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) => return self.unreadable(path, None, 0, Facts::default(), e.to_string()),
        };
        // A folder is in the list only when it could not be opened.
        if meta.is_dir() {
            if let Err(e) = std::fs::read_dir(path) {
                self.unreadable(path, None, 0, Facts::default(), e.to_string());
            }
            return;
        }
        if !meta.is_file() {
            return;
        }
        let name = file_name(path);
        if item.whole {
            self.visit_file(path, &name, &meta);
        }
        if self.searches_members(item)
            && let Err(e) = self.search_file_archive(path, &name, Some(&item.members))
        {
            self.unreadable(path, None, meta.len(), Facts::of(&meta), e);
        }
    }

    fn visit(&self, entry: &DirEntry) {
        // Regular files only: FIFOs and devices would block.
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            return;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy();
        let q = self.query;
        // A file whose name rules it out is only counted: nothing about it is
        // looked up. It may still be an archive with matching names inside.
        if q.name.as_ref().is_some_and(|m| !m.is_match(&name)) {
            self.count();
            if q.archives
                && let Err(e) = self.search_file_archive(path, &name, None)
            {
                let meta = entry.metadata();
                let (size, facts) = meta.map_or_else(
                    |_| (0, Facts::default()),
                    |meta| (meta.len(), Facts::of(&meta)),
                );
                self.unreadable(path, None, size, facts, e);
            }
            return;
        }
        // When the file is going to be opened whatever its metadata says, the
        // metadata is taken from the open file: no second walk of the path.
        let opens_anyway = q.content.is_some()
            && q.min_size.is_none()
            && q.max_size.is_none()
            && q.modified.from.is_none()
            && q.modified.until.is_none()
            && q.created.from.is_none()
            && q.created.until.is_none()
            && q.accessed.from.is_none()
            && q.accessed.until.is_none()
            && q.owner.is_none()
            && q.group.is_none()
            && q.permissions.is_none()
            && !q.skips_contents(&name);
        if opens_anyway
            && let Ok(file) = open(path)
            && let Ok(meta) = file.metadata()
            && meta.is_file()
        {
            return self.visit_file_with(path, &name, &meta, Some(file));
        }
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(e) => return self.unreadable(path, None, 0, Facts::default(), e.to_string()),
        };
        self.visit_file(path, &name, &meta);
    }

    fn visit_file(&self, path: &Path, name: &str, meta: &Metadata) {
        self.visit_file_with(path, name, meta, None);
    }

    fn visit_file_with(&self, path: &Path, name: &str, meta: &Metadata, opened: Option<File>) {
        let (size, facts) = (meta.len(), Facts::of(meta));
        self.count();

        let mut failed = false;
        if !self.query.skips_contents(name) && self.query.metadata_ok(name, size, facts) {
            // Counted so that large files know how many threads are free.
            self.shared.busy.fetch_add(1, Ordering::Relaxed);
            let matches = match &self.query.content {
                None => Ok(Some(Matches::default())),
                // Stopping at the size spares a read call per file just to
                // learn that it has ended. Zero is what `/proc` reports.
                Some(matcher) if self.splits(name, size, matcher) => self
                    .split_scan(path, size, matcher, None)
                    .map_err(|e| e.to_string()),
                Some(matcher) => opened
                    .map_or_else(|| open(path), Ok)
                    .map_err(|e| e.to_string())
                    .and_then(|file| {
                        let limit = if size > 0 { size } else { u64::MAX };
                        let first = self.query.first_only;
                        self.search_stream(name, file.take(limit), matcher, first)
                    }),
            };
            self.shared.busy.fetch_sub(1, Ordering::Relaxed);
            match matches {
                Ok(Some(matches)) => self.emit(path, None, size, facts, matches),
                Ok(None) => {}
                Err(e) => {
                    failed = true;
                    self.unreadable(path, None, size, facts, e);
                }
            }
        }

        // A file that could not be read is not reported a second time.
        if !failed
            && self.query.archives
            && let Err(e) = self.search_file_archive(path, name, None)
        {
            self.unreadable(path, None, size, facts, e);
        }
    }

    /// A folder or file the walk itself could not get at.
    fn unwalkable(&self, error: &ignore::Error) {
        match error_path(error) {
            Some(path) => {
                let reason = error
                    .io_error()
                    .map_or_else(|| error.to_string(), ToString::to_string);
                self.unreadable(path, None, 0, Facts::default(), reason);
            }
            None => self.shared.error("walk", error),
        }
    }

    fn unreadable(
        &self,
        path: &Path,
        member: Option<String>,
        size: u64,
        facts: Facts,
        reason: String,
    ) {
        let context = match &member {
            Some(member) => format!("{} [{member}]", path.display()),
            None => path.display().to_string(),
        };
        self.shared.error(context, &reason);
        if self.shared.is_stopped() {
            return;
        }
        let _ = self.tx.send(Found {
            path: path.to_owned(),
            member,
            size,
            modified: facts.modified,
            created: facts.created,
            accessed: facts.accessed,
            hits: 0,
            lines: Vec::new(),
            partial: None,
            error: Some(reason),
        });
    }

    fn count(&self) {
        self.shared.checked.fetch_add(1, Ordering::Relaxed);
    }

    /// Whether a file is worth reading on several threads. A hard disk has
    /// only the one.
    fn splits(&self, name: &str, size: u64, matcher: &Matcher) -> bool {
        size >= SPLIT_FROM
            && self.shared.threads.load(Ordering::Relaxed) > 1
            && !matcher.is_bytes()
            && extract::kind(name).is_none()
    }

    fn split_scan(
        &self,
        path: &Path,
        size: u64,
        matcher: &Matcher,
        from: Option<Resume>,
    ) -> std::io::Result<Option<Matches>> {
        let job = split::Job {
            path,
            size,
            matcher,
            binaries: self.query.binaries,
            first: self.query.first_only && from.is_none(),
            from,
            piece: split::PIECE,
        };
        let crew = split::Crew {
            busy: &self.shared.busy,
            limit: self.shared.threads.load(Ordering::Relaxed),
        };
        split::scan(&job, &crew, &open, &|| self.shared.checkpoint())
    }

    /// `Some` only if the content matched.
    fn search_stream(
        &self,
        name: &str,
        reader: impl Read,
        matcher: &Matcher,
        first: bool,
    ) -> Result<Option<Matches>, String> {
        let keep_going = || self.shared.checkpoint();
        let binaries = self.query.binaries;
        let kind = extract::kind(name).filter(|_| !matcher.is_bytes());
        match kind {
            Some(kind) => extract::read_limited(reader)
                .and_then(|data| extract::text(kind, &data))
                .and_then(|text| {
                    content::scan(text.as_bytes(), matcher, &keep_going).map_err(|e| e.to_string())
                }),
            None => content::scan_with(reader, matcher, binaries, first, &keep_going)
                .map_err(|e| e.to_string()),
        }
    }

    fn emit(&self, path: &Path, member: Option<String>, size: u64, facts: Facts, matches: Matches) {
        if self.shared.is_stopped() {
            return;
        }
        self.shared.found.fetch_add(1, Ordering::Relaxed);
        // Fails only when the caller has gone away.
        let _ = self.tx.send(Found {
            path: path.to_owned(),
            member,
            size,
            modified: facts.modified,
            created: facts.created,
            accessed: facts.accessed,
            hits: matches.hits,
            lines: matches.lines,
            partial: matches.partial,
            error: None,
        });
    }

    fn search_member(
        &self,
        archive: &Path,
        member: String,
        size: u64,
        facts: Facts,
        reader: impl Read,
    ) {
        let name = member.rsplit('/').next().unwrap_or(&member).to_owned();
        self.count();
        if self.query.skips_contents(&name) || !self.query.metadata_ok(&name, size, facts) {
            return;
        }
        let matches = match &self.query.content {
            None => Ok(Some(Matches::default())),
            Some(matcher) => self.search_stream(&name, reader, matcher, false),
        };
        match matches {
            Ok(Some(matches)) => {
                self.emit(archive, Some(member), size, facts, matches);
            }
            Ok(None) => {}
            Err(e) => self.unreadable(archive, Some(member), size, facts, e),
        }
    }

    /// Searches one entry and, when it is itself an archive, what it holds.
    fn archive_entry(
        &self,
        at: &Inside,
        name: &str,
        size: u64,
        facts: Facts,
        mut reader: impl Read,
    ) {
        let member = format!("{}{name}", at.prefix);
        let wanted = at.picked(&member);
        let Some(kind) = archive_kind(&member).filter(|_| at.leads_to_picked(&member)) else {
            if wanted {
                self.search_member(at.path, member, size, facts, reader);
            }
            return;
        };
        let refused = if at.depth >= MAX_DEPTH {
            Some(format!("not opened: more than {MAX_DEPTH} archives deep"))
        } else if size > self.unpack_limit() {
            Some(too_large(self.unpack_limit()))
        } else {
            None
        };
        if let Some(reason) = refused {
            if wanted {
                self.search_member(at.path, member.clone(), size, facts, reader);
            }
            return self.unreadable(at.path, Some(member), size, facts, reason);
        }
        // Unpacked first: it is read once as a member and again as an archive.
        let result = self.unpack(&mut reader).and_then(|mut inner| {
            if wanted {
                self.search_member(at.path, member.clone(), size, facts, &mut inner);
                inner.rewind().map_err(|e| e.to_string())?;
            }
            let below = Inside {
                prefix: format!("{member}/"),
                depth: at.depth + 1,
                ..at.clone()
            };
            self.scan_archive(&below, kind, inner)
        });
        if let Err(e) = result {
            self.unreadable(at.path, Some(member), size, facts, plain_reason(e));
        }
    }

    fn unpack_limit(&self) -> u64 {
        self.query.unpack_limit.unwrap_or(UNPACK_LIMIT)
    }

    /// Copies an inner archive somewhere it can be read from any position.
    fn unpack(&self, reader: &mut impl Read) -> Result<SpooledTempFile, String> {
        let mut copy = spool();
        let mut chunk = vec![0; 64 << 10];
        let mut total = 0;
        while self.shared.checkpoint() {
            let read = reader.read(&mut chunk).map_err(|e| e.to_string())?;
            if read == 0 {
                break;
            }
            total += read as u64;
            // The size an archive declares cannot be trusted.
            if total > self.unpack_limit() {
                return Err(too_large(self.unpack_limit()));
            }
            copy.write_all(&chunk[..read]).map_err(|e| e.to_string())?;
        }
        copy.rewind().map_err(|e| e.to_string())?;
        Ok(copy)
    }

    /// Searches inside a file on disk, if it is an archive or starts a set of
    /// volumes. `only` limits the search to those members.
    fn search_file_archive(
        &self,
        path: &Path,
        file_name: &str,
        only: Option<&HashSet<String>>,
    ) -> Result<(), String> {
        let name = volumes::archive_name(file_name);
        let Some(kind) = archive_kind(&name) else {
            return Ok(());
        };
        let parts = match volumes::volumes(path, &name) {
            Volumes::Set(parts) => parts,
            Volumes::Later => return Ok(()),
            Volumes::Orphan => return Err("the first volume of this set is missing".into()),
        };
        let top = Inside {
            path,
            prefix: String::new(),
            depth: 1,
            only,
        };
        let search = || {
            if matches!(kind, Archive::Rar) && parts.len() > 1 {
                let volumes = parts
                    .iter()
                    .map(rars::ArchiveReader::read_path)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?;
                self.extract_rar(&top, &volumes)
            } else {
                let joined = Joined::open(&parts).map_err(|e| e.to_string())?;
                self.scan_archive(&top, kind, BufReader::new(joined))
            }
        };
        // A damaged archive must not take the search thread down with it.
        catch_unwind(AssertUnwindSafe(search))
            .unwrap_or_else(|_| Err("the archive is damaged".into()))
            .map_err(plain_reason)
    }

    /// Searches the members of an archive, wherever it is.
    fn scan_archive(
        &self,
        at: &Inside,
        kind: Archive,
        file: impl Read + Seek + Send + 'static,
    ) -> Result<(), String> {
        match kind {
            Archive::Zip => {
                let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
                let (mut locked, mut first_error) = (0, String::new());
                for i in 0..zip.len() {
                    if !self.shared.checkpoint() {
                        break;
                    }
                    // Skipped before opening, so that other members raise no errors.
                    if let Some(Ok(name)) = zip.name_for_index(i)
                        && !at.concerns(&name)
                    {
                        continue;
                    }
                    let entry = match zip.by_index(i) {
                        Ok(entry) => entry,
                        // Encrypted or unsupported members do not end the archive.
                        Err(e) => {
                            if locked == 0 {
                                first_error = e.to_string();
                            }
                            locked += 1;
                            continue;
                        }
                    };
                    if !entry.is_file() {
                        continue;
                    }
                    let member = entry.name().map_err(|e| e.to_string())?.into_owned();
                    // Zip has no owner, creation or access time.
                    let facts = Facts {
                        modified: entry.last_modified().and_then(zip_time),
                        mode: entry.unix_mode(),
                        ..Facts::default()
                    };
                    self.archive_entry(at, &member, entry.size(), facts, entry);
                }
                if locked > 0 {
                    return Err(format!(
                        "{locked} members could not be opened: {first_error}"
                    ));
                }
                Ok(())
            }
            Archive::Tar => self.search_tar(at, file),
            Archive::TarGz => self.search_tar(at, MultiGzDecoder::new(file)),
            Archive::TarXz => self.search_tar(at, XzReader::new(file, true)),
            Archive::TarBz2 => self.search_tar(at, MultiBzDecoder::new(file)),
            Archive::TarZst => {
                let decoder = zstd::Decoder::new(file).map_err(|e| e.to_string())?;
                self.search_tar(at, decoder)
            }
            Archive::SevenZ => self.search_7z(at, file),
            Archive::Rar => self.search_rar(at, file),
        }
    }

    fn search_7z(&self, at: &Inside, file: impl Read + Seek) -> Result<(), String> {
        let mut archive =
            ArchiveReader::new_with_memory_limit(file, Password::empty(), SEVENZ_MEMORY_KIB)
                .map_err(|e| e.to_string())?;
        archive
            .for_each_entries_with_decision(|entry, reader| {
                if !self.shared.checkpoint() {
                    return Ok(EntryDecision::Stop);
                }
                // What is left unread is drained, as solid archives require.
                if !entry.is_directory && at.concerns(&entry.name) {
                    let time = |has: bool, time: NtTime| has.then(|| SystemTime::from(time));
                    let facts = Facts {
                        modified: time(entry.has_last_modified_date, entry.last_modified_date),
                        created: time(entry.has_creation_date, entry.creation_date),
                        accessed: time(entry.has_access_date, entry.access_date),
                        ..Facts::default()
                    };
                    self.archive_entry(at, &entry.name, entry.size, facts, reader);
                }
                Ok(EntryDecision::Continue)
            })
            .map_err(|e| e.to_string())
    }

    fn search_rar(
        &self,
        at: &Inside,
        file: impl Read + Seek + Send + 'static,
    ) -> Result<(), String> {
        let archive = rars::ArchiveReader::read_reader(file).map_err(|e| e.to_string())?;
        // Each member of a solid archive depends on those before it.
        if archive.members().any(|m| m.is_solid()) {
            return self.extract_rar(at, std::slice::from_ref(&archive));
        }
        let mut wanted = Vec::new();
        for (index, member) in archive.members().enumerate() {
            let name = String::from_utf8_lossy(&member.meta.name).replace('\\', "/");
            if !member.meta.has_payload() || !at.concerns(&name) {
                continue;
            }
            let facts = Facts {
                modified: member.times().ok().and_then(|t| rar_time(t.modified)),
                ..Facts::default()
            };
            wanted.push((index, name, member.meta.unpacked_size, facts));
        }

        let (mut failed, mut first_error) = (0, String::new());
        let mut fail = |error: String| {
            if failed == 0 {
                first_error = error;
            }
            failed += 1;
        };
        for (index, name, size, facts) in &wanted {
            if !self.shared.checkpoint() {
                break;
            }
            match archive.open_member(*index, ArchiveReadOptions::default()) {
                Ok(reader) => self.archive_entry(at, name, *size, *facts, reader),
                Err(e) => fail(e.to_string()),
            }
        }
        if failed > 0 {
            return Err(format!(
                "{failed} members could not be opened: {first_error}"
            ));
        }
        Ok(())
    }

    /// Decodes a RAR from start to end, which works for solid archives and for
    /// members that continue from one volume to the next.
    fn extract_rar(&self, at: &Inside, volumes: &[rars::Archive]) -> Result<(), String> {
        // The member being decoded: its bytes are complete, and checked, once
        // the next one starts.
        let mut pending: Option<(String, Facts, Unpacked)> = None;
        let limit = self.unpack_limit();
        let finish = |member: Option<(String, Facts, Unpacked)>| {
            let Some((name, facts, data)) = member else {
                return;
            };
            let mut data = data.borrow_mut();
            let Some(data) = data.as_mut() else {
                let member = Some(format!("{}{name}", at.prefix));
                return self.unreadable(at.path, member, 0, facts, too_large(limit));
            };
            let size = data.seek(SeekFrom::End(0)).unwrap_or(0);
            match data.rewind() {
                Ok(()) => self.archive_entry(at, &name, size, facts, data),
                Err(e) => self.shared.error(at.path.display(), e),
            }
        };
        let result = rars::extract_volumes_to(volumes, None, |meta| {
            finish(pending.take());
            if !self.shared.checkpoint() {
                return Err(std::io::Error::other("stopped").into());
            }
            let name = String::from_utf8_lossy(&meta.name).replace('\\', "/");
            if meta.is_directory || !at.concerns(&name) {
                return Ok(Box::new(std::io::sink()) as Box<dyn Write>);
            }
            let data = Rc::new(RefCell::new(Some(spool())));
            let facts = Facts {
                modified: rar_time(meta.modified),
                ..Facts::default()
            };
            pending = Some((name, facts, data.clone()));
            Ok(Box::new(Spooled {
                data,
                room: limit,
                shared: self.shared.clone(),
            }) as Box<dyn Write>)
        });
        if !self.shared.checkpoint() {
            return Ok(());
        }
        result.map_err(|e| e.to_string())?;
        finish(pending.take());
        Ok(())
    }

    fn search_tar(&self, at: &Inside, reader: impl Read) -> Result<(), String> {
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
            if !at.concerns(&member) {
                continue;
            }
            let header = entry.header();
            let id = |value: std::io::Result<u64>| value.ok().and_then(|v| u32::try_from(v).ok());
            let facts = Facts {
                modified: header
                    .mtime()
                    .ok()
                    .map(|s| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s)),
                uid: id(header.uid()),
                gid: id(header.gid()),
                mode: header.mode().ok(),
                ..Facts::default()
            };
            let size = entry.size();
            self.archive_entry(at, &member, size, facts, entry);
        }
        Ok(())
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The file or folder a walk error is about.
fn error_path(error: &ignore::Error) -> Option<&Path> {
    match error {
        ignore::Error::WithPath { path, .. } => Some(path),
        ignore::Error::WithDepth { err, .. } | ignore::Error::WithLineNumber { err, .. } => {
            error_path(err)
        }
        _ => None,
    }
}

/// Where the search is within nested archives.
#[derive(Clone)]
struct Inside<'a> {
    /// The file on disk.
    path: &'a Path,
    /// Names of the archives entered, each followed by `/`.
    prefix: String,
    /// 1 for the file on disk.
    depth: usize,
    /// When set, the only members to search.
    only: Option<&'a HashSet<String>>,
}

impl Inside<'_> {
    fn picked(&self, member: &str) -> bool {
        self.only.is_none_or(|only| only.contains(member))
    }

    fn leads_to_picked(&self, member: &str) -> bool {
        self.only.is_none_or(|only| {
            let below = format!("{member}/");
            only.iter().any(|m| m.starts_with(&below))
        })
    }

    /// Whether an entry of this archive needs to be opened at all.
    fn concerns(&self, name: &str) -> bool {
        let member = format!("{}{name}", self.prefix);
        self.picked(&member) || (archive_kind(&member).is_some() && self.leads_to_picked(&member))
    }
}

#[derive(Clone, Copy)]
enum Archive {
    Zip,
    Tar,
    TarGz,
    TarXz,
    TarBz2,
    TarZst,
    SevenZ,
    Rar,
}

fn archive_kind(name: &str) -> Option<Archive> {
    const KINDS: [(&[&str], Archive); 8] = [
        (&[".zip", ".jar"], Archive::Zip),
        (&[".tar"], Archive::Tar),
        (&[".tar.gz", ".tgz"], Archive::TarGz),
        (&[".tar.xz", ".txz"], Archive::TarXz),
        (&[".tar.bz2", ".tbz2", ".tbz"], Archive::TarBz2),
        (&[".tar.zst", ".tzst"], Archive::TarZst),
        (&[".7z"], Archive::SevenZ),
        (&[".rar"], Archive::Rar),
    ];
    let name = name.to_ascii_lowercase();
    KINDS
        .iter()
        .find(|(endings, _)| endings.iter().any(|e| name.ends_with(e)))
        .map(|&(_, kind)| kind)
}

/// Puts the archive libraries' most common complaints in plain words.
fn plain_reason(error: String) -> String {
    let has = |needle: &str| error.contains(needle);
    if has("AES256") || has("feature encryption") || has("Password required") {
        "password protected".into()
    } else if has("volume set") || has("multivolume") {
        "a volume of this set is missing, or the set is inside an archive".into()
    } else {
        error
    }
}

fn rar_time(time: Option<rars::Timestamp>) -> Option<SystemTime> {
    time.and_then(|t| SystemTime::try_from(t).ok())
}

fn too_large(limit: u64) -> String {
    let (unit, size) = [("TB", 40), ("GB", 30), ("MB", 20), ("KB", 10)]
        .into_iter()
        .find(|&(_, shift)| limit >= 1 << shift)
        .map_or(("bytes", 0), |(unit, shift)| (unit, shift));
    format!(
        "not opened: over the unpack limit of {} {unit}",
        limit >> size
    )
}

/// Space for unpacked data, in memory until it grows large.
fn spool() -> SpooledTempFile {
    // Not /tmp, which is often held in memory.
    let folder = std::env::var_os("TMPDIR").unwrap_or_else(|| "/var/tmp".into());
    tempfile::spooled_tempfile_in(NESTED_IN_MEMORY, folder)
}

/// `None` once the member has turned out to be over the limit.
type Unpacked = Rc<RefCell<Option<SpooledTempFile>>>;

/// Where one member of a RAR is decoded to.
struct Spooled {
    data: Unpacked,
    /// Bytes still allowed.
    room: u64,
    shared: Arc<Shared>,
}

impl Write for Spooled {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        if !self.shared.checkpoint() {
            return Err(std::io::Error::other("stopped"));
        }
        // Past the limit the bytes are dropped, so that decoding goes on to the
        // members after this one.
        let mut data = self.data.borrow_mut();
        match self.room.checked_sub(buffer.len() as u64) {
            Some(room) => self.room = room,
            None => *data = None,
        }
        if let Some(data) = data.as_mut() {
            data.write_all(buffer)?;
        }
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("deep/deeper")).unwrap();
        for name in ["one", "two", ".hidden", "deep/three", "deep/deeper/four"] {
            std::fs::write(root.join(name), "x").unwrap();
        }
        let mut zip = zip::ZipWriter::new(File::create(root.join("pack.zip")).unwrap());
        for name in ["a", "b", "c"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"x").unwrap();
        }
        zip.finish().unwrap();
        // Neither is searched, so neither may be counted.
        std::os::unix::fs::symlink(root.join("one"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(root.join("deep"), root.join("folder-link")).unwrap();
        dir
    }

    fn query(root: &Path, subfolders: bool) -> Query {
        Query {
            root: root.to_owned(),
            subfolders,
            archives: true,
            ..Query::default()
        }
    }

    /// How far the bar got by the end of a search.
    fn reached(query: Query) -> f32 {
        let handle = spawn(query);
        let _ = handle.results.iter().count();
        handle.shared.progress()
    }

    #[test]
    fn a_finished_search_has_reached_the_end() {
        let dir = tree();
        std::fs::create_dir(dir.path().join("empty")).unwrap();
        for subfolders in [true, false] {
            let at = reached(query(dir.path(), subfolders));
            assert!(at > 0.9999, "{subfolders}: {at}");
        }
        let mut two = query(&dir.path().join("deep"), true);
        two.more_roots = vec![dir.path().join("empty")];
        assert!(reached(two) > 0.9999);
        assert!(reached(query(&dir.path().join("one"), true)) > 0.9999);
    }

    #[test]
    fn a_folder_that_cannot_be_opened_does_not_hold_the_bar_back() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tree();
        let locked = dir.path().join("deep/deeper");
        let set = |mode| {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        set(0o000);
        let at = reached(query(dir.path(), true));
        set(0o755);
        assert!(at > 0.9999, "{at}");
    }

    /// A folder's share is split evenly among what is in it.
    #[test]
    fn each_entry_brings_in_its_share() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("sub")).unwrap();
        for name in ["a", "b", "c", "sub/d", "sub/e"] {
            std::fs::write(root.join(name), "x").unwrap();
        }
        let shares = Shares::new(1);
        let mut brought = HashMap::new();
        let walk = WalkBuilder::new(root).standard_filters(false).build();
        for entry in walk {
            let entry = entry.unwrap();
            let name = entry.path().strip_prefix(root).unwrap().to_owned();
            brought.insert(name, shares.finished(&entry, true));
        }
        let got = |name: &str| brought[Path::new(name)];
        assert_eq!(got(""), 0);
        assert_eq!(got("sub"), 0);
        assert_eq!(got("a"), WHOLE / 4);
        assert_eq!(got("sub/d"), WHOLE / 8);
        assert_eq!(brought.values().sum::<u64>(), WHOLE);
    }
}
