use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Color32, Key, Panel, RichText, TextEdit, TextFormat, text::LayoutJob};
use egui_extras::{Column, DatePickerButton, TableBuilder};
use jiff::civil::Date;
use ransack::matcher::{Matcher, Syntax};
use ransack::ownership::{PermissionMatch, Permissions, group_id, parse_mode, user_id};
use ransack::search::{self, DateRange, Found, Handle, Query, Selection};
use ransack::settings::{
    DateFilter, ListColumn, MAX_HISTORY, Settings, ThemeChoice, complete_columns, move_column,
    remember,
};

use crate::about::{self, About};
use crate::style::{self, Icon, KdeColors, icon_button};
use crate::update::Update;
use ransack::lang;
use ransack::lang::{tr, trf, trn};

const UNITS: [(&str, u64); 4] = [
    ("bytes", 1),
    ("KB", 1 << 10),
    ("MB", 1 << 20),
    ("GB", 1 << 30),
];
/// Time spent per frame taking results from the worker, so that the window
/// stays responsive without holding the search back.
const INTAKE: Duration = Duration::from_millis(12);

/// The fields that are not remembered; everything else lives in [`Settings`].
#[derive(Clone, Default)]
struct Typed {
    name: String,
    text: String,
}

/// The folders named in "Look in", separated by semicolons.
fn locations(field: &str) -> Vec<PathBuf> {
    // A folder whose own name has a semicolon still works on its own. Only then
    // is the disk asked, which can stall: not for the window's thread.
    if field.contains(';') {
        let whole = expand_home(field.trim());
        if whole.is_dir() {
            return vec![whole];
        }
    }
    split_locations(field)
}

fn split_locations(field: &str) -> Vec<PathBuf> {
    field
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(expand_home)
        .collect()
}

/// Why `folder` cannot be searched.
fn check_folder(folder: &Path) -> Result<(), String> {
    let at = folder.display();
    let meta = std::fs::metadata(folder).map_err(|e| folder_error(folder, &e))?;
    if !meta.is_dir() {
        return Err(trf("ERR_NOT_A_FOLDER", &[&at.to_string()]));
    }
    std::fs::read_dir(folder).map_err(|e| folder_error(folder, &e))?;
    Ok(())
}

fn folder_error(folder: &Path, error: &std::io::Error) -> String {
    let at = folder.display();
    match error.kind() {
        std::io::ErrorKind::NotFound => trf("ERR_NO_SUCH_FOLDER", &[&at.to_string()]),
        _ => trf("ERR_CANNOT_READ", &[&at.to_string(), &error.to_string()]),
    }
}

/// The folder to search for a path given at launch: a file means its folder.
/// `None` when there is nothing there. Other failures keep the path, so that
/// Start can say what is wrong with it.
fn launch_folder(path: &Path) -> Option<PathBuf> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => path.parent().map(PathBuf::from),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        _ => Some(path.to_owned()),
    }
}

/// Appends folders to the "Look in" text, skipping those already there.
fn add_locations(field: &str, more: &[PathBuf]) -> String {
    let mut all = split_locations(field);
    let mut text = field.trim().trim_end_matches(';').trim_end().to_owned();
    for folder in more {
        if !all.contains(folder) {
            if !text.is_empty() {
                text.push_str("; ");
            }
            text.push_str(&folder.display().to_string());
            all.push(folder.clone());
        }
    }
    text
}

fn build_query(
    typed: &Typed,
    settings: &Settings,
    selection: Option<&Arc<Selection>>,
) -> Result<Query, String> {
    let mut roots = locations(&settings.root);
    // A selection replaces the folders, which then do not have to be valid.
    if selection.is_none() {
        if roots.is_empty() {
            return Err(tr("ERR_CHOOSE_FOLDER"));
        }
        for root in &roots {
            check_folder(root)?;
        }
    }
    let name = (!typed.name.is_empty())
        .then(|| Matcher::name(&typed.name, settings.name_any_case, settings.name_syntax))
        .transpose()
        .map_err(|e| trf("ERR_IN_FILE_NAME", &[&e]))?;
    let content = (!typed.text.is_empty())
        .then(|| {
            let build = if settings.whole_words {
                Matcher::whole_words
            } else {
                Matcher::content
            };
            build(&typed.text, settings.text_any_case, settings.text_syntax)
        })
        .transpose()
        .map_err(|e| trf("ERR_IN_TEXT", &[&e]))?;
    let size = |field: &str, label: &str| -> Result<Option<u64>, String> {
        let field = field.trim();
        if field.is_empty() {
            return Ok(None);
        }
        match field.parse::<f64>() {
            Ok(n) if n >= 0.0 && n.is_finite() => {
                let unit = UNITS[settings.unit.min(UNITS.len() - 1)].1;
                Ok(Some((n * unit as f64) as u64))
            }
            _ => Err(trf(label, &[field])),
        }
    };
    let (min_size, max_size) = (
        size(&settings.min, "ERR_MIN_NOT_NUMBER")?,
        size(&settings.max, "ERR_MAX_NOT_NUMBER")?,
    );
    if min_size.zip(max_size).is_some_and(|(a, b)| a > b) {
        return Err(tr("ERR_MIN_OVER_MAX"));
    }
    let given = |field: &str| (!field.trim().is_empty()).then(|| field.to_owned());
    let owner = given(&settings.owner)
        .map(|text| user_id(&text))
        .transpose()
        .map_err(|e| trf("ERR_IN_OWNER", &[&e]))?;
    let group = given(&settings.group)
        .map(|text| group_id(&text))
        .transpose()
        .map_err(|e| trf("ERR_IN_GROUP", &[&e]))?;
    let permissions = given(&settings.permissions)
        .map(|text| parse_mode(&text))
        .transpose()
        .map_err(|e| trf("ERR_IN_PERMISSIONS", &[&e]))?
        .map(|bits| Permissions {
            bits,
            kind: settings.permission_match,
        });
    let root = if roots.is_empty() {
        PathBuf::new()
    } else {
        roots.remove(0)
    };
    Ok(Query {
        root,
        more_roots: roots,
        selection: selection.cloned(),
        name,
        content,
        subfolders: settings.subfolders,
        // The rest is read when a result is clicked.
        first_only: true,
        documents: settings.documents,
        binaries: settings.binaries,
        archives: settings.archives,
        documents_and_archives_only: !settings.other_files,
        unpack_limit: Some(unpack_limit(settings)),
        min_size,
        max_size,
        modified: date_range(&settings.modified, "COL_MODIFIED")?,
        created: date_range(&settings.created, "COL_CREATED")?,
        accessed: date_range(&settings.accessed, "COL_ACCESSED")?,
        owner,
        group,
        permissions,
    })
}

const UNPACK_UNITS: [(&str, u64); 4] = [
    ("KB", 1 << 10),
    ("MB", 1 << 20),
    ("GB", 1 << 30),
    ("TB", 1 << 40),
];
const MAX_UNPACK: u64 = 999_999;

/// The unpack limit in bytes.
fn unpack_limit(settings: &Settings) -> u64 {
    let unit = UNPACK_UNITS[settings.unpack_unit.min(UNPACK_UNITS.len() - 1)].1;
    settings
        .unpack_limit
        .clamp(1, MAX_UNPACK)
        .saturating_mul(unit)
}

fn today() -> Date {
    jiff::ZonedDateTime::now().date()
}

/// Both chosen days are included.
fn date_range(filter: &DateFilter, label: &str) -> Result<DateRange, String> {
    let after = filter.after_on.then(|| filter.after.unwrap_or_else(today));
    let before = filter
        .before_on
        .then(|| filter.before.unwrap_or_else(today));
    if after.zip(before).is_some_and(|(a, b)| a > b) {
        return Err(trf("ERR_DATES", &[&tr(label)]));
    }
    Ok(DateRange {
        from: after.and_then(midnight),
        until: before.and_then(|d| d.tomorrow().ok()).and_then(midnight),
    })
}

fn midnight(date: Date) -> Option<SystemTime> {
    let zoned = date.to_zoned_datetime(jiff::tz::TimeZone::system()).ok()?;
    let seconds = zoned.timestamp().as_second();
    let offset = Duration::from_secs(seconds.unsigned_abs());
    if seconds >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(offset)
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(offset)
    }
}

fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix('~'), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            PathBuf::from(home).join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(path),
    }
}

struct Row {
    found: Found,
    name: String,
    /// The name in lower case, to sort by, when that differs from the name.
    lower: Option<Box<str>>,
    location: String,
    kind: String,
}

impl Row {
    fn new(found: Found) -> Self {
        let file = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
        let parent = |p: &Path| {
            p.parent()
                .map_or_else(String::new, |p| p.display().to_string())
        };
        let (name, location) = match &found.member {
            None => (file(&found.path).unwrap_or_default(), parent(&found.path)),
            Some(member) => {
                let (dir, name) = member.rsplit_once('/').unwrap_or(("", member));
                let mut location = found.path.display().to_string();
                location.push_str(" > ");
                location.push_str(dir);
                (name.to_owned(), location)
            }
        };
        let kind = match found.folder {
            true => tr("KIND_FOLDER"),
            false => name
                .rsplit_once('.')
                .filter(|(stem, _)| !stem.is_empty())
                .map_or_else(String::new, |(_, ext)| ext.to_uppercase()),
        };
        let lower = name
            .chars()
            .any(char::is_uppercase)
            .then(|| name.to_lowercase().into());
        Self {
            found,
            name,
            lower,
            location,
            kind,
        }
    }

    fn sort_name(&self) -> &str {
        self.lower.as_deref().unwrap_or(&self.name)
    }

    fn full_path(&self) -> String {
        match &self.found.member {
            None => self.found.path.display().to_string(),
            Some(m) => format!("{} > {m}", self.found.path.display()),
        }
    }
}

fn column_title(column: ListColumn) -> String {
    tr(match column {
        ListColumn::Name => "COL_NAME",
        ListColumn::Location => "COL_LOCATION",
        ListColumn::Size => "COL_SIZE",
        ListColumn::Hits => "COL_HITS",
        ListColumn::Kind => "COL_TYPE",
        ListColumn::Modified => "COL_MODIFIED",
        ListColumn::Created => "COL_CREATED",
        ListColumn::Accessed => "COL_ACCESSED",
    })
}

fn default_width(column: ListColumn) -> f32 {
    match column {
        ListColumn::Name => 180.0,
        ListColumn::Location => 220.0,
        ListColumn::Size => 75.0,
        ListColumn::Hits => 62.0,
        ListColumn::Kind => 100.0,
        ListColumn::Modified | ListColumn::Created => 125.0,
        ListColumn::Accessed => 130.0,
    }
}

fn format_time(time: Option<SystemTime>) -> String {
    time.map_or_else(String::new, |t| {
        chrono::DateTime::<chrono::Local>::from(t)
            .format("%Y-%m-%d %H:%M")
            .to_string()
    })
}

#[derive(Clone, Copy, PartialEq, Default)]
enum Tab {
    #[default]
    Summary,
    Hits,
}

enum Action {
    Open,
    OpenFolder,
    Shell,
    CopyPath,
    CopyName,
    SearchSelection,
    SearchResults,
}

struct Run {
    handle: Handle,
    paused: bool,
    since: Instant,
    /// Time spent running before the last pause.
    elapsed: Duration,
    done: bool,
}

impl Run {
    fn elapsed(&self) -> Duration {
        match self.paused || self.done {
            true => self.elapsed,
            false => self.elapsed + self.since.elapsed(),
        }
    }
}

