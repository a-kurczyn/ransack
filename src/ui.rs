use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Color32, Key, Panel, RichText, TextEdit, TextFormat, text::LayoutJob};
use egui_extras::{Column, DatePickerButton, TableBuilder};
use jiff::civil::Date;
use ransack::matcher::Matcher;
use ransack::search::{self, Found, Handle, MAX_RESULTS, Query};

const UNITS: [(&str, u64); 4] = [
    ("bytes", 1),
    ("KB", 1 << 10),
    ("MB", 1 << 20),
    ("GB", 1 << 30),
];
/// Results taken from the worker per frame, so the window stays responsive.
const PER_FRAME: usize = 4000;

#[derive(Default)]
struct Form {
    name: String,
    name_ignore_case: bool,
    name_regex: bool,
    text: String,
    text_ignore_case: bool,
    text_regex: bool,
    root: String,
    subfolders: bool,
    archives: bool,
    unit: usize,
    min: String,
    max: String,
    after_on: bool,
    after: Date,
    before_on: bool,
    before: Date,
}

impl Form {
    fn query(&self) -> Result<Query, String> {
        let root = expand_home(self.root.trim());
        if !root.is_dir() {
            return Err(format!("Not a folder: {}", root.display()));
        }
        if let Err(e) = std::fs::read_dir(&root) {
            return Err(format!("Cannot read {}: {e}", root.display()));
        }
        let name = (!self.name.is_empty())
            .then(|| Matcher::name(&self.name, self.name_ignore_case, self.name_regex))
            .transpose()
            .map_err(|e| format!("File name: {e}"))?;
        let content = (!self.text.is_empty())
            .then(|| Matcher::content(&self.text, self.text_ignore_case, self.text_regex))
            .transpose()
            .map_err(|e| format!("Containing text: {e}"))?;
        let size = |field: &str, label: &str| -> Result<Option<u64>, String> {
            let field = field.trim();
            if field.is_empty() {
                return Ok(None);
            }
            match field.parse::<f64>() {
                Ok(n) if n >= 0.0 && n.is_finite() => {
                    Ok(Some((n * UNITS[self.unit].1 as f64) as u64))
                }
                _ => Err(format!("{label} size is not a number: {field}")),
            }
        };
        let (min_size, max_size) = (size(&self.min, "Minimum")?, size(&self.max, "Maximum")?);
        if min_size.zip(max_size).is_some_and(|(a, b)| a > b) {
            return Err("Minimum size is larger than maximum size".into());
        }
        if self.after_on && self.before_on && self.after > self.before {
            return Err("The \"After\" date is later than the \"Before\" date".into());
        }
        // Both chosen days are included.
        let modified_from = self.after_on.then(|| midnight(self.after)).flatten();
        let modified_until = self
            .before_on
            .then(|| self.before.tomorrow().ok().and_then(midnight))
            .flatten();
        Ok(Query {
            root,
            name,
            content,
            subfolders: self.subfolders,
            archives: self.archives,
            min_size,
            max_size,
            modified_from,
            modified_until,
        })
    }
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

/// Mount points backed by real storage or network shares.
fn mounts() -> Vec<String> {
    let table = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let mut out: Vec<String> = table
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            let (source, target, kind) = (fields.next()?, fields.next()?, fields.next()?);
            let real = (source.starts_with('/') && !source.starts_with("/dev/loop"))
                || source.contains(':')
                || source.starts_with("//")
                || matches!(kind, "fuseblk" | "zfs" | "virtiofs");
            // The kernel writes spaces in paths as \040.
            real.then(|| target.replace("\\040", " ").replace("\\011", "\t"))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

struct Row {
    found: Found,
    name: String,
    location: String,
    kind: String,
    modified: String,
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
        let kind = name
            .rsplit_once('.')
            .filter(|(stem, _)| !stem.is_empty())
            .map_or_else(String::new, |(_, ext)| ext.to_uppercase());
        let modified = found.modified.map_or_else(String::new, |t| {
            chrono::DateTime::<chrono::Local>::from(t)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        });
        Self {
            found,
            name,
            location,
            kind,
            modified,
        }
    }

    fn full_path(&self) -> String {
        match &self.found.member {
            None => self.found.path.display().to_string(),
            Some(m) => format!("{} > {m}", self.found.path.display()),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum SortBy {
    Name,
    Location,
    Size,
    Hits,
    Kind,
    Modified,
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
    CopyPath,
    CopyName,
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

pub struct App {
    form: Form,
    run: Option<Run>,
    rows: Vec<Row>,
    /// Display order: indexes into `rows`.
    order: Vec<usize>,
    sort: Option<(SortBy, bool)>,
    sort_dirty: bool,
    last_sort: Instant,
    selected: Option<usize>,
    found_bytes: u64,
    tab: Tab,
    message: Option<String>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, root: Option<PathBuf>) -> Self {
        cc.egui_ctx.set_theme(egui::Theme::Light);
        let today = jiff::ZonedDateTime::now().date();
        let root = root
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| "/".into());
        Self {
            form: Form {
                name_ignore_case: true,
                text_ignore_case: true,
                root: root.display().to_string(),
                subfolders: true,
                unit: 1,
                after: today,
                before: today,
                ..Form::default()
            },
            run: None,
            rows: Vec::new(),
            order: Vec::new(),
            sort: None,
            sort_dirty: false,
            last_sort: Instant::now(),
            selected: None,
            found_bytes: 0,
            tab: Tab::default(),
            message: None,
        }
    }

    fn running(&self) -> bool {
        self.run.as_ref().is_some_and(|r| !r.done)
    }

    fn start(&mut self) {
        match self.form.query() {
            Ok(query) => {
                self.rows.clear();
                self.order.clear();
                self.selected = None;
                self.found_bytes = 0;
                self.message = None;
                self.run = Some(Run {
                    handle: search::spawn(query),
                    paused: false,
                    since: Instant::now(),
                    elapsed: Duration::ZERO,
                    done: false,
                });
            }
            Err(e) => {
                self.message = Some(e);
                self.tab = Tab::Summary;
            }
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

    fn stop(&mut self) {
        if let Some(run) = &mut self.run {
            run.elapsed = run.elapsed();
            run.paused = false;
            run.since = Instant::now();
            run.handle.shared.stop();
        }
    }

    fn receive(&mut self, ctx: &egui::Context) {
        let Some(run) = &mut self.run else { return };
        if run.done {
            return;
        }
        // Read before draining, so nothing sent before the finish is missed.
        let finished = run.handle.shared.is_finished();
        let mut taken = 0;
        for found in run.handle.results.try_iter().take(PER_FRAME) {
            self.found_bytes += found.size;
            self.order.push(self.rows.len());
            self.rows.push(Row::new(found));
            self.sort_dirty = true;
            taken += 1;
        }
        if finished && taken < PER_FRAME {
            run.elapsed = run.elapsed();
            run.done = true;
        }
        if !run.done {
            ctx.request_repaint_after(Duration::from_millis(if taken > 0 { 16 } else { 100 }));
        }
    }

    fn resort(&mut self) {
        let Some((by, ascending)) = self.sort else {
            return;
        };
        // Re-sorting every frame is wasteful while results stream in.
        if !self.sort_dirty
            || (self.running() && self.last_sort.elapsed() < Duration::from_millis(500))
        {
            return;
        }
        let rows = &self.rows;
        self.order.sort_by(|&a, &b| {
            let (a, b) = (&rows[a], &rows[b]);
            let order = match by {
                SortBy::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortBy::Location => a.location.cmp(&b.location),
                SortBy::Size => a.found.size.cmp(&b.found.size),
                SortBy::Hits => a.found.hits.cmp(&b.found.hits),
                SortBy::Kind => a.kind.cmp(&b.kind),
                SortBy::Modified => a.found.modified.cmp(&b.found.modified),
            };
            if ascending { order } else { order.reverse() }
        });
        self.sort_dirty = false;
        self.last_sort = Instant::now();
    }

    fn form_panel(&mut self, ui: &mut egui::Ui) {
        let running = self.running();
        let paused = self.run.as_ref().is_some_and(|r| r.paused);
        let start = std::cell::Cell::new(false);
        let submit = |response: egui::Response, ui: &egui::Ui| {
            if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                start.set(true);
            }
        };
        let form = &mut self.form;
        let (mut pause, mut stop) = (false, false);

        ui.add_space(6.0);
        ui.horizontal_top(|ui| {
            let buttons = 90.0;
            let field = (ui.available_width() - buttons - 500.0).max(160.0);
            egui::Grid::new("form")
                .num_columns(3)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    ui.label("File name:");
                    let hint = "part of the name, or a pattern with * and ?";
                    submit(
                        ui.add_sized(
                            [field, 20.0],
                            TextEdit::singleline(&mut form.name).hint_text(hint),
                        ),
                        ui,
                    );
                    flags(ui, &mut form.name_ignore_case, &mut form.name_regex);
                    ui.end_row();

                    ui.label("Containing text:");
                    submit(
                        ui.add_sized([field, 20.0], TextEdit::singleline(&mut form.text)),
                        ui,
                    );
                    flags(ui, &mut form.text_ignore_case, &mut form.text_regex);
                    ui.end_row();

                    ui.label("Look in:");
                    submit(
                        ui.add_sized([field, 20.0], TextEdit::singleline(&mut form.root)),
                        ui,
                    );
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut form.subfolders, "Subfolders");
                        ui.checkbox(&mut form.archives, "Archives")
                            .on_hover_text("Also search inside zip, jar, tar and tar.gz files");
                        if ui.button("Browse...").clicked() {
                            let current = expand_home(form.root.trim());
                            // Blocks the window while the system dialog is open.
                            if let Some(dir) =
                                rfd::FileDialog::new().set_directory(current).pick_folder()
                            {
                                form.root = dir.display().to_string();
                            }
                        }
                        ui.menu_button("Mounts", |ui| {
                            for mount in mounts() {
                                if ui.button(&mount).clicked() {
                                    form.root = mount;
                                    ui.close();
                                }
                            }
                        });
                    });
                    ui.end_row();
                });

            ui.add_space(8.0);
            ui.vertical(|ui| {
                let size = egui::vec2(buttons - 8.0, 22.0);
                let button = |ui: &mut egui::Ui, enabled: bool, label: &str| {
                    ui.add_enabled(enabled, egui::Button::new(label).min_size(size))
                        .clicked()
                };
                if button(ui, !running, "Start") {
                    start.set(true);
                }
                pause = button(ui, running, if paused { "Resume" } else { "Pause" });
                stop = button(ui, running, "Stop");
            });
        });

        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("unit")
                .width(70.0)
                .selected_text(format!("Size ({})", UNITS[form.unit].0))
                .show_ui(ui, |ui| {
                    for (i, (label, _)) in UNITS.iter().enumerate() {
                        ui.selectable_value(&mut form.unit, i, *label);
                    }
                });
            ui.label("min");
            submit(
                ui.add(TextEdit::singleline(&mut form.min).desired_width(90.0)),
                ui,
            );
            ui.label("max");
            submit(
                ui.add(TextEdit::singleline(&mut form.max).desired_width(90.0)),
                ui,
            );
            ui.add_space(12.0);
            ui.label("Modified:");
            ui.checkbox(&mut form.after_on, "After");
            ui.add_enabled(
                form.after_on,
                DatePickerButton::new(&mut form.after)
                    .id_salt("after")
                    .show_icon(false),
            );
            ui.checkbox(&mut form.before_on, "Before");
            ui.add_enabled(
                form.before_on,
                DatePickerButton::new(&mut form.before)
                    .id_salt("before")
                    .show_icon(false),
            );
        });
        ui.add_space(6.0);

        // Start stops any earlier run when its handle is dropped.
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
            ui.selectable_value(&mut self.tab, Tab::Summary, "Summary");
            ui.selectable_value(&mut self.tab, Tab::Hits, "Hits");
        });
        ui.separator();
        match self.tab {
            Tab::Summary => self.summary(ui),
            Tab::Hits => self.hits(ui),
        }
    }

    fn summary(&self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Search Statistics").strong().underline());
        ui.add_space(12.0);
        let (mut checked, mut checked_bytes, mut errors) = (0, 0, 0);
        let mut status = "Not started".to_owned();
        if let Some(run) = &self.run {
            let shared = &run.handle.shared;
            checked = shared.checked.load(Ordering::Relaxed);
            checked_bytes = shared.checked_bytes.load(Ordering::Relaxed);
            errors = shared.errors.load(Ordering::Relaxed);
            let state = if shared.truncated.load(Ordering::Relaxed) {
                "Stopped: result limit reached"
            } else if run.paused {
                "Paused"
            } else if !run.done {
                "Searching..."
            } else if shared.is_stopped() {
                "Stopped"
            } else {
                "Finished"
            };
            status = format!("{state} ({:.1} s)", run.elapsed().as_secs_f64());
        }
        egui::Grid::new("stats")
            .num_columns(2)
            .spacing([24.0, 8.0])
            .show(ui, |ui| {
                ui.label("Found:");
                ui.label(format!(
                    "{} items ({})",
                    self.rows.len(),
                    human_size(self.found_bytes)
                ));
                ui.end_row();
                ui.label("Checked:");
                ui.label(format!("{checked} items ({})", human_size(checked_bytes)));
                ui.end_row();
                ui.label("Status:");
                ui.label(status);
                ui.end_row();
            });
        if self.rows.len() as u64 >= MAX_RESULTS {
            ui.label(format!("Only the first {MAX_RESULTS} results are listed."));
        }
        if let Some(message) = &self.message {
            ui.add_space(12.0);
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
        if errors > 0 {
            ui.add_space(12.0);
            egui::CollapsingHeader::new(format!("{errors} items could not be read")).show(
                ui,
                |ui| {
                    egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                        if let Some(run) = &self.run {
                            for line in run.handle.shared.error_log.lock().unwrap().iter() {
                                ui.add(egui::Label::new(line).extend());
                            }
                        }
                    });
                },
            );
        }
    }

    fn hits(&self, ui: &mut egui::Ui) {
        let Some(row) = self.selected.and_then(|i| self.rows.get(i)) else {
            ui.label("Select a result to see its matching lines.");
            return;
        };
        ui.add(egui::Label::new(RichText::new(row.full_path()).strong()).wrap());
        if row.found.lines.is_empty() {
            ui.label("No text search was made.");
            return;
        }
        ui.label(format!(
            "{} hits, {} lines shown",
            row.found.hits,
            row.found.lines.len()
        ));
        ui.separator();
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        let plain = TextFormat::simple(font.clone(), ui.visuals().text_color());
        let marked = TextFormat {
            background: Color32::from_rgb(255, 226, 90),
            ..TextFormat::simple(font.clone(), Color32::BLACK)
        };
        let number = TextFormat::simple(font, ui.visuals().weak_text_color());
        let height = ui.text_style_height(&egui::TextStyle::Monospace);
        egui::ScrollArea::both().auto_shrink(false).show_rows(
            ui,
            height,
            row.found.lines.len(),
            |ui, range| {
                for line in &row.found.lines[range] {
                    let mut job = LayoutJob::default();
                    job.append(&format!("{:>6}  ", line.number), 0.0, number.clone());
                    let mut at = 0;
                    for &(start, end) in &line.ranges {
                        let parts = (line.text.get(at..start), line.text.get(start..end));
                        if let (Some(before), Some(hit)) = parts {
                            job.append(before, 0.0, plain.clone());
                            job.append(hit, 0.0, marked.clone());
                            at = end;
                        }
                    }
                    job.append(&line.text[at..], 0.0, plain.clone());
                    ui.add(egui::Label::new(job).extend());
                }
            },
        );
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        self.resort();
        let mut clicked = None;
        let mut action = None;
        let mut sort_clicked = None;

        // Keyboard: arrows move the selection, Enter opens it.
        let typing = ui.ctx().egui_wants_keyboard_input();
        let mut scroll_to = None;
        if !typing && !self.order.is_empty() {
            let current = self
                .selected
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
                self.selected = Some(self.order[next]);
                self.tab = Tab::Hits;
                scroll_to = Some(next);
            }
            if enter && current.is_some() {
                action = self.selected.map(|i| (i, Action::Open));
            }
        }

        {
            let mut table = TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .auto_shrink(false)
                .sense(egui::Sense::click())
                .column(Column::initial(180.0).at_least(80.0).clip(true))
                .column(Column::initial(260.0).at_least(80.0).clip(true))
                .column(Column::initial(80.0).at_least(50.0).clip(true))
                .column(Column::initial(50.0).at_least(40.0).clip(true))
                .column(Column::initial(60.0).at_least(40.0).clip(true))
                .column(Column::remainder().at_least(130.0).clip(true));
            if let Some(row) = scroll_to {
                table = table.scroll_to_row(row, None);
            }
            table
                .header(22.0, |mut header| {
                    for (title, by) in [
                        ("Name", SortBy::Name),
                        ("Location", SortBy::Location),
                        ("Size", SortBy::Size),
                        ("Hits", SortBy::Hits),
                        ("Type", SortBy::Kind),
                        ("Modified", SortBy::Modified),
                    ] {
                        header.col(|ui| {
                            let arrow = match self.sort {
                                Some((s, true)) if s == by => " ^",
                                Some((s, false)) if s == by => " v",
                                _ => "",
                            };
                            let title = RichText::new(format!("{title}{arrow}")).strong();
                            if ui.add(egui::Button::new(title).frame(false)).clicked() {
                                sort_clicked = Some(by);
                            }
                        });
                    }
                })
                .body(|body| {
                    body.rows(20.0, self.order.len(), |mut table_row| {
                        let index = self.order[table_row.index()];
                        let row = &self.rows[index];
                        table_row.set_selected(self.selected == Some(index));
                        let cell = |ui: &mut egui::Ui, text: &str| {
                            ui.add(egui::Label::new(text).selectable(false).truncate());
                        };
                        table_row.col(|ui| cell(ui, &row.name));
                        table_row.col(|ui| cell(ui, &row.location));
                        table_row.col(|ui| cell(ui, &human_size(row.found.size)));
                        table_row.col(|ui| {
                            if row.found.hits > 0 {
                                cell(ui, &row.found.hits.to_string())
                            }
                        });
                        table_row.col(|ui| cell(ui, &row.kind));
                        table_row.col(|ui| cell(ui, &row.modified));

                        let response = table_row.response();
                        if response.clicked() || response.secondary_clicked() {
                            clicked = Some(index);
                        }
                        if response.double_clicked() {
                            action = Some((index, Action::Open));
                        }
                        response.context_menu(|ui| {
                            for (label, a) in [
                                ("Open", Action::Open),
                                ("Open containing folder", Action::OpenFolder),
                                ("Copy full path", Action::CopyPath),
                                ("Copy file name", Action::CopyName),
                            ] {
                                if ui.button(label).clicked() {
                                    action = Some((index, a));
                                    ui.close();
                                }
                            }
                        });
                    });
                });
        }

        if let Some(by) = sort_clicked {
            let ascending = !matches!(self.sort, Some((s, true)) if s == by);
            self.sort = Some((by, ascending));
            self.sort_dirty = true;
            self.last_sort = Instant::now() - Duration::from_secs(1);
        }
        if let Some(index) = clicked {
            self.selected = Some(index);
            self.tab = Tab::Hits;
        }
        if let Some((index, action)) = action {
            self.act(ui.ctx(), index, action);
        }
    }

    fn act(&mut self, ctx: &egui::Context, index: usize, action: Action) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let path = &row.found.path;
        match action {
            Action::CopyPath => ctx.copy_text(row.full_path()),
            Action::CopyName => ctx.copy_text(row.name.clone()),
            // An archive member opens the archive itself.
            Action::Open => self.message = open(path).err(),
            Action::OpenFolder => {
                self.message = open(path.parent().unwrap_or(path)).err();
            }
        }
        if self.message.is_some() {
            self.tab = Tab::Summary;
        }
    }
}

/// Hands the path to the desktop's default application.
fn open(path: &Path) -> Result<(), String> {
    let mut child = Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map_err(|e| format!("Could not run xdg-open: {e}"))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

fn flags(ui: &mut egui::Ui, ignore_case: &mut bool, regex: &mut bool) {
    ui.horizontal(|ui| {
        // The button is lit when case matters.
        if ui
            .selectable_label(!*ignore_case, "Aa")
            .on_hover_text("Match case")
            .clicked()
        {
            *ignore_case = !*ignore_case;
        }
        ui.toggle_value(regex, ".*")
            .on_hover_text("Regular expression");
    });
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

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.receive(ui.ctx());
        Panel::top("form").show(ui, |ui| self.form_panel(ui));
        Panel::right("side")
            .resizable(true)
            .default_size(440.0)
            .show(ui, |ui| {
                self.side_panel(ui);
                ui.take_available_space();
            });
        egui::CentralPanel::default().show(ui, |ui| self.table(ui));
    }
}
