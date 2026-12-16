//! Translations. Every user-facing string is a `KEY=value` line in a language
//! file (`lang/<code>.lang`, built into the program). English is the base: a
//! key missing from a language shows in English. A file
//! `~/.config/ransack/lang/<code>.lang` changes lines of a built-in language,
//! or adds a new language. `%s` in a value is replaced by a runtime value.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, RwLock};

/// (code, file contents), in the order Settings lists them. English first.
const BUILT_IN: &[(&str, &str)] = &[
    ("en", include_str!("../lang/en.lang")),
    ("es", include_str!("../lang/es.lang")),
    ("fr", include_str!("../lang/fr.lang")),
    ("de", include_str!("../lang/de.lang")),
    ("it", include_str!("../lang/it.lang")),
    ("pt", include_str!("../lang/pt.lang")),
    ("ru", include_str!("../lang/ru.lang")),
    ("ja", include_str!("../lang/ja.lang")),
    ("zh", include_str!("../lang/zh.lang")),
    ("ko", include_str!("../lang/ko.lang")),
];

fn built_in(code: &str) -> Option<&'static str> {
    let found = BUILT_IN.iter().find(|(c, _)| *c == code);
    found.map(|(_, text)| *text)
}

/// A language file's display name: its `# name:` first line.
fn display_name(text: &str) -> Option<String> {
    let name = text.lines().next()?.strip_prefix("# name:")?.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

fn user_dir() -> Option<PathBuf> {
    let settings = crate::settings::Settings::default_path()?;
    Some(settings.parent()?.join("lang"))
}

/// The text of a user's file, if it is a regular file of at most 1 MiB. A FIFO
/// or a link to a device could block or fill memory.
fn read_small_file(path: &Path) -> Option<String> {
    const MAX: u64 = 1 << 20;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX {
        return None;
    }
    let mut text = String::new();
    let file = std::fs::File::open(path).ok()?;
    file.take(MAX).read_to_string(&mut text).ok()?;
    Some(text)
}

/// Parses `KEY=value` lines, skipping blank lines and `#` comments. `\n` in a
/// value is a new line.
fn parse(text: &str) -> HashMap<String, String> {
    let lines = text.lines().filter(|l| !l.trim_start().starts_with('#'));
    lines
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_owned(), value.replace("\\n", "\n")))
        .collect()
}

struct Lang {
    code: String,
    map: HashMap<String, String>,
    /// Keys given by the language itself, not filled in from English.
    own: HashSet<String>,
}

impl Lang {
    /// English, then the built-in file for `code`, then `user`.
    fn new(code: &str, user: Option<&str>) -> Self {
        let mut map = parse(built_in("en").unwrap_or_default());
        let mut own = HashSet::new();
        let translated = built_in(code).filter(|_| code != "en");
        for lines in translated.into_iter().chain(user).map(parse) {
            own.extend(lines.keys().cloned());
            map.extend(lines);
        }
        Self {
            code: code.to_owned(),
            map,
            own,
        }
    }

    fn fill(&self, key: &str, args: &[&str]) -> String {
        let text = self.map.get(key).map_or(key, String::as_str);
        let mut args = args.iter();
        let mut parts = text.split("%s");
        let mut out = parts.next().unwrap_or_default().to_owned();
        for part in parts {
            out.push_str(args.next().copied().unwrap_or("%s"));
            out.push_str(part);
        }
        out
    }

    /// `fill`, in the form the language uses for `n` things, if it has one.
    fn count(&self, key: &str, n: u64, args: &[&str]) -> String {
        // Only a form from the same language: never an English "1 file" inside
        // another one.
        let same_source = |k: &str| self.own.contains(k) == self.own.contains(key);
        match plural_form(&self.code, n).map(|f| format!("{key}_{f}")) {
            Some(k) if self.map.contains_key(&k) && same_source(&k) => self.fill(&k, args),
            _ => self.fill(key, args),
        }
    }
}

fn plural_form(code: &str, n: u64) -> Option<&'static str> {
    match code {
        "ja" | "zh" | "ko" => None,
        "fr" => (n <= 1).then_some("ONE"),
        "ru" => match (n % 10, n % 100) {
            (_, 11..=14) => None,
            (1, _) => Some("ONE"),
            (2..=4, _) => Some("FEW"),
            _ => None,
        },
        _ => (n == 1).then_some("ONE"),
    }
}

/// Built-in English until the app sets the user's language, so that tests never
/// read the user's files.
static LANG: LazyLock<RwLock<Lang>> = LazyLock::new(|| RwLock::new(Lang::new("en", None)));

/// The translated string for `key`.
pub fn tr(key: &str) -> String {
    trf(key, &[])
}

/// The translated string for `key`, with each `%s` replaced by the next of `args`.
pub fn trf(key: &str, args: &[&str]) -> String {
    LANG.read().unwrap().fill(key, args)
}

/// Like [`trf`], for a phrase about `n` things.
pub fn trn(key: &str, n: u64, args: &[&str]) -> String {
    LANG.read().unwrap().count(key, n, args)
}