/// A search whose folders are being looked at, on a thread of their own since a
/// share that does not answer would stall the window.
struct Checking {
    query: Receiver<Result<Query, String>>,
    /// What was entered, to remember once the search starts.
    entered: Entered,
}

/// The fields that have a history.
struct Entered {
    name: String,
    text: String,
    /// `None` for a search within results, which says nothing about folders.
    root: Option<String>,
}

/// A path given at launch, being looked at.
struct Launch {
    folder: Receiver<Option<PathBuf>>,
    /// The "Look in" text it was shown as, and the one it replaced.
    shown: String,
    before: String,
}

/// What the folder dialog returned, and whether to add it to what is there.
struct Picked {
    folder: Option<PathBuf>,
    add: bool,
}

pub struct App {
    typed: Typed,
    settings: Settings,
    settings_path: Option<PathBuf>,
    /// An open folder dialog, running on its own thread.
    picking: Option<Receiver<Picked>>,
    first_frame: bool,
    /// Make the table forget its column widths and take the saved ones.
    reset_table: bool,
    /// Where the scroll bar was dragged to, for the table to apply.
    scroll_offset: Option<f32>,
    /// Width of the controls to the right of "Look in", as last drawn.
    controls_width: f32,
    kde_colors: Option<KdeColors>,
    applied_theme: Option<ThemeChoice>,
    /// Whether the desktop asks for dark windows, and the answer still to come.
    desktop_dark: bool,
    desktop_answer: Option<Receiver<bool>>,
    run: Option<Run>,
    checking: Option<Checking>,
    /// Stopped before the search itself began.
    cancelled: bool,
    launch: Option<Launch>,
    /// The query of the results on screen, and the one being read for its
    /// hits and lines.
    query: Option<Query>,
    detail: Option<(usize, Handle)>,
    /// The fields that take typing, in the order Tab goes through them, and a
    /// Tab press not yet acted on: 1 forwards, -1 back.
    fields: Vec<egui::Id>,
    tab_step: Option<isize>,
    rows: Vec<Row>,
    /// The rows shown, in display order: indexes into `rows`.
    order: Vec<usize>,
    /// Only these types are shown; empty shows everything. Not saved.
    types: BTreeSet<String>,
    /// Every type among the results.
    kinds: BTreeSet<String>,
    sort: Option<(ListColumn, bool)>,
    sort_dirty: bool,
    last_sort: Instant,
    /// How long the last sort took.
    sort_took: Duration,
    /// Selected rows, as indexes into `rows`.
    selection: HashSet<usize>,
    /// The row last clicked: shown in "Hits" and moved by the arrow keys.
    focus: Option<usize>,
    /// Where a Shift+click range starts.
    anchor: Option<usize>,
    /// Searched instead of "Look in" when set, with the words shown there.
    scope: Option<(Arc<Selection>, String)>,
    found_bytes: u64,
    /// Rows that are there only because they could not be read.
    unreadable: usize,
    /// Those rows are left out of the list. Not saved.
    hide_unreadable: bool,
    /// The highlighted match the Hits panel is at, and the row it belongs to.
    hit: (Option<usize>, usize),
    /// Scroll the Hits panel to that match.
    show_hit: bool,
    /// An export to CSV that is choosing its file or writing it.
    exporting: Option<Receiver<Result<(), String>>>,
    /// Whether the Korean font is loaded: only for a Korean window, or for
    /// Settings, which lists that language by name.
    korean_font: bool,
    /// The "About" panel, while it is open.
    about: Option<About>,
    /// Kept apart from the panel, so that closing it does not forget an update.
    update: Update,
    /// Whether these panels are open.
    preferences: bool,
    help: bool,
    shortcuts: bool,
    tab: Tab,
    message: Option<String>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, root: Option<PathBuf>) -> Self {
        let mut app = Self::open(Settings::default_path(), root);
        lang::set(&app.settings.language);
        app.korean_font = app.settings.language == "ko";
        style::install_fallback_fonts(&cc.egui_ctx, app.korean_font);
        app.update = Update::detect();
        if app.kde_colors.is_none() {
            app.ask_desktop(cc.egui_ctx.clone());
        }
        app
    }

    /// Asks whether to be dark. A quick answer is waited for, so that the
    /// window does not change colour as it appears.
    fn ask_desktop(&mut self, ctx: egui::Context) {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            if let Some(dark) = style::desktop_prefers_dark() {
                let _ = tx.send(dark);
                ctx.request_repaint();
            }
        });
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(dark) => self.desktop_dark = dark,
            Err(_) => self.desktop_answer = Some(rx),
        }
    }

    fn open(settings_path: Option<PathBuf>, root: Option<PathBuf>) -> Self {
        let mut settings = settings_path
            .as_deref()
            .map(Settings::load)
            .unwrap_or_default();
        settings.unit = settings.unit.min(UNITS.len() - 1);
        complete_columns(&mut settings.columns);
        if settings.root.is_empty() {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            settings.root = home.unwrap_or_else(|| "/".into()).display().to_string();
        }
        // Shown at once, and looked at while the window comes up.
        let launch = root.map(|path| {
            let shown = path.display().to_string();
            let before = std::mem::replace(&mut settings.root, shown.clone());
            let (tx, folder) = channel();
            std::thread::spawn(move || tx.send(launch_folder(&path)));
            Launch {
                folder,
                shown,
                before,
            }
        });
        Self {
            typed: Typed::default(),
            settings,
            settings_path,
            picking: None,
            first_frame: true,
            reset_table: true,
            scroll_offset: None,
            controls_width: 300.0,
            kde_colors: style::read_kde_colors(),
            applied_theme: None,
            desktop_dark: false,
            desktop_answer: None,
            run: None,
            checking: None,
            cancelled: false,
            launch,
            query: None,
            detail: None,
            fields: Vec::new(),
            tab_step: None,
            rows: Vec::new(),
            order: Vec::new(),
            types: BTreeSet::new(),
            kinds: BTreeSet::new(),
            sort: None,
            sort_dirty: false,
            last_sort: Instant::now(),
            sort_took: Duration::ZERO,
            selection: HashSet::new(),
            focus: None,
            anchor: None,
            scope: None,
            found_bytes: 0,
            unreadable: 0,
            hide_unreadable: false,
            hit: (None, 0),
            show_hit: false,
            exporting: None,
            korean_font: false,
            about: None,
            update: Update::default(),
            preferences: false,
            help: false,
            shortcuts: false,
            tab: Tab::default(),
            message: None,
        }
    }

    /// Saves, taking the histories from disk first so that several open
    /// windows do not erase each other's entries.
    fn persist(&mut self, entered: Option<&Entered>) {
        let Some(path) = &self.settings_path else {
            return;
        };
        if path.exists() {
            let disk = Settings::load(path);
            self.settings.names = disk.names;
            self.settings.texts = disk.texts;
            self.settings.roots = disk.roots;
        }
        let limit = self.settings.history_limit.min(MAX_HISTORY);
        if let Some(entered) = entered {
            remember(&mut self.settings.names, &entered.name, limit);
            remember(&mut self.settings.texts, &entered.text, limit);
            if let Some(root) = &entered.root {
                remember(&mut self.settings.roots, root, limit);
            }
        } else {
            self.settings.names.truncate(limit);
            self.settings.texts.truncate(limit);
            self.settings.roots.truncate(limit);
        }
        if let Err(e) = self.settings.save(path) {
            self.message = Some(trf("ERR_SAVE_SETTINGS", &[&e.to_string()]));
        }
    }

    fn pick_folder(&mut self, ctx: &egui::Context, add: bool) {
        if self.picking.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let root = self.settings.root.clone();
        let ctx = ctx.clone();
        // On its own thread so the window keeps repainting behind the dialog.
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new();
            if let Some(current) = locations(&root).into_iter().next() {
                dialog = dialog.set_directory(current);
            }
            let folder = dialog.pick_folder();
            let _ = tx.send(Picked { folder, add });
            ctx.request_repaint();
        });
        self.picking = Some(rx);
    }

    /// Writes the results shown, in the order shown, to a file the user picks.
    fn export(&mut self, ctx: &egui::Context) {
        if self.exporting.is_some() {
            return;
        }
        let text = results_csv(self.order.iter().map(|&i| &self.rows[i]));
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new()
                .add_filter("CSV", &["csv"])
                .set_file_name("ransack-results.csv");
            let result = match dialog.save_file() {
                Some(path) => std::fs::write(&path, text)
                    .map_err(|e| trf("ERR_EXPORT", &[&path.display().to_string(), &e.to_string()])),
                None => Ok(()),
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.exporting = Some(rx);
    }

    fn running(&self) -> bool {
        self.checking.is_some() || self.run.as_ref().is_some_and(|r| !r.done)
    }

    fn start(&mut self) {
        // Whatever comes of this one, the last search's results are not its own.
        self.run = None;
        self.query = None;
        self.detail = None;
        self.rows.clear();
        self.kinds.clear();
        self.order.clear();
        self.selection.clear();
        self.focus = None;
        self.anchor = None;
        self.found_bytes = 0;
        self.unreadable = 0;
        self.hide_unreadable = false;
        self.hit = (None, 0);
        self.message = None;
        self.cancelled = false;
        let scope = self.scope.as_ref().map(|(selection, _)| selection.clone());
        let entered = Entered {
            name: self.typed.name.clone(),
            text: self.typed.text.clone(),
            root: scope.is_none().then(|| self.settings.root.clone()),
        };
        let (typed, settings) = (self.typed.clone(), self.settings.clone());
        let (tx, query) = channel();
        std::thread::spawn(move || {
            // Nobody is listening if Stop was pressed meanwhile.
            let _ = tx.send(build_query(&typed, &settings, scope.as_ref()));
        });
        self.checking = Some(Checking { query, entered });
    }

    /// Starts the search once its folders have been looked at.
    fn checked(&mut self) {
        let Some(checking) = &self.checking else {
            return;
        };
        let Ok(query) = checking.query.try_recv() else {
            return;
        };
        let Some(Checking { entered, .. }) = self.checking.take() else {
            return;
        };
        match query {
            Ok(query) => {
                self.query = Some(query.clone());
                self.run = Some(Run {
                    handle: search::spawn(query),
                    paused: false,
                    since: Instant::now(),
                    elapsed: Duration::ZERO,
                    done: false,
                });
                self.persist(Some(&entered));
            }
            Err(e) => {
                self.message = Some(e);
                self.tab = Tab::Summary;
            }
        }
    }

    /// Puts the folder for the launch argument in "Look in", unless that has
    /// been typed over in the meantime.
    fn launched(&mut self) {
        let Some(launch) = &self.launch else { return };
        let Ok(folder) = launch.folder.try_recv() else {
            return;
        };
        if let Some(launch) = self.launch.take()
            && self.settings.root == launch.shown
        {
            self.settings.root = folder.map_or(launch.before, |f| f.display().to_string());
        }
    }

    fn toggle_pause(&mut self) {
        if let Some(run) = &mut self.run {
            run.elapsed = run.elapsed();
            run.paused = !run.paused;
            run.since = Instant::now();
            run.handle.shared.set_paused(run.paused);
        }
    }

    /// Ends the search as far as the window goes. Threads stuck in a read that
    /// does not answer are left to finish on their own.
    fn stop(&mut self) {
        if self.checking.take().is_some() {
            self.cancelled = true;
        }
        if let Some(run) = &mut self.run
            && !run.done
        {
            run.elapsed = run.elapsed();
            run.paused = false;
            run.done = true;
            run.handle.shared.stop();
            // What had been found by now is kept.
            self.intake(None);
        }
    }

    /// Takes results from the search, for at most `limit`. False if some are
    /// left, and how many were taken.
    fn intake(&mut self, limit: Option<Duration>) -> (bool, usize) {
        let Some(run) = &self.run else {
            return (true, 0);
        };
        let started = Instant::now();
        let mut taken = 0;
        for found in run.handle.results.try_iter() {
            if found.error.is_some() {
                self.unreadable += 1;
            } else {
                self.found_bytes += found.size;
            }
            let row = Row::new(found);
            if shows(&row, &self.types, self.hide_unreadable) {
                self.order.push(self.rows.len());
            }
            if !self.kinds.contains(&row.kind) {
                self.kinds.insert(row.kind.clone());
            }
            self.rows.push(row);
            self.sort_dirty = true;
            taken += 1;
            if taken % 256 == 0 && limit.is_some_and(|limit| started.elapsed() >= limit) {
                return (false, taken);
            }
        }
        (true, taken)
    }

    fn receive(&mut self, ctx: &egui::Context) {
        self.launched();
        self.checked();
        if self.launch.is_some() || self.checking.is_some() {
            ctx.request_repaint_after(Duration::from_millis(20));
        }
        let Some(run) = &self.run else { return };
        if run.done {
            return;
        }
        // Read before draining, so nothing sent before the finish is missed.
        let finished = run.handle.shared.is_finished();
        let (drained, taken) = self.intake(Some(INTAKE));
        let Some(run) = &mut self.run else { return };
        if finished && drained {
            run.elapsed = run.elapsed();
            run.done = true;
        }
        if !run.done {
            // Straight on to the next frame while results are waiting.
            let wait = match (drained, taken) {
                (false, _) => 0,
                (true, 0) => 100,
                _ => 16,
            };
            ctx.request_repaint_after(Duration::from_millis(wait));
        }
    }

    /// Reads the focused result for its hits and lines, if the search stopped
    /// at the first one.
    fn detail(&mut self, ctx: &egui::Context) {
        if let Some((i, handle)) = &self.detail {
            let i = *i;
            // Read before looking, so a result sent just now is not missed.
            let finished = handle.shared.is_finished();
            let found = handle
                .results
                .try_iter()
                .find(|found| found.member == self.rows[i].found.member);
            if found.is_some() || finished {
                let row = &mut self.rows[i].found;
                // Nothing found means the file has changed and no longer matches.
                row.partial = None;
                if let Some(found) = found {
                    row.hits = found.hits;
                    row.lines = found.lines;
                    row.error = found.error;
                }
                self.sort_dirty = true;
                self.detail = None;
                ctx.request_repaint();
            }
        }
        let Some(i) = self.focus else { return };
        let wanted = self.rows.get(i).is_some_and(|r| r.found.partial.is_some());
        if wanted
            && self.detail.as_ref().is_none_or(|(at, _)| *at != i)
            && let Some(query) = &self.query
        {
            // Replacing the handle stops the read of the previous one.
            self.detail = Some((i, search::details(query, &self.rows[i].found)));
        }
        if self.detail.is_some() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    /// Rebuilds the shown rows after a filter changed.
    fn refilter(&mut self) {
        let (rows, types, hide) = (&self.rows, &self.types, self.hide_unreadable);
        let shown = |i: usize| shows(&rows[i], types, hide);
        self.order = (0..rows.len()).filter(|&i| shown(i)).collect();
        // Hidden rows must not be acted on from the menu.
        self.selection.retain(|&i| shown(i));
        self.focus = self.focus.filter(|&i| shown(i));
        self.anchor = self.anchor.filter(|&i| shown(i));
        self.sort_dirty = true;
        self.last_sort = Instant::now() - Duration::from_secs(1);
    }

    fn resort(&mut self) {
        let Some((by, ascending)) = self.sort else {
            return;
        };
        // Re-sorting every frame is wasteful while results stream in.
        if !self.sort_dirty
            || (self.running()
                && self.last_sort.elapsed() < Duration::from_millis(500).max(self.sort_took * 10))
        {
            return;
        }
        let started = Instant::now();
        let rows = &self.rows;
        self.order.sort_by(|&a, &b| {
            let (a, b) = (&rows[a], &rows[b]);
            let order = match by {
                ListColumn::Name => a.sort_name().cmp(b.sort_name()),
                ListColumn::Location => a.location.cmp(&b.location),
                ListColumn::Size => a.found.size.cmp(&b.found.size),
                ListColumn::Hits => a.found.hits.cmp(&b.found.hits),
                ListColumn::Kind => a.kind.cmp(&b.kind),
                ListColumn::Modified => a.found.modified.cmp(&b.found.modified),
                ListColumn::Created => a.found.created.cmp(&b.found.created),
                ListColumn::Accessed => a.found.accessed.cmp(&b.found.accessed),
            };
            if ascending { order } else { order.reverse() }
        });
        self.sort_dirty = false;
        self.sort_took = started.elapsed();
        self.last_sort = Instant::now();
    }

    fn form_panel(&mut self, ui: &mut egui::Ui) {
        let running = self.running();
        let paused = self.run.as_ref().is_some_and(|r| r.paused);
        let start = std::cell::Cell::new(false);
        let submit = |response: &egui::Response, ui: &egui::Ui| {
            if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                start.set(true);
            }
        };
        let (mut pause, mut stop, mut browse) = (false, false, false);
        // The main menu and the advanced search button go above the subfolders
        // button, level with the first two fields.
        let mut folders_at = egui::Rect::NOTHING;
        let (mut name_at, mut text_at) = (egui::Rect::NOTHING, egui::Rect::NOTHING);
        let focus_name = std::mem::take(&mut self.first_frame);
        let fields = &mut self.fields;
        fields.clear();
        let typed = &mut self.typed;
        let settings = &mut self.settings;

        ui.add_space(6.0);
        // The buttons take the right edge; each field then gets what its row
        // has left, so all three end at the same place.
        let reserved = self.controls_width;
        let mut used = reserved;
        ui.horizontal_top(|ui| {
            // As wide as the longest text needs, in whatever language.
            let text_width = |ui: &egui::Ui, keys: &[&str]| {
                let font = egui::TextStyle::Button.resolve(ui.style());
                let width = |key: &&str| {
                    let galley = ui
                        .painter()
                        .layout_no_wrap(tr(key), font.clone(), Color32::WHITE);
                    galley.size().x
                };
                keys.iter().map(width).fold(0.0_f32, f32::max)
            };
            let buttons = text_width(ui, &["START", "PAUSE", "RESUME", "STOP"]);
            let buttons_width = (buttons + 20.0).clamp(82.0, 200.0);
            let labels = text_width(ui, &["FILE_NAME_LABEL", "TEXT_LABEL", "LOOK_IN_LABEL"]);
            let labels_width = (labels + 4.0).clamp(110.0, 240.0);
            let rows_width = ui.available_width() - buttons_width - ui.spacing().item_spacing.x;
            ui.vertical(|ui| {
                ui.set_width(rows_width);
                let row =
                    |ui: &mut egui::Ui,
                     label: &str,
                     edit: TextEdit<'_>,
                     controls: &mut dyn FnMut(&mut egui::Ui, &egui::Response)| {
                        ui.horizontal(|ui| {
                            let size = egui::vec2(labels_width, 24.0);
                            let left = egui::Layout::left_to_right(egui::Align::Center);
                            ui.allocate_ui_with_layout(size, left, |ui| {
                                ui.set_min_size(size);
                                ui.add(egui::Label::new(label).truncate());
                            });
                            let field = (ui.available_width() - reserved).max(200.0);
                            let response = ui.add_sized([field, 24.0], edit);
                            let width = ui
                                .horizontal(|ui| controls(ui, &response))
                                .response
                                .rect
                                .width();
                            (response, width + ui.spacing().item_spacing.x)
                        })
                        .inner
                    };

                let hint = match settings.name_syntax {
                    Syntax::Plain => tr("NAME_HINT"),
                    Syntax::Boolean => tr("NAME_HINT_BOOLEAN"),
                    Syntax::Regex => tr("REGEX_HINT"),
                    Syntax::Hex => String::new(),
                };
                let edit = TextEdit::singleline(&mut typed.name).hint_text(hint);
                let mut chosen = None;
                let mut any_case = settings.name_any_case;
                let (response, _) = row(ui, &tr("FILE_NAME_LABEL"), edit, &mut |ui, field| {
                    history(ui, field, &mut chosen, &settings.names, &tr("RECENT_NAMES"));
                    match_case(ui, &mut any_case);
                });
                settings.name_any_case = any_case;
                if focus_name {
                    response.request_focus();
                }
                name_at = response.rect;
                fields.push(response.id);
                submit(&response, ui);
                if let Some(value) = chosen {
                    typed.name = value;
                }

                let hint = match settings.text_syntax {
                    Syntax::Plain => String::new(),
                    Syntax::Boolean => tr("TEXT_HINT_BOOLEAN"),
                    Syntax::Regex => tr("REGEX_HINT"),
                    Syntax::Hex => tr("TEXT_HINT_HEX"),
                };
                let edit = TextEdit::singleline(&mut typed.text).hint_text(hint);
                let mut chosen = None;
                let mut any_case = settings.text_any_case;
                let (response, _) = row(ui, &tr("TEXT_LABEL"), edit, &mut |ui, field| {
                    history(ui, field, &mut chosen, &settings.texts, &tr("RECENT_TEXTS"));
                    match_case(ui, &mut any_case);
                });
                settings.text_any_case = any_case;
                text_at = response.rect;
                fields.push(response.id);
                submit(&response, ui);
                if let Some(value) = chosen {
                    typed.text = value;
                }

                let mut root = std::mem::take(&mut settings.root);
                let scoped = self.scope.as_ref().map(|(_, label)| label.clone());
                let mut label = scoped.clone().unwrap_or_default();
                let edit = match scoped {
                    Some(_) => TextEdit::singleline(&mut label).interactive(false),
                    None => TextEdit::singleline(&mut root),
                };
                let mut unscope = false;
                let mut chosen = None;
                let (response, width) = row(ui, &tr("LOOK_IN_LABEL"), edit, &mut |ui, field| {
                    history(
                        ui,
                        field,
                        &mut chosen,
                        &settings.roots,
                        &tr("RECENT_FOLDERS"),
                    );
                    browse = icon_button(ui, Icon::Folder, false, &tr("OPEN_FOLDER_TIP")).clicked();
                    if scoped.is_some() {
                        let name = &tr("BACK_TO_FOLDER");
                        unscope |= icon_button(ui, Icon::Close, false, name).clicked();
                    }
                    let deep = settings.subfolders;
                    let name = if deep {
                        tr("SUBFOLDERS_ON")
                    } else {
                        tr("SUBFOLDERS_OFF")
                    };
                    // Means nothing for a list of files.
                    ui.add_enabled_ui(scoped.is_none(), |ui| {
                        let folders = icon_button(ui, Icon::Folders, deep, &name);
                        folders_at = folders.rect;
                        if folders.clicked() {
                            settings.subfolders = !deep;
                        }
                    });
                });
                if scoped.is_none() {
                    fields.push(response.id);
                }
                submit(&response, ui);
                // Picking a folder from the history also leaves the selection.
                if unscope || chosen.is_some() {
                    self.scope = None;
                }
                settings.root = chosen.unwrap_or(root);
                used = width;
            });

            ui.vertical(|ui| {
                ui.set_max_width(buttons_width);
                let size = egui::vec2(buttons_width, style::tool_size(ui));
                let button = |ui: &mut egui::Ui, enabled: bool, label: &str| {
                    ui.add_enabled(enabled, egui::Button::new(label).truncate().min_size(size))
                };
                let accent = ui.visuals().selection.bg_fill;
                let on_accent = ui.visuals().selection.stroke.color;
                let primary =
                    egui::Button::new(RichText::new(tr("START")).color(on_accent).strong())
                        .fill(accent)
                        .truncate()
                        .min_size(size);
                let response = ui.add_enabled(!running, primary);
                if response.clicked() {
                    start.set(true);
                }
                let response = button(ui, running, &tr(if paused { "RESUME" } else { "PAUSE" }));
                pause = response.clicked();
                stop = button(ui, running, &tr("STOP")).clicked();
            });
        });
        let mut above = |level: egui::Rect, icon: Icon, selected: bool, name: &str| {
            let center = egui::pos2(folders_at.center().x, level.center().y);
            let place = egui::Rect::from_center_size(center, folders_at.size());
            let mut over = ui.new_child(egui::UiBuilder::new().max_rect(place));
            icon_button(&mut over, icon, selected, name)
        };
        let menu = above(name_at, Icon::Menu, false, &tr("MAIN_MENU"));
        let shown = settings.advanced_open;
        if above(text_at, Icon::Sliders, shown, &tr("ADVANCED_SEARCH")).clicked() {
            settings.advanced_open = !shown;
        }
        // F10, as in other desktop apps, but not from behind a panel.
        let by_key = self.about.is_none()
            && !self.preferences
            && !self.help
            && !self.shortcuts
            && !self.update.is_open()
            && ui.input(|i| i.key_pressed(Key::F10));
        if by_key {
            egui::Popup::toggle_id(ui.ctx(), egui::Popup::default_response_id(&menu));
        }
        let picked = main_menu(&menu, by_key, !self.order.is_empty());
        if (used - reserved).abs() > 0.5 {
            self.controls_width = used;
            ui.ctx().request_repaint();
        }

        // Slides open and closed.
        let mut section = egui::collapsing_header::CollapsingState::load_with_default_open(
            ui.ctx(),
            ui.make_persistent_id("advanced"),
            settings.advanced_open,
        );
        section.set_open(settings.advanced_open);
        section.show_body_unindented(ui, |ui| {
            if advanced(ui, settings, fields) {
                start.set(true);
            }
        });
        section.store(ui.ctx());
        ui.add_space(6.0);

        match picked {
            Some(Pick::Settings) => self.preferences = true,
            Some(Pick::Shortcuts) => self.shortcuts = true,
            Some(Pick::Syntax) => self.help = true,
            Some(Pick::Export) => self.export(ui.ctx()),
            Some(Pick::Update) => self.update.ask(ui.ctx()),
            Some(Pick::ReportBug) => self.message = open(Path::new(NEW_ISSUE)).err(),
            Some(Pick::About) => self.about = Some(About::default()),
            Some(Pick::Quit) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
            None => {}
        }
        if browse {
            let add = ui.input(|i| i.modifiers.command);
            self.pick_folder(ui.ctx(), add);
        }
        if start.get() && !running {
            self.start();
        }
        if pause {
            self.toggle_pause();
        }
        if stop {
            self.stop();
        }
    }

    fn side_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Summary, tr("SUMMARY"));
            ui.selectable_value(&mut self.tab, Tab::Hits, tr("HITS"));
        });
        ui.separator();
        match self.tab {
            Tab::Summary => self.summary(ui),
            Tab::Hits => self.hits(ui),
        }
    }

    fn summary(&mut self, ui: &mut egui::Ui) {
        let mut toggle = false;
        ui.label(RichText::new(tr("STATISTICS")).strong().underline());
        ui.add_space(12.0);
        let (mut checked, mut errors) = (0, 0);
        let mut status = if self.checking.is_some() {
            tr("CHECKING_FOLDERS")
        } else if self.cancelled {
            tr("STOPPED")
        } else {
            tr("NOT_STARTED")
        };
        if let Some(run) = &self.run {
            let shared = &run.handle.shared;
            checked = shared.checked.load(Ordering::Relaxed);
            errors = shared.errors.load(Ordering::Relaxed);
            let state = if run.paused {
                "PAUSED"
            } else if !run.done {
                "SEARCHING"
            } else if shared.is_stopped() {
                "STOPPED"
            } else {
                "FINISHED"
            };
            status = trf(
                "STATUS_TIME",
                &[&tr(state), &format!("{:.1}", run.elapsed().as_secs_f64())],
            );
        }
        egui::Grid::new("stats")
            .num_columns(2)
            .spacing([24.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr("FOUND_LABEL"));
                let found = self.rows.len() - self.unreadable;
                let size = human_size(self.found_bytes);
                ui.label(trn(
                    "FOUND_VALUE",
                    found as u64,
                    &[&thousands(found as u64), &size],
                ));
                ui.end_row();
                if !self.types.is_empty() {
                    ui.label(tr("SHOWN_LABEL"));
                    let (shown, all) = (self.order.len(), self.rows.len());
                    ui.label(trf(
                        "SHOWN_VALUE",
                        &[&thousands(shown as u64), &thousands(all as u64)],
                    ));
                    ui.end_row();
                }
                ui.label(tr("CHECKED_LABEL"));
                ui.label(trn("ITEMS", checked, &[&thousands(checked)]));
                ui.end_row();
                if errors > 0 {
                    let red = ui.visuals().error_fg_color;
                    ui.colored_label(red, tr("UNREADABLE_LABEL"));
                    ui.horizontal(|ui| {
                        ui.colored_label(red, trn("ITEMS", errors, &[&thousands(errors)]));
                        // Some errors have no row to show or hide.
                        if self.unreadable > 0 {
                            let label = tr(if self.hide_unreadable { "VIEW" } else { "HIDE" });
                            toggle = ui.button(label).clicked();
                        }
                    });
                    ui.end_row();
                }
                if let Some(run) = &self.run {
                    let shared = &run.handle.shared;
                    let threads = shared.threads.load(Ordering::Relaxed);
                    if threads > 0 {
                        let text = if shared.hard_disk.load(Ordering::Relaxed) {
                            trf("HARD_DISK", &[&threads.to_string()])
                        } else {
                            threads.to_string()
                        };
                        ui.label(tr("THREADS_LABEL"));
                        ui.label(text);
                        ui.end_row();
                    }
                    let seconds = run.elapsed().as_secs_f64();
                    if seconds > 0.0 {
                        // Names only: nothing is read, so it is items a second.
                        let reading = self.query.as_ref().is_some_and(|q| q.content.is_some());
                        let text = if reading {
                            let bytes = shared.bytes.load(Ordering::Relaxed);
                            let speed = human_size((bytes as f64 / seconds) as u64);
                            trf("SPEED_VALUE", &[&speed])
                        } else {
                            let items = (checked as f64 / seconds) as u64;
                            trf("SPEED_ITEMS", &[&thousands(items)])
                        };
                        ui.label(tr("SPEED_LABEL"));
                        ui.label(text);
                        ui.end_row();
                    }
                }
                ui.label(tr("STATUS_LABEL"));
                ui.label(status);
                ui.end_row();
            });
        if let Some(message) = &self.message {
            ui.add_space(12.0);
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
        if toggle {
            self.hide_unreadable = !self.hide_unreadable;
            self.refilter();
            ui.ctx().request_repaint();
        }
    }

    fn hits(&mut self, ui: &mut egui::Ui) {
        if self.hit.0 != self.focus {
            self.hit = (self.focus, 0);
            // A newly chosen file opens at its first match.
            self.show_hit = true;
        }
        let mut current = self.hit.1;
        let mut show = self.show_hit;
        let covered = self.about.is_some()
            || self.preferences
            || self.help
            || self.shortcuts
            || self.update.is_open();
        let Some(row) = self.focus.and_then(|i| self.rows.get(i)) else {
            ui.label(tr("SELECT_A_RESULT"));
            return;
        };
        ui.add(egui::Label::new(RichText::new(row.full_path()).strong()).wrap());
        if let Some(error) = &row.found.error {
            let message = trf("COULD_NOT_BE_READ", &[error]);
            ui.colored_label(ui.visuals().error_fg_color, message);
            return;
        }
        if row.found.folder {
            ui.label(tr("KIND_FOLDER"));
            return;
        }
        if row.found.partial.is_some() {
            ui.label(tr("READING"));
            return;
        }
        if row.found.lines.is_empty() {
            ui.label(tr("NO_LINES"));
            return;
        }
        let (hits, shown) = (row.found.hits.to_string(), row.found.lines.len());
        ui.label(trf("HITS_SHOWN", &[&hits, &shown.to_string()]));
        let total: usize = row.found.lines.iter().map(|l| l.ranges.len()).sum();
        if total > 0 {
            current = current.min(total - 1);
            let mut step = 0;
            if !covered {
                ui.input(|i| {
                    if i.key_pressed(Key::F3) {
                        step = if i.modifiers.shift { total - 1 } else { 1 };
                    }
                });
            }
            ui.horizontal(|ui| {
                let previous = format!("{} (Shift+F3)", tr("PREV_HIT"));
                if icon_button(ui, Icon::ChevronUp, false, &previous).clicked() {
                    step = total - 1;
                }
                let next = format!("{} (F3)", tr("NEXT_HIT"));
                if icon_button(ui, Icon::Chevron, false, &next).clicked() {
                    step = 1;
                }
                if step > 0 {
                    current = (current + step) % total;
                    show = true;
                }
                ui.label(format!("{} / {total}", current + 1));
            });
        }
        // The line the current match is on, and which of that line's it is.
        let mut at_hit = (usize::MAX, 0);
        let mut before = 0;
        for (i, line) in row.found.lines.iter().enumerate() {
            if current < before + line.ranges.len() {
                at_hit = (i, current - before);
                break;
            }
            before += line.ranges.len();
        }
        ui.separator();
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        let plain = TextFormat::simple(font.clone(), ui.visuals().text_color());
        let marked = TextFormat {
            background: Color32::from_rgb(255, 226, 90),
            ..TextFormat::simple(font.clone(), Color32::BLACK)
        };
        let chosen = TextFormat {
            background: Color32::from_rgb(255, 140, 40),
            ..marked.clone()
        };
        let number = TextFormat::simple(font, ui.visuals().weak_text_color());
        let height = ui.text_style_height(&egui::TextStyle::Monospace);
        // The lines are here, so the jump to the match happens now, once.
        self.show_hit = false;
        let mut area = egui::ScrollArea::both().auto_shrink(false);
        if show && at_hit.0 != usize::MAX {
            // Only the lines in view are drawn, so the line is brought there
            // first; the match itself is scrolled to once it is drawn.
            let step = height + ui.spacing().item_spacing.y;
            let top = at_hit.0 as f32 * step - ui.available_height() / 3.0;
            area = area.vertical_scroll_offset(top.max(0.0));
        }
        area.show_rows(ui, height, row.found.lines.len(), |ui, range| {
            for (index, line) in range.clone().zip(&row.found.lines[range]) {
                let mut job = LayoutJob::default();
                let place = if line.at_offset {
                    format!("{:08X}  ", line.number)
                } else {
                    format!("{:>6}  ", line.number)
                };
                job.append(&place, 0.0, number.clone());
                let mut at = 0;
                let mut target = None;
                for (n, &(start, end)) in line.ranges.iter().enumerate() {
                    let parts = (line.text.get(at..start), line.text.get(start..end));
                    if let (Some(before), Some(hit)) = parts {
                        job.append(before, 0.0, plain.clone());
                        let here = (index, n) == at_hit;
                        if here {
                            target = Some(job.text.chars().count());
                        }
                        job.append(hit, 0.0, if here { &chosen } else { &marked }.clone());
                        at = end;
                    }
                }
                job.append(&line.text[at..], 0.0, plain.clone());
                let galley =
                    (show && target.is_some()).then(|| ui.painter().layout_job(job.clone()));
                let response = ui.add(egui::Label::new(job).extend().sense(egui::Sense::click()));
                if let (Some(galley), Some(target)) = (galley, target) {
                    let cursor = egui::text::CCursor::new(target);
                    let place = galley.pos_from_cursor(cursor);
                    let place = place.translate(response.rect.min.to_vec2());
                    ui.scroll_to_rect(place.expand2(egui::vec2(60.0, 0.0)), None);
                }
                response.context_menu(|ui| {
                    if ui.button(tr("COPY_TO_CLIPBOARD")).clicked() {
                        ui.ctx().copy_text(line.text.clone());
                        ui.close();
                    }
                });
            }
        });
        self.hit.1 = current;
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        self.resort();
        let mut clicked = None;
        let mut action = None;
        let mut sort_clicked = None;

        // Keyboard: arrows move the selection, Enter opens it.
        let typing = ui.ctx().egui_wants_keyboard_input();
        let mut scroll_to = None;
        // Nor are the keys for the table while something is open over it.
        let covered = egui::Popup::is_any_open(ui.ctx())
            || self.about.is_some()
            || self.preferences
            || self.help
            || self.shortcuts
            || self.update.is_open();
        if !typing && !covered && !self.order.is_empty() {
            if ui.input(|i| i.modifiers.command && i.key_pressed(Key::A)) {
                self.selection = self.order.iter().copied().collect();
            }
            let current = self
                .focus
                .and_then(|s| self.order.iter().position(|&i| i == s));
            let (up, down, enter) = ui.input(|i| {
                (
                    i.key_pressed(Key::ArrowUp),
                    i.key_pressed(Key::ArrowDown),
                    i.key_pressed(Key::Enter),
                )
            });
            if up || down {
                let next = match current {
                    Some(p) if up => p.saturating_sub(1),
                    Some(p) => (p + 1).min(self.order.len() - 1),
                    None => 0,
                };
                let shift = ui.input(|i| i.modifiers.shift);
                self.select(self.order[next], shift, false, false);
                self.tab = Tab::Hits;
                scroll_to = Some(next);
            }
            if enter && current.is_some() {
                action = self.focus.map(|i| (i, Action::Open));
            }
        }

        let columns = self.settings.columns.clone();
        let mut widths = self.settings.widths.clone();
        let mut moved = None;
        let mut drop_line = None;
        let mut types = self.types.clone();
        // Eight columns are wider than a small window, so the list scrolls sideways.
        // The table's own vertical bar would sit past the last column, out of
        // sight, so one is drawn at the edge of the panel instead.
        let mut area = ui.available_rect_before_wrap();
        let bar_left = area.right() - style::SCROLL_BAR;
        area.max.x = bar_left - 4.0;
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(area));
        let body = egui::ScrollArea::horizontal()
            .auto_shrink(false)
            .show(&mut inner, |ui| {
                let mut table = TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .auto_shrink(false)
                    .sense(egui::Sense::click())
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
                if let Some(offset) = self.scroll_offset.take() {
                    table = table.vertical_scroll_offset(offset);
                }
                for &column in &columns {
                    let width = widths.get(&column).copied();
                    let width = width.unwrap_or_else(|| default_width(column));
                    // Type also has its filter button to fit.
                    let least = if column == ListColumn::Kind {
                        96.0
                    } else {
                        40.0
                    };
                    let column = Column::initial(width.max(least));
                    table = table.column(column.at_least(least).clip(true));
                }
                if std::mem::take(&mut self.reset_table) {
                    table.reset();
                }
                if let Some(row) = scroll_to {
                    table = table.scroll_to_row(row, None);
                }
                table
                    .header(30.0, |mut header| {
                        for &column in &columns {
                            header.col(|ui| {
                                let direction = self
                                    .sort
                                    .and_then(|(s, ascending)| (s == column).then_some(ascending));
                                let title = column_title(column);
                                // Cells stack their widgets, so the filter needs a row.
                                let response = ui
                                    .horizontal(|ui| {
                                        let response = style::sort_header(ui, &title, direction);
                                        if column == ListColumn::Kind {
                                            type_menu(ui, &self.kinds, &mut types);
                                        }
                                        response
                                    })
                                    .inner;
                                if response.clicked() {
                                    sort_clicked = Some(column);
                                }
                                // Dragging a header onto another moves its column.
                                response.dnd_set_drag_payload(column);
                                if response.dragged() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                                }
                                let cell = ui.max_rect();
                                widths.insert(column, cell.width());
                                let over = ui.rect_contains_pointer(cell);
                                if let Some(dragged) =
                                    egui::DragAndDrop::payload::<ListColumn>(ui.ctx())
                                    && over
                                    && *dragged != column
                                {
                                    let color = ui.visuals().selection.bg_fill;
                                    ui.painter().rect_stroke(
                                        cell,
                                        4.0,
                                        egui::Stroke::new(2.0, color),
                                        egui::StrokeKind::Inside,
                                    );
                                    // A column moved rightwards lands after
                                    // this one, leftwards before it.
                                    let at = |c| columns.iter().position(|&o| o == c);
                                    let gap = ui.spacing().item_spacing.x / 2.0;
                                    drop_line = Some(if at(*dragged) < at(column) {
                                        cell.right() + gap
                                    } else {
                                        cell.left() - gap
                                    });
                                    if ui.input(|i| i.pointer.any_released()) {
                                        moved = Some((*dragged, column));
                                    }
                                }
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(26.0, self.order.len(), |mut table_row| {
                            let index = self.order[table_row.index()];
                            let row = &self.rows[index];
                            let selected = self.selection.contains(&index);
                            table_row.set_selected(selected);
                            // Red for unreadable, blue for inside an archive.
                            // The selection colour wins, to stay legible.
                            let unreadable = row.found.error.is_some();
                            let member = row.found.member.is_some();
                            let colored = |ui: &egui::Ui| {
                                if selected {
                                    None
                                } else if unreadable {
                                    Some(ui.visuals().error_fg_color)
                                } else if member {
                                    Some(style::archive_color(ui.visuals().dark_mode))
                                } else {
                                    None
                                }
                            };
                            let cell = |ui: &mut egui::Ui, text: &str| {
                                let mut text = RichText::new(text);
                                if let Some(color) = colored(ui) {
                                    text = text.color(color);
                                }
                                ui.add(egui::Label::new(text).selectable(false).truncate());
                            };
                            // The name has an icon in front: a folder, or a page.
                            let named = |ui: &mut egui::Ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    let side = ui.text_style_height(&egui::TextStyle::Body);
                                    let (rect, _) = ui.allocate_exact_size(
                                        egui::vec2(side, side),
                                        egui::Sense::hover(),
                                    );
                                    let color = colored(ui).unwrap_or_else(|| {
                                        if row.found.folder {
                                            style::folder_color(ui.visuals().dark_mode)
                                        } else {
                                            ui.visuals().weak_text_color()
                                        }
                                    });
                                    style::paint_entry(ui.painter(), rect, row.found.folder, color);
                                    cell(ui, &row.name);
                                });
                            };
                            for &column in &columns {
                                table_row.col(|ui| match column {
                                    ListColumn::Name => named(ui),
                                    ListColumn::Location => cell(ui, &row.location),
                                    ListColumn::Size if row.found.folder => {}
                                    ListColumn::Size => cell(ui, &human_size(row.found.size)),
                                    ListColumn::Hits if row.found.hits > 0 => {
                                        cell(ui, &row.found.hits.to_string())
                                    }
                                    ListColumn::Hits => {}
                                    ListColumn::Kind => cell(ui, &row.kind),
                                    ListColumn::Modified => {
                                        cell(ui, &format_time(row.found.modified))
                                    }
                                    ListColumn::Created => {
                                        cell(ui, &format_time(row.found.created))
                                    }
                                    ListColumn::Accessed => {
                                        cell(ui, &format_time(row.found.accessed))
                                    }
                                });
                            }

                            let response = table_row.response();
                            if response.clicked() || response.secondary_clicked() {
                                clicked = Some((index, response.secondary_clicked()));
                            }
                            if response.double_clicked() {
                                action = Some((index, Action::Open));
                            }
                            response.context_menu(|ui| {
                                let entries = [
                                    Some(("OPEN", Action::Open)),
                                    Some(("EXPLORE_HERE", Action::OpenFolder)),
                                    Some(("SHELL_HERE", Action::Shell)),
                                    Some(("COPY_PATH", Action::CopyPath)),
                                    Some(("COPY_NAME", Action::CopyName)),
                                    None,
                                    Some(("SEARCH_SELECTION", Action::SearchSelection)),
                                    Some(("SEARCH_RESULTS", Action::SearchResults)),
                                ];
                                for entry in entries {
                                    let Some((label, a)) = entry else {
                                        ui.separator();
                                        continue;
                                    };
                                    if ui.button(tr(label)).clicked() {
                                        action = Some((index, a));
                                        ui.close();
                                    }
                                }
                            });
                        });
                    })
            })
            .inner;

        if let Some(x) = drop_line {
            let color = ui.visuals().selection.bg_fill;
            ui.painter().with_clip_rect(area.expand(3.0)).vline(
                x,
                area.top()..=body.inner_rect.bottom(),
                egui::Stroke::new(3.0, color),
            );
        }
        let track = egui::Rect::from_x_y_ranges(
            bar_left..=bar_left + style::SCROLL_BAR,
            body.inner_rect.y_range(),
        );
        let dragged = style::scroll_bar(
            ui,
            track,
            body.state.clamped_offset().y,
            body.inner_rect.height(),
            body.content_size.y,
        );
        if dragged.is_some() {
            self.scroll_offset = dragged;
            ui.ctx().request_repaint();
        }
        self.settings.widths = widths;
        if types != self.types {
            self.types = types;
            self.refilter();
            ui.ctx().request_repaint();
        }
        if let Some((dragged, target)) = moved {
            move_column(&mut self.settings.columns, dragged, target);
            self.reset_table = true;
            // Saved at once, in case the window never closes cleanly.
            self.persist(None);
            ui.ctx().request_repaint();
        }
        if let Some(by) = sort_clicked {
            let ascending = !matches!(self.sort, Some((s, true)) if s == by);
            self.sort = Some((by, ascending));
            self.sort_dirty = true;
            self.last_sort = Instant::now() - Duration::from_secs(1);
        }
        if let Some((index, secondary)) = clicked {
            let (shift, command) = ui.input(|i| (i.modifiers.shift, i.modifiers.command));
            self.select(index, shift, command, secondary);
            self.tab = Tab::Hits;
        }
        if let Some((index, action)) = action {
            self.act(ui.ctx(), index, action);
        }
    }

    /// Applies a click the way file managers do.
    fn select(&mut self, index: usize, shift: bool, command: bool, secondary: bool) {
        let position = |i| self.order.iter().position(|&o| o == i);
        let range = (shift && !secondary)
            .then(|| self.anchor.and_then(position).zip(position(index)))
            .flatten();
        if secondary {
            // The menu acts on the selection, unless opened outside it.
            if !self.selection.contains(&index) {
                self.selection = HashSet::from([index]);
                self.anchor = Some(index);
            }
        } else if let Some((from, to)) = range {
            if !command {
                self.selection.clear();
            }
            let span = &self.order[from.min(to)..=from.max(to)];
            self.selection.extend(span.iter().copied());
        } else {
            if !command {
                self.selection = HashSet::from([index]);
            } else if !self.selection.remove(&index) {
                self.selection.insert(index);
            }
            self.anchor = Some(index);
        }
        self.focus = Some(index);
    }

    /// The selected rows, in the order shown.
    fn selected_rows(&self) -> impl Iterator<Item = &Row> {
        self.order
            .iter()
            .filter(|i| self.selection.contains(i))
            .map(|&i| &self.rows[i])
    }

    /// Makes later searches look only at these files.
    fn search_within(&mut self, selection: Selection, what: &str) {
        if selection.is_empty() {
            return;
        }
        let count = selection.len();
        let label = trn(what, count as u64, &[&count.to_string()]);
        self.scope = Some((Arc::new(selection), label));
    }

    fn act(&mut self, ctx: &egui::Context, index: usize, action: Action) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let path = &row.found.path;
        let entry = |row: &'_ Row| (row.found.path.clone(), row.found.member.clone());
        // A folder holds no text of its own to search again.
        let files = |row: &&Row| !row.found.folder;
        let selection_of = |entries: Vec<(PathBuf, Option<String>)>| {
            Selection::new(entries.iter().map(|(p, m)| (p.as_path(), m.as_deref())))
        };
        match action {
            Action::CopyPath => {
                let paths: Vec<_> = self.selected_rows().map(Row::full_path).collect();
                ctx.copy_text(paths.join("\n"));
            }
            Action::CopyName => {
                let names: Vec<_> = self.selected_rows().map(|r| r.name.as_str()).collect();
                ctx.copy_text(names.join("\n"));
            }
            // An archive member opens the archive itself.
            Action::Open => self.message = open(path).err(),
            Action::OpenFolder => {
                self.message = open(path.parent().unwrap_or(path)).err();
            }
            Action::Shell => {
                self.message = shell(path.parent().unwrap_or(path)).err();
            }
            Action::SearchSelection => {
                let entries = self.selected_rows().filter(files).map(entry).collect();
                self.search_within(selection_of(entries), "SCOPE_SELECTION");
            }
            Action::SearchResults => {
                let shown = self.order.iter().map(|&i| &self.rows[i]);
                let entries = shown.filter(files).map(entry).collect();
                self.search_within(selection_of(entries), "SCOPE_RESULTS");
            }
        }
        if self.message.is_some() {
            self.tab = Tab::Summary;
        }
    }
}

