//! Turns what the user typed into a regular expression.

use regex::{Regex, RegexBuilder};

#[derive(Clone, Debug)]
pub struct Matcher(pub(crate) Regex);

impl Matcher {
    /// File name pattern. A plain string matches as a substring. If it has `*`
    /// or `?` it must match the whole name. With `is_regex` it is used as is.
    pub fn name(pattern: &str, ignore_case: bool, is_regex: bool) -> Result<Self, regex::Error> {
        let source = if is_regex {
            pattern.to_owned()
        } else if pattern.contains(['*', '?']) {
            let body = regex::escape(pattern)
                .replace(r"\*", ".*")
                .replace(r"\?", ".");
            format!("^{body}$")
        } else {
            regex::escape(pattern)
        };
        Self::build(&source, ignore_case)
    }

    /// Content pattern: a literal string unless `is_regex`. Applied line by line.
    pub fn content(pattern: &str, ignore_case: bool, is_regex: bool) -> Result<Self, regex::Error> {
        if is_regex {
            Self::build(pattern, ignore_case)
        } else {
            Self::build(&regex::escape(pattern), ignore_case)
        }
    }

    fn build(source: &str, ignore_case: bool) -> Result<Self, regex::Error> {
        RegexBuilder::new(source)
            .case_insensitive(ignore_case)
            .build()
            .map(Self)
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.0.is_match(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_is_substring_and_literal() {
        let m = Matcher::name("a.c", false, false).unwrap();
        assert!(m.is_match("xxa.cyy"));
        assert!(!m.is_match("abc"));
    }

    #[test]
    fn wildcards_match_whole_name() {
        let m = Matcher::name("*.rs", false, false).unwrap();
        assert!(m.is_match("main.rs"));
        assert!(!m.is_match("main.rs.bak"));
        let m = Matcher::name("a?c*", true, false).unwrap();
        assert!(m.is_match("ABCdef"));
        assert!(!m.is_match("xabc"));
    }

    #[test]
    fn case_flag() {
        assert!(
            !Matcher::content("Año", false, false)
                .unwrap()
                .is_match("AÑO")
        );
        assert!(
            Matcher::content("Año", true, false)
                .unwrap()
                .is_match("AÑO")
        );
    }

    #[test]
    fn invalid_regex_is_an_error() {
        assert!(Matcher::content("(", false, true).is_err());
        assert!(Matcher::content("(", false, false).is_ok());
    }
}