pub fn current() -> String {
    LANG.read().unwrap().code.clone()
}

/// Makes `code` the language of everything shown from now on.
pub fn set(code: &str) {
    let user = user_dir().and_then(|d| read_small_file(&d.join(format!("{code}.lang"))));
    *LANG.write().unwrap() = Lang::new(code, user.as_deref());
}

/// (code, display name) of the built-in languages, then of the user's own.
pub fn available() -> Vec<(String, String)> {
    let mut out: Vec<_> = BUILT_IN
        .iter()
        .map(|(code, text)| (code.to_string(), display_name(text).unwrap_or_default()))
        .collect();
    let files = user_dir().and_then(|d| std::fs::read_dir(d).ok());
    for path in files.into_iter().flatten().flatten().map(|e| e.path()) {
        let Some(code) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if path.extension().is_none_or(|e| e != "lang") || built_in(code).is_some() {
            continue;
        }
        if let Some(text) = read_small_file(&path) {
            out.push((code.to_owned(), display_name(&text).unwrap_or(code.into())));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_languages_match_english() {
        let en = parse(built_in("en").unwrap());
        let form = |k: &str| k.ends_with("_ONE") || k.ends_with("_FEW");
        for (code, text) in BUILT_IN {
            assert!(display_name(text).is_some(), "{code}: no name");
            let map = parse(text);
            for key in en.keys().filter(|k| !form(k)) {
                assert!(map.contains_key(key), "{code}: {key} is missing");
            }
            for (key, value) in &map {
                let base = key.trim_end_matches("_ONE").trim_end_matches("_FEW");
                let english = en.get(base);
                let english = english.unwrap_or_else(|| panic!("{code}: {key} is unknown"));
                assert_eq!(
                    value.matches("%s").count(),
                    english.matches("%s").count(),
                    "{code}: {key}"
                );
                assert!(!value.trim().is_empty(), "{code}: {key} is empty");
            }
        }
    }

    /// No screen ever shows a bare key.
    #[test]
    fn every_key_in_the_code_is_in_english() {
        let en = parse(built_in("en").unwrap());
        let call = regex::Regex::new(r#"\btr[fn]?\(\s*"([^"]+)""#).unwrap();
        let listed = regex::Regex::new(r#""([A-Z]+_[A-Z0-9_]+)""#).unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut used = 0;
        for file in ["ui.rs", "about.rs", "update.rs", "search.rs", "content.rs"]
            .into_iter()
            .chain(["extract.rs", "matcher.rs", "ownership.rs"])
        {
            let text = std::fs::read_to_string(src.join(file)).unwrap();
            let code = text.split("#[cfg(test)]\nmod tests").next().unwrap();
            for found in call.captures_iter(code) {
                assert!(en.contains_key(&found[1]), "{file}: {}", &found[1]);
                used += 1;
            }
            // Keys kept in tables and translated later.
            if file == "about.rs" {
                let keys = listed.captures_iter(code);
                for found in keys.filter(|k| !k[1].starts_with("CARGO_")) {
                    assert!(en.contains_key(&found[1]), "{file}: {}", &found[1]);
                }
            }
        }
        assert!(used > 120, "only {used} keys found");
    }

    #[test]
    fn a_missing_line_shows_in_english() {
        let lang = Lang::new("xx", Some("# name: Test\nSTART=Go"));
        assert_eq!(lang.fill("START", &[]), "Go");
        assert_eq!(lang.fill("STOP", &[]), "Stop");
    }

    #[test]
    fn placeholders_are_filled_in_order() {
        let lang = Lang::new("xx", Some("A=%s of %s"));
        assert_eq!(lang.fill("A", &["2", "%s"]), "2 of %s");
    }

    #[test]
    fn plural_forms() {
        let russian = |n| plural_form("ru", n);
        for (n, form) in [(1, Some("ONE")), (3, Some("FEW")), (5, None), (11, None)] {
            assert_eq!(russian(n), form, "{n}");
        }
        assert_eq!(russian(21), Some("ONE"));
        assert_eq!(russian(112), None);
        let en = Lang::new("en", None);
        assert_eq!(en.count("ITEMS", 1, &["1"]), "1 item");
        assert_eq!(en.count("ITEMS", 0, &["0"]), "0 items");
        // A language without its own form for 1 keeps its own phrase.
        let other = Lang::new("xx", Some("ITEMS=%s things"));
        assert_eq!(other.count("ITEMS", 1, &["1"]), "1 things");
    }

    #[test]
    fn only_small_regular_files_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let device = dir.path().join("zero.lang");
        std::os::unix::fs::symlink("/dev/zero", &device).unwrap();
        assert!(read_small_file(&device).is_none());
        let big = dir.path().join("big.lang");
        std::fs::write(&big, vec![b'#'; (1 << 20) + 1]).unwrap();
        assert!(read_small_file(&big).is_none());
    }
}