/// The terminal chosen in KDE's settings, from the text of `kdeglobals`.
fn kde_terminal(kdeglobals: &str) -> Option<&str> {
    let mut general = false;
    for line in kdeglobals.lines().map(str::trim) {
        if line.starts_with('[') {
            general = line == "[General]";
        } else if general && let Some(command) = line.strip_prefix("TerminalApplication=") {
            return Some(command.trim()).filter(|c| !c.is_empty());
        }
    }
    None
}

const NEW_ISSUE: &str = "https://github.com/a-kurczyn/ransack/issues/new";

/// What was chosen in the main menu.
#[derive(Clone, Copy)]
enum Pick {
    Settings,
    Shortcuts,
    Syntax,
    Export,
    Update,
    ReportBug,
    About,
    Quit,
}

/// The main menu under `button`. Opened by the keyboard, its first entry takes
/// the focus, so that the arrows move through it.
fn main_menu(button: &egui::Response, by_key: bool, results: bool) -> Option<Pick> {
    let mut picked = None;
    let mut focus = by_key;
    egui::Popup::menu(button).show(|ui| {
        let mut item = |ui: &mut egui::Ui, label: &str, keys: &str, pick: Pick| {
            let response = ui.add(egui::Button::new(label).shortcut_text(keys));
            if std::mem::take(&mut focus) {
                response.request_focus();
            }
            if response.clicked() {
                picked = Some(pick);
                ui.close();
            }
        };
        item(ui, &tr("SETTINGS"), "", Pick::Settings);
        item(ui, &tr("SHORTCUTS"), "", Pick::Shortcuts);
        item(ui, &tr("SYNTAX"), "", Pick::Syntax);
        ui.separator();
        ui.add_enabled_ui(results, |ui| {
            item(ui, &tr("EXPORT_CSV"), "", Pick::Export);
        });
        ui.separator();
        item(ui, &tr("CHECK_UPDATES"), "", Pick::Update);
        item(ui, &tr("REPORT_BUG"), "", Pick::ReportBug);
        item(ui, &tr("ABOUT"), "", Pick::About);
        ui.separator();
        item(ui, &tr("QUIT"), "Ctrl+Q", Pick::Quit);
    });
    picked
}

