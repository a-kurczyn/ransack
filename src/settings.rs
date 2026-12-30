//! What is remembered between sessions, stored as JSON.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use crate::matcher::Syntax;
use crate::ownership::PermissionMatch;

pub const MAX_HISTORY: usize = 100;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeChoice {
    /// KDE's colours when there is a scheme, else whatever the system prefers.
    #[default]
    Auto,
    Light,
    Dark,
}

/// A column of the result list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ListColumn {
    Name,
    Location,
    Size,
    Hits,
    Kind,
    Modified,
    Created,
    Accessed,
}

impl ListColumn {
    /// Every column, in the default order.
    pub const ALL: [Self; 8] = [
        Self::Name,
        Self::Location,
        Self::Size,
        Self::Hits,
        Self::Kind,
        Self::Modified,
        Self::Created,
        Self::Accessed,
    ];
}

/// Drops repeats and appends whatever a saved order lacks.
pub fn complete_columns(order: &mut Vec<ListColumn>) {
    let mut seen = Vec::new();
    for column in order.drain(..).chain(ListColumn::ALL) {
        if !seen.contains(&column) {
            seen.push(column);
        }
    }
    *order = seen;
}

/// Puts `dragged` where `target` is; the columns in between shift over.
pub fn move_column(order: &mut Vec<ListColumn>, dragged: ListColumn, target: ListColumn) {
    let position = |c| order.iter().position(|&o| o == c);
    if let (Some(from), Some(to)) = (position(dragged), position(target)) {
        let column = order.remove(from);
        order.insert(to, column);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DateFilter {
    pub after_on: bool,
    /// `None` shows as today.
    pub after: Option<Date>,
    pub before_on: bool,
    pub before: Option<Date>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub root: String,
    pub name_any_case: bool,
    pub text_any_case: bool,
    pub name_syntax: Syntax,
    pub text_syntax: Syntax,
    pub subfolders: bool,
    pub documents: bool,
    pub archives: bool,
    pub binaries: bool,
    /// Files that are neither documents nor archives are searched too.
    pub other_files: bool,
    /// Text is only found as whole words.
    pub whole_words: bool,
    /// Index into the size units.
    pub unit: usize,
    pub min: String,
    pub max: String,
    pub modified: DateFilter,
    pub created: DateFilter,
    pub accessed: DateFilter,
    /// User name or id; empty for any.
    pub owner: String,
    /// Group name or id; empty for any.
    pub group: String,
    /// Octal or `rwx` mode; empty for any.
    pub permissions: String,
    pub permission_match: PermissionMatch,
    pub advanced_open: bool,
    pub theme: ThemeChoice,
    /// Code of the language the app is shown in.
    pub language: String,
    /// Result list columns, left to right.
    pub columns: Vec<ListColumn>,
    /// Widths the columns were last drawn with.
    pub widths: BTreeMap<ListColumn, f32>,
    /// How many entries each history keeps.
    pub history_limit: usize,
    /// Largest file unpacked from an archive to be searched, in `unpack_unit`.
    pub unpack_limit: u64,
    /// Index into the units of the unpack limit.
    pub unpack_unit: usize,
    /// Recent file name searches, newest first.
    pub names: Vec<String>,
    /// Recent content searches, newest first.
    pub texts: Vec<String>,
    /// Recent folders, newest first.
    pub roots: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            root: String::new(),
            name_any_case: true,
            text_any_case: true,
            name_syntax: Syntax::Plain,
            text_syntax: Syntax::Plain,
            subfolders: true,
            documents: true,
            archives: false,
            binaries: false,
            other_files: true,
            whole_words: false,
            unit: 1,
            min: String::new(),
            max: String::new(),
            modified: DateFilter::default(),
            created: DateFilter::default(),
            accessed: DateFilter::default(),
            owner: String::new(),
            group: String::new(),
            permissions: String::new(),
            permission_match: PermissionMatch::default(),
            advanced_open: false,
            theme: ThemeChoice::Auto,
            language: "en".into(),
            columns: ListColumn::ALL.to_vec(),
            widths: BTreeMap::new(),
            history_limit: 10,
            unpack_limit: 4,
            unpack_unit: 2,
            names: Vec::new(),
            texts: Vec::new(),
            roots: Vec::new(),
        }
    }
}

/// Puts `value` at the front of a history, without duplicates.
pub fn remember(history: &mut Vec<String>, value: &str, limit: usize) {
    if !value.is_empty() {
        history.retain(|old| old != value);
        history.insert(0, value.to_owned());
    }
    history.truncate(limit);
}

impl Settings {
    /// `$XDG_CONFIG_HOME/ransack/settings.json`, or under `~/.config`.
    pub fn default_path() -> Option<PathBuf> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
        Some(config.join("ransack/settings.json"))
    }

    /// Defaults when the file is missing or unreadable.
    pub fn load(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        // Write aside and rename, so a crash cannot leave half a file.
        let temporary = path.with_extension(format!("tmp{}", std::process::id()));
        fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        fs::rename(temporary, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_move_and_stay_complete() {
        use ListColumn::*;
        let mut order = ListColumn::ALL.to_vec();
        move_column(&mut order, Accessed, Location);
        assert_eq!(&order[..4], [Name, Accessed, Location, Size]);
        move_column(&mut order, Name, Size);
        assert_eq!(&order[..4], [Accessed, Location, Size, Name]);
        let mut saved = vec![Hits, Name, Hits];
        complete_columns(&mut saved);
        assert_eq!(&saved[..3], [Hits, Name, Location]);
        assert_eq!(saved.len(), ListColumn::ALL.len());
    }

    #[test]
    fn history_is_newest_first_unique_and_limited() {
        let mut history = Vec::new();
        for value in ["a", "b", "a", "", "c"] {
            remember(&mut history, value, 2);
        }
        assert_eq!(history, ["c", "a"]);
        remember(&mut history, "", 0);
        assert!(history.is_empty());
    }

    #[test]
    fn round_trip_and_tolerance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/settings.json");
        assert_eq!(Settings::load(&path), Settings::default());
        let mut settings = Settings {
            archives: true,
            name_syntax: Syntax::Boolean,
            names: vec!["x".into()],
            texts: vec!["y".into()],
            ..Settings::default()
        };
        settings.created.after_on = true;
        settings.created.after = Some(jiff::civil::date(2026, 1, 2));
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), settings);
        fs::write(&path, br#"{"archives":true,"unknown":1}"#).unwrap();
        assert!(Settings::load(&path).archives);
        fs::write(&path, b"garbage").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
    }
}