/// What a terminal needs to be told to open in `folder`, beyond being started
/// there: some hand the new window to a process that is already running
/// somewhere else.
fn folder_args(program: &str, folder: &Path) -> Vec<OsString> {
    let name = Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let flags: &[&str] = match name {
        "konsole" => &["--workdir"],
        "ptyxis" => &["--new-window", "--working-directory"],
        "kgx" => &["--working-directory"],
        _ => return Vec::new(),
    };
    let mut args: Vec<OsString> = flags.iter().map(OsString::from).collect();
    args.push(folder.into());
    args
}

/// Opens a terminal window in `folder`.
fn shell(folder: &Path) -> Result<(), String> {
    let kdeglobals = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".config/kdeglobals"))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();
    let chosen = kde_terminal(&kdeglobals).map(str::to_owned);
    let candidates = chosen.into_iter().chain(std::env::var("TERMINAL")).chain(
        [
            "konsole",
            "xdg-terminal-exec",
            "gnome-terminal",
            "ptyxis",
            "kgx",
            "xfce4-terminal",
            "xterm",
        ]
        .map(str::to_owned),
    );
    for candidate in candidates {
        // The setting may carry arguments of its own.
        let mut words = candidate.split_whitespace();
        let Some(program) = words.next() else {
            continue;
        };
        let mut command = Command::new(program);
        command.args(words).current_dir(folder);
        command.args(folder_args(program, folder));
        match command.spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || child.wait());
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(trf("ERR_CANNOT_RUN", &[program, &e.to_string()])),
        }
    }
    Err(tr("ERR_NO_TERMINAL"))
}

/// Hands the path to the desktop's default application.
fn open(path: &Path) -> Result<(), String> {
    let mut child = Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map_err(|e| trf("ERR_CANNOT_RUN", &["xdg-open", &e.to_string()]))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

fn match_case(ui: &mut egui::Ui, ignore_case: &mut bool) {
    // Lit means upper and lower case are treated the same.
    let side = style::tool_size(ui);
    let button = egui::Button::new("Aa")
        .min_size(egui::Vec2::splat(side))
        .selected(*ignore_case);
    let tooltip = if *ignore_case {
        tr("CASE_ON")
    } else {
        tr("CASE_OFF")
    };
    // The usual padding would make it wider than the other square buttons.
    let response = ui.scope(|ui| {
        ui.spacing_mut().button_padding.x = 0.0;
        ui.add(button)
    });
    if response.inner.on_hover_text(tooltip).clicked() {
        *ignore_case = !*ignore_case;
    }
}

/// Dropdown of recent values; choosing one puts it in the field.
fn history(
    ui: &mut egui::Ui,
    field: &egui::Response,
    chosen: &mut Option<String>,
    past: &[String],
    tooltip: &str,
) {
    let button = icon_button(ui, Icon::Chevron, false, tooltip);
    // The button opens the list, which hangs under the whole field.
    let popup = egui::Popup::menu(&button).anchor(field);
    let margin = egui::Frame::popup(ui.style()).total_margin().sum().x;
    let width = field.rect.width() - margin;
    popup.width(width).show(|ui| {
        ui.set_width(width);
        if past.is_empty() {
            ui.label(tr("NOTHING_YET"));
        }
        egui::ScrollArea::vertical()
            .max_height(320.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for entry in past {
                    let item = egui::Button::new(entry).truncate();
                    if ui.add(item).clicked() {
                        *chosen = Some(entry.clone());
                        ui.close();
                    }
                }
            });
    });
}

/// The results as a CSV file. It starts with a byte order mark, without which
/// spreadsheets read accented names wrongly.
fn results_csv<'a>(rows: impl Iterator<Item = &'a Row>) -> String {
    fn line(out: &mut String, fields: &[String]) {
        for (i, field) in fields.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            // A spreadsheet takes a field that starts like this for a formula,
            // and a file can be named anything.
            let field = match field.starts_with(['=', '+', '-', '@', '\t', '\r']) {
                true => Cow::Owned(format!("'{field}")),
                false => Cow::Borrowed(field.as_str()),
            };
            if field.contains([',', '"', '\n', '\r']) {
                out.push('"');
                out.push_str(&field.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(&field);
            }
        }
        out.push_str("\r\n");
    }
    let mut out = String::from('\u{feff}');
    let columns = [
        "COL_NAME",
        "COL_LOCATION",
        "COL_SIZE",
        "COL_TYPE",
        "COL_MODIFIED",
        "COL_CREATED",
        "COL_ACCESSED",
        "COL_ERROR",
    ];
    line(&mut out, &columns.map(tr));
    for row in rows {
        let found = &row.found;
        line(
            &mut out,
            &[
                row.name.clone(),
                row.location.clone(),
                if found.folder {
                    String::new()
                } else {
                    found.size.to_string()
                },
                row.kind.clone(),
                format_time(found.modified),
                format_time(found.created),
                format_time(found.accessed),
                found.error.clone().unwrap_or_default(),
            ],
        );
    }
    out
}

/// Whether a row passes the filters on the list.
fn shows(row: &Row, types: &BTreeSet<String>, hide_unreadable: bool) -> bool {
    (types.is_empty() || types.contains(&row.kind))
        && !(hide_unreadable && row.found.error.is_some())
}

/// The drop-down on the Type header: tick the types to show.
fn type_menu(ui: &mut egui::Ui, kinds: &BTreeSet<String>, types: &mut BTreeSet<String>) {
    let button = style::filter_button(ui, !types.is_empty(), &tr("FILTER_BY_TYPE"));
    // Stays open while several are ticked.
    let popup =
        egui::Popup::menu(&button).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    popup.show(|ui| {
        ui.set_min_width(160.0);
        if ui.button(tr("SHOW_ALL_TYPES")).clicked() {
            types.clear();
        }
        ui.separator();
        // Ticked types stay listed even when no result has them.
        let mut listed: BTreeSet<&str> = kinds.iter().map(String::as_str).collect();
        listed.extend(types.iter().map(String::as_str));
        let mut toggled = None;
        egui::ScrollArea::vertical()
            .max_height(360.0)
            .show(ui, |ui| {
                for &kind in &listed {
                    let name = if kind.is_empty() {
                        tr("NO_TYPE")
                    } else {
                        kind.to_owned()
                    };
                    let mut on = types.contains(kind);
                    if ui.checkbox(&mut on, name).changed() {
                        toggled = Some((kind.to_owned(), on));
                    }
                }
            });
        match toggled {
            Some((kind, true)) => {
                types.insert(kind);
            }
            Some((kind, false)) => {
                types.remove(&kind);
            }
            None => {}
        }
    });
}

/// Returns true when Enter was pressed in one of its fields.
fn advanced(ui: &mut egui::Ui, settings: &mut Settings, fields: &mut Vec<egui::Id>) -> bool {
    let mut enter = false;
    ui.add_space(6.0);
    ui.group(|ui| {
        ui.set_width(ui.available_width());
        // All in one row if it fits, which also depends on the language.
        let available = ui.available_width();
        let measured = ui.scope_id().with(("one row needs", lang::current()));
        let needed = ui.data(|d| d.get_temp(measured)).unwrap_or(1180.0_f32);
        let wide = available >= needed;
        let top = ui.horizontal_top(|ui| {
            syntax_grid(ui, settings);
            ui.add_space(24.0);
            egui::Grid::new("dates")
                .num_columns(5)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    date_row(ui, "COL_MODIFIED", &mut settings.modified);
                    date_row(ui, "COL_CREATED", &mut settings.created);
                    date_row(ui, "COL_ACCESSED", &mut settings.accessed);
                });
            if wide {
                ui.add_space(24.0);
                enter |= attribute_grid(ui, settings, fields);
            }
        });
        let width = top.response.rect.width();
        if wide && width > available + 0.5 {
            ui.data_mut(|d| d.insert_temp(measured, width));
            ui.ctx().request_repaint();
        }
        if !wide {
            ui.add_space(6.0);
            enter |= attribute_grid(ui, settings, fields);
        }
    });
    enter
}

fn syntax_grid(ui: &mut egui::Ui, settings: &mut Settings) {
    egui::Grid::new("syntax")
        .num_columns(2)
        .spacing([8.0, 6.0])
        .show(ui, |ui| {
            ui.label(tr("FILE_NAME_LABEL"));
            ui.horizontal(|ui| {
                let value = &mut settings.name_syntax;
                ui.radio_value(value, Syntax::Plain, tr("WILDCARDS"));
                ui.radio_value(value, Syntax::Boolean, tr("BOOLEAN"));
                ui.radio_value(value, Syntax::Regex, tr("REGEX"));
            });
            ui.end_row();
            ui.label(tr("TEXT_LABEL"));
            ui.horizontal(|ui| {
                let value = &mut settings.text_syntax;
                ui.radio_value(value, Syntax::Plain, tr("PLAIN"));
                ui.radio_value(value, Syntax::Boolean, tr("BOOLEAN"));
                ui.radio_value(value, Syntax::Regex, tr("REGEX"));
                ui.radio_value(value, Syntax::Hex, tr("HEX"));
            });
            ui.end_row();
            ui.label("");
            // Bytes have no words.
            let words = egui::Checkbox::new(&mut settings.whole_words, tr("WHOLE_WORD"));
            ui.add_enabled(settings.text_syntax != Syntax::Hex, words);
            ui.end_row();
            ui.label(tr("SEARCH_INSIDE"));
            ui.horizontal(|ui| {
                ui.checkbox(&mut settings.documents, tr("DOCUMENTS"))
                    .on_hover_text(tr("DOCUMENTS_TIP"));
                ui.checkbox(&mut settings.binaries, tr("BINARIES"))
                    .on_hover_text(tr("BINARIES_TIP"));
                ui.checkbox(&mut settings.other_files, tr("OTHER_FILES"))
                    .on_hover_text(tr("OTHER_FILES_TIP"));
                ui.checkbox(&mut settings.archives, tr("ARCHIVES"))
                    .on_hover_text(tr("ARCHIVES_TIP"));
            });
            ui.end_row();
        });
}

/// A click on a dialog brings it to the front, where it would cover the lists
/// that open from it.
fn keep_in_front(ctx: &egui::Context, list: &egui::Response) {
    let popup = list.id.with("popup"); // How egui derives it.
    if egui::Popup::is_id_open(ctx, popup) {
        ctx.move_to_top(egui::LayerId::new(egui::Order::Foreground, popup));
    }
}

/// Draws the settings that are not about one search. False once closed.
fn settings_window(ctx: &egui::Context, settings: &mut Settings, kde: bool) -> bool {
    let mut close = false;
    let modal = egui::Modal::new(egui::Id::unique("settings")).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.heading(tr("SETTINGS"));
        ui.add_space(8.0);
        egui::Grid::new("general")
            .num_columns(2)
            .spacing([8.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr("THEME_LABEL"));
                ui.horizontal(|ui| {
                    let value = &mut settings.theme;
                    let follow = tr(if kde { "FOLLOW_KDE" } else { "FOLLOW_DESKTOP" });
                    ui.radio_value(value, ThemeChoice::Auto, follow);
                    ui.radio_value(value, ThemeChoice::Light, tr("LIGHT"));
                    ui.radio_value(value, ThemeChoice::Dark, tr("DARK"));
                });
                ui.end_row();
                ui.label(tr("LANGUAGE_LABEL"));
                let languages = lang::available();
                let current = languages
                    .iter()
                    .find(|(code, _)| *code == settings.language);
                let shown = current.map_or(settings.language.clone(), |(_, name)| name.clone());
                let list = egui::ComboBox::from_id_salt("language")
                    .width(140.0)
                    .selected_text(shown)
                    .show_ui(ui, |ui| {
                        for (code, name) in &languages {
                            let chosen = *code == settings.language;
                            if ui.selectable_label(chosen, name).clicked() && !chosen {
                                settings.language = code.clone();
                                lang::set(code);
                                ui.ctx().request_repaint();
                            }
                        }
                    });
                keep_in_front(ui.ctx(), &list.response);
                ui.end_row();
                ui.label(tr("HISTORY_LABEL"));
                ui.horizontal(|ui| {
                    ui.label(tr("REMEMBER_LAST"));
                    let limit =
                        egui::DragValue::new(&mut settings.history_limit).range(0..=MAX_HISTORY);
                    ui.add(limit);
                    ui.label(tr("SEARCHES"));
                });
                ui.end_row();
                ui.label(tr("UNPACK_LABEL"));
                ui.horizontal(|ui| {
                    ui.add(
                        egui::DragValue::new(&mut settings.unpack_limit)
                            .range(1..=MAX_UNPACK)
                            // Only a whole number counts, and only once typed out:
                            // "8 TB" must not end up as 8.
                            .custom_parser(|text| text.trim().parse::<u64>().ok().map(|n| n as f64))
                            .update_while_editing(false),
                    )
                    .on_hover_text(tr("UNPACK_TIP"));
                    let unit = &mut settings.unpack_unit;
                    *unit = (*unit).min(UNPACK_UNITS.len() - 1);
                    let list = egui::ComboBox::from_id_salt("unpack unit")
                        .width(60.0)
                        .selected_text(UNPACK_UNITS[*unit].0)
                        .show_ui(ui, |ui| {
                            for (i, (label, _)) in UNPACK_UNITS.iter().enumerate() {
                                ui.selectable_value(unit, i, *label);
                            }
                        });
                    keep_in_front(ui.ctx(), &list.response);
                    ui.label(tr("PER_FILE"));
                });
                ui.end_row();
            });
        ui.add_space(12.0);
        close = ui.button(tr("CLOSE")).clicked();
    });
    !(close || modal.should_close())
}

/// Size, ownership and permissions.
fn attribute_grid(ui: &mut egui::Ui, settings: &mut Settings, fields: &mut Vec<egui::Id>) -> bool {
    let mut enter = false;
    let mut field = |ui: &mut egui::Ui, value: &mut String, width: f32, hint: &str| {
        let edit = TextEdit::singleline(value)
            .desired_width(width)
            .hint_text(hint);
        let response = ui.add_sized([width, 20.0], edit);
        fields.push(response.id);
        enter |= response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
    };
    egui::Grid::new("attributes")
        .num_columns(2)
        .spacing([8.0, 6.0])
        .show(ui, |ui| {
            ui.label(tr("SIZE_LABEL"));
            ui.horizontal(|ui| {
                field(ui, &mut settings.min, 70.0, &tr("MIN"));
                field(ui, &mut settings.max, 70.0, &tr("MAX"));
                egui::ComboBox::from_id_salt("unit")
                    .width(60.0)
                    .selected_text(unit_label(settings.unit))
                    .show_ui(ui, |ui| {
                        for i in 0..UNITS.len() {
                            ui.selectable_value(&mut settings.unit, i, unit_label(i));
                        }
                    });
            });
            ui.end_row();
            ui.label(tr("OWNER_LABEL"));
            field(ui, &mut settings.owner, 180.0, &tr("OWNER_HINT"));
            ui.end_row();
            ui.label(tr("GROUP_LABEL"));
            field(ui, &mut settings.group, 180.0, &tr("GROUP_HINT"));
            ui.end_row();
            ui.label(tr("PERMISSIONS_LABEL"));
            ui.horizontal(|ui| {
                let label = |kind| match kind {
                    PermissionMatch::Exactly => tr("EXACTLY"),
                    PermissionMatch::AllOf => tr("ALL_OF"),
                    PermissionMatch::AnyOf => tr("ANY_OF"),
                };
                egui::ComboBox::from_id_salt("permission match")
                    .width(70.0)
                    .selected_text(label(settings.permission_match))
                    .show_ui(ui, |ui| {
                        for kind in [
                            PermissionMatch::Exactly,
                            PermissionMatch::AllOf,
                            PermissionMatch::AnyOf,
                        ] {
                            ui.selectable_value(&mut settings.permission_match, kind, label(kind));
                        }
                    });
                field(
                    ui,
                    &mut settings.permissions,
                    100.0,
                    &tr("PERMISSIONS_HINT"),
                );
            });
            ui.end_row();
        });
    enter
}

fn date_row(ui: &mut egui::Ui, label: &str, filter: &mut DateFilter) {
    ui.label(format!("{}:", tr(label)));
    let pick = |ui: &mut egui::Ui, text: &str, on: &mut bool, date: &mut Option<Date>| {
        ui.checkbox(on, tr(text));
        let mut shown = date.unwrap_or_else(today);
        let id = format!("{label} {text}");
        let button = DatePickerButton::new(&mut shown)
            .id_salt(&id)
            .show_icon(false);
        if ui.add_enabled(*on, button).changed() {
            *date = Some(shown);
        }
    };
    pick(ui, "FROM", &mut filter.after_on, &mut filter.after);
    pick(ui, "TO", &mut filter.before_on, &mut filter.before);
    ui.end_row();
}

fn unit_label(unit: usize) -> String {
    match unit {
        0 => tr("BYTES"),
        _ => UNITS[unit].0.to_owned(),
    }
}

/// A count with a comma between groups of three digits: 1,234,567.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn human_size(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < 4 {
        value /= 1024.0;
        unit += 1;
    }
    match unit {
        0 => format!("{bytes} B"),
        _ => format!("{value:.1} {}", ["B", "KB", "MB", "GB", "TB"][unit]),
    }
}

/// The field Tab goes to from `focused`: the next or previous one, around the
/// ends, and the first or last from anywhere else.
fn next_field(fields: &[egui::Id], focused: Option<egui::Id>, step: isize) -> Option<egui::Id> {
    let count = fields.len() as isize;
    if count == 0 {
        return None;
    }
    let next = match fields.iter().position(|&id| Some(id) == focused) {
        Some(at) => (at as isize + step).rem_euclid(count),
        None if step > 0 => 0,
        None => count - 1,
    };
    Some(fields[next as usize])
}

impl eframe::App for App {
    /// Takes Tab away from egui, which would stop at every button.
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        if self.preferences {
            return;
        }
        input.events.retain(|event| match event {
            egui::Event::Key {
                key: Key::Tab,
                pressed,
                modifiers,
                ..
            } if !modifiers.ctrl && !modifiers.alt => {
                if *pressed {
                    self.tab_step = Some(if modifiers.shift { -1 } else { 1 });
                }
                false
            }
            _ => true,
        });
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if let Some(rx) = &self.desktop_answer
            && let Ok(dark) = rx.try_recv()
        {
            self.desktop_dark = dark;
            self.desktop_answer = None;
            self.applied_theme = None;
        }
        if self.applied_theme != Some(self.settings.theme) {
            let theme = self.settings.theme;
            style::apply(ui.ctx(), theme, self.kde_colors.as_ref(), self.desktop_dark);
            self.applied_theme = Some(theme);
        }
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Q)) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.receive(ui.ctx());
        self.detail(ui.ctx());
        if let Some(rx) = &self.picking
            && let Ok(choice) = rx.try_recv()
        {
            if let Some(folder) = choice.folder {
                let current = if choice.add { &self.settings.root } else { "" };
                self.settings.root = add_locations(current, &[folder]);
                self.scope = None;
            }
            self.picking = None;
        }
        if let Some(rx) = &self.exporting
            && let Ok(result) = rx.try_recv()
        {
            self.exporting = None;
            if let Err(e) = result {
                self.message = Some(e);
                self.tab = Tab::Summary;
            }
        }
        Panel::top("form").show(ui, |ui| self.form_panel(ui));
        Panel::right("side")
            .resizable(true)
            .default_size(440.0)
            .show(ui, |ui| {
                self.side_panel(ui);
                ui.take_available_space();
            });
        egui::CentralPanel::default().show(ui, |ui| self.table(ui));
        if let Some(about) = &mut self.about {
            // Tab is for the fields, which are out of reach behind the panel.
            self.tab_step = None;
            if !about.show(ui.ctx()) {
                self.about = None;
            }
        }
        if self.help {
            self.tab_step = None;
            self.help = about::syntax_help(ui.ctx());
        }
        if self.preferences {
            if !self.korean_font {
                self.korean_font = true;
                style::install_fallback_fonts(ui.ctx(), true);
            }
            let kde = self.kde_colors.is_some();
            self.preferences = settings_window(ui.ctx(), &mut self.settings, kde);
        }
        if self.shortcuts {
            self.tab_step = None;
            self.shortcuts = about::shortcuts_help(ui.ctx());
        }
        self.update.show(ui.ctx());
        if self.update.is_open() || egui::Popup::is_any_open(ui.ctx()) {
            self.tab_step = None;
        }
        if let Some(step) = self.tab_step.take() {
            let focused = ui.ctx().memory(|m| m.focused());
            if let Some(id) = next_field(&self.fields, focused, step) {
                ui.ctx().memory_mut(|m| m.request_focus(id));
                ui.ctx().request_repaint();
            }
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.persist(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_have_commas_between_groups_of_three_digits() {
        let shown: Vec<_> = [0, 7, 999, 1000, 12_345, 1_234_567, u64::MAX]
            .map(thousands)
            .into();
        assert_eq!(
            shown,
            ["0", "7", "999", "1,000", "12,345", "1,234,567", "18,446,744,073,709,551,615"]
        );
    }

    /// An app that saves nothing, looking in `root`.
    fn app(root: &Path) -> App {
        let mut app = App::open(None, None);
        app.settings = Settings::default();
        app.settings.root = root.display().to_string();
        app
    }

    /// Lets the app take in what its threads send, until `done`.
    fn wait(app: &mut App, done: impl Fn(&App) -> bool) {
        let ctx = egui::Context::default();
        let started = Instant::now();
        while !done(app) {
            assert!(started.elapsed() < Duration::from_secs(10), "timed out");
            app.receive(&ctx);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_rejected_search_clears_the_last_results() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        let mut app = app(dir.path());
        app.start();
        wait(&mut app, |app| !app.running());
        assert_eq!(app.rows.len(), 1);

        app.settings.text_syntax = Syntax::Regex;
        app.typed.text = "(".into();
        app.start();
        wait(&mut app, |app| !app.running());
        assert!(app.rows.is_empty() && app.order.is_empty());
        assert!(app.run.is_none(), "would show as finished");
        assert!(app.message.is_some());
    }

    #[test]
    fn results_export_as_csv() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a, \"b\".txt"), "needle").unwrap();
        std::fs::write(dir.path().join("bad.docx"), "not a document").unwrap();
        let mut app = app(dir.path());
        app.typed.text = "needle".into();
        app.start();
        wait(&mut app, |app| !app.running());
        let csv = results_csv(app.order.iter().map(|&i| &app.rows[i]));
        assert!(csv.starts_with("\u{feff}Name,Location,Size,Type,"));
        assert_eq!(csv.matches("\r\n").count(), 3);
        assert!(csv.contains("\r\n\"a, \"\"b\"\".txt\","), "{csv}");
        let bad = csv.lines().find(|l| l.starts_with("bad.docx,")).unwrap();
        assert!(
            !bad.ends_with(','),
            "the reason is in the last column: {bad}"
        );
    }

    #[test]
    fn matching_folders_are_listed_as_folders() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("FOTOS_ACTUALIZADO/sub")).unwrap();
        std::fs::write(dir.path().join("FOTOS_ACTUALIZADO/sub/a.txt"), "x").unwrap();
        std::fs::write(dir.path().join("actualizado.txt"), "hello").unwrap();
        let mut app = app(dir.path());
        app.typed.name = "actualizado".into();
        app.start();
        wait(&mut app, |app| !app.running());
        let rows: Vec<_> = app
            .order
            .iter()
            .map(|&i| (app.rows[i].name.as_str(), app.rows[i].kind.as_str()))
            .collect();
        assert!(rows.contains(&("FOTOS_ACTUALIZADO", "Folder")), "{rows:?}");
        assert!(rows.contains(&("actualizado.txt", "TXT")), "{rows:?}");
        assert_eq!(rows.len(), 2);
        let csv = results_csv(app.order.iter().map(|&i| &app.rows[i]));
        let folder = csv
            .lines()
            .find(|l| l.starts_with("FOTOS_ACTUALIZADO,"))
            .unwrap();
        assert!(
            folder.contains(",,Folder,"),
            "no size, and the type: {folder}"
        );
        // Only the file is searched again.
        app.selection = (0..app.rows.len()).collect();
        let ctx = egui::Context::default();
        app.act(&ctx, 0, Action::SearchSelection);
        assert_eq!(app.scope.as_ref().map(|(s, _)| s.len()), Some(1));
    }

    #[test]
    fn csv_names_cannot_start_a_formula() {
        let dir = tempfile::tempdir().unwrap();
        let names = [
            "=SUM(A1).txt",
            "+cmd.txt",
            "-dash.txt",
            "@home.txt",
            "=a,b.txt",
            "plain-1.txt",
        ];
        for name in names {
            std::fs::write(dir.path().join(name), "needle").unwrap();
        }
        let mut app = app(dir.path());
        app.typed.text = "needle".into();
        app.start();
        wait(&mut app, |app| !app.running());
        let csv = results_csv(app.order.iter().map(|&i| &app.rows[i]));
        for start in [
            "'=SUM(A1).txt,",
            "'+cmd.txt,",
            "'-dash.txt,",
            "'@home.txt,",
            "\"'=a,b.txt\",",
            "plain-1.txt,",
        ] {
            assert!(csv.contains(&format!("\r\n{start}")), "{start} in {csv}");
        }
    }

    #[test]
    fn unreadable_rows_can_be_hidden_and_viewed_again() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("good.txt"), "needle").unwrap();
        std::fs::write(dir.path().join("bad.docx"), "not a document").unwrap();
        let mut app = app(dir.path());
        app.typed.text = "needle".into();
        app.start();
        wait(&mut app, |app| !app.running());
        assert_eq!((app.order.len(), app.unreadable), (2, 1));

        let bad = app.rows.iter().position(|r| r.found.error.is_some());
        app.selection = app.order.iter().copied().collect();
        app.hide_unreadable = true;
        app.refilter();
        assert_eq!(app.order.len(), 1);
        assert!(!app.order.contains(&bad.unwrap()));
        assert!(!app.selection.contains(&bad.unwrap()), "could be acted on");

        app.hide_unreadable = false;
        app.refilter();
        assert_eq!(app.order.len(), 2);

        app.hide_unreadable = true;
        app.start();
        assert!(!app.hide_unreadable, "a new search shows everything");
    }

    #[test]
    fn stop_does_not_wait_for_a_stuck_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        // A search whose threads never report back.
        let (tx, results) = std::sync::mpsc::sync_channel(1);
        let handle = Handle {
            results,
            shared: Arc::default(),
        };
        app.run = Some(Run {
            handle,
            paused: false,
            since: Instant::now(),
            elapsed: Duration::ZERO,
            done: false,
        });
        assert!(app.running());
        app.stop();
        assert!(!app.running());
        app.start();
        wait(&mut app, |app| !app.running());
        assert!(app.run.is_some());
        drop(tx);
    }

    #[test]
    fn start_leaves_the_folders_to_another_thread() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        app.start();
        assert!(app.running() && app.run.is_none());
        app.stop();
        assert!(!app.running() && app.cancelled);
    }

    #[test]
    fn a_launch_path_is_looked_at_after_the_window_opens() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, "").unwrap();
        let mut app = App::open(None, Some(file.clone()));
        assert_eq!(app.settings.root, file.display().to_string());
        wait(&mut app, |app| app.launch.is_none());
        assert_eq!(app.settings.root, dir.path().display().to_string());
        assert_eq!(launch_folder(&dir.path().join("missing")), None);
    }

    #[test]
    fn a_folder_that_fails_says_why() {
        let dead = std::io::Error::from_raw_os_error(107);
        let message = folder_error(Path::new("/mnt/share"), &dead);
        assert!(message.contains("Transport endpoint"), "{message}");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), "").unwrap();
        let check = |name: &str| check_folder(&dir.path().join(name)).unwrap_err();
        assert!(check("f").starts_with("Not a folder"));
        assert!(check("missing").starts_with("No such folder"));
    }

    #[test]
    fn tab_goes_round_the_fields() {
        let ids = ["a", "b", "c"].map(egui::Id::unique);
        let [a, b, c] = ids;
        assert_eq!(next_field(&ids, Some(a), 1), Some(b));
        assert_eq!(next_field(&ids, Some(c), 1), Some(a));
        assert_eq!(next_field(&ids, Some(a), -1), Some(c));
        assert_eq!(next_field(&ids, None, 1), Some(a));
        assert_eq!(
            next_field(&ids, Some(egui::Id::unique("button")), -1),
            Some(c)
        );
        assert_eq!(next_field(&[], None, 1), None);
    }

    #[test]
    fn single_instance_terminals_are_told_the_folder() {
        let args = |program| folder_args(program, Path::new("/a b"));
        assert_eq!(
            args("/usr/bin/ptyxis"),
            ["--new-window", "--working-directory", "/a b"]
        );
        assert_eq!(args("kgx"), ["--working-directory", "/a b"]);
        assert_eq!(args("konsole"), ["--workdir", "/a b"]);
        assert!(args("xterm").is_empty());
    }

    #[test]
    fn terminal_is_read_from_the_general_section() {
        let text = "[KDE]\nTerminalApplication=no\n[General]\nTerminalApplication=kitty -1\n";
        assert_eq!(kde_terminal(text), Some("kitty -1"));
        assert_eq!(kde_terminal("[General]\nTerminalApplication=\n"), None);
    }

    #[test]
    fn locations_are_split_and_added_once() {
        let paths = |p: &[&str]| p.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(locations(" /a/x ;/b y; "), paths(&["/a/x", "/b y"]));
        assert_eq!(locations("  "), paths(&[]));
        let added = add_locations("/a;", &paths(&["/b", "/a", "/c"]));
        assert_eq!(added, "/a; /b; /c");
        assert_eq!(add_locations("", &paths(&["/b"])), "/b");
    }
}
