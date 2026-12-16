//! Turns what the user typed into regular expressions joined by boolean logic.

use crate::lang::tr;
use regex::bytes::Regex as ByteRegex;
use regex::{Regex, RegexBuilder};
use regex_syntax::hir::literal::{ExtractKind, Extractor};
use regex_syntax::hir::{
    Class, ClassBytes, ClassBytesRange, ClassUnicode, ClassUnicodeRange, Hir, HirKind, Look,
};
use serde::{Deserialize, Serialize};

/// Longest boolean expression accepted, which also bounds parser recursion.
const MAX_TOKENS: usize = 256;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Syntax {
    /// Literal text. File names also understand `*` and `?`.
    #[default]
    Plain,
    Regex,
    /// `AND`, `OR`, `NOT`, parentheses and "quoted phrases".
    Boolean,
    /// Raw bytes written as `x1BFFDB`. Contents only.
    Hex,
}

#[derive(Clone, Debug, PartialEq)]
enum Expr {
    Term(usize),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

impl Expr {
    fn eval(&self, found: &dyn Fn(usize) -> bool) -> bool {
        match self {
            Expr::Term(i) => found(*i),
            Expr::Not(e) => !e.eval(found),
            Expr::And(a, b) => a.eval(found) && b.eval(found),
            Expr::Or(a, b) => a.eval(found) || b.eval(found),
        }
    }

    /// The value whatever the terms not found yet turn out to be, if that is
    /// already settled. Found terms stay found.
    fn settled(&self, found: &[bool]) -> Option<bool> {
        match self {
            Expr::Term(i) => found[*i].then_some(true),
            Expr::Not(e) => e.settled(found).map(|v| !v),
            Expr::And(a, b) => match (a.settled(found), b.settled(found)) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            },
            Expr::Or(a, b) => match (a.settled(found), b.settled(found)) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            },
        }
    }

    /// Marks the terms that are wanted, as opposed to excluded.
    fn mark_wanted(&self, negated: bool, wanted: &mut [bool]) {
        match self {
            Expr::Term(i) => wanted[*i] |= !negated,
            Expr::Not(e) => e.mark_wanted(!negated, wanted),
            Expr::And(a, b) | Expr::Or(a, b) => {
                a.mark_wanted(negated, wanted);
                b.mark_wanted(negated, wanted);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Matcher {
    pub(crate) terms: Vec<Regex>,
    /// Set for a byte search, which then ignores `terms`, with its length.
    pub(crate) bytes: Option<(ByteRegex, usize)>,
    /// Every term is plain text, so none can match across a line break.
    pub(crate) literal: bool,
    /// Finds wherever a term could be stored in binary data. `None` when that
    /// cannot be told from the bytes, so that everything has to be decoded.
    pub(crate) raw: Option<ByteRegex>,
    /// Finds the next line worth decoding.
    pub(crate) lines: Option<ByteRegex>,
    /// As `lines`, for a regular expression. Only for text that is valid UTF-8.
    pub(crate) block: Option<ByteRegex>,
    /// Finds plain text that every match of `block` ends with, where there is
    /// such a thing. Much quicker to look for than the expression itself.
    pub(crate) suffix: Option<ByteRegex>,
    /// Set when a very long line can be searched in pieces without changing
    /// what is found, to how much of one piece is searched again with the
    /// next. Otherwise the line has to be searched whole.
    pub(crate) overlap: Option<usize>,
    boolean: bool,
    /// Per term: whether its matches should be counted and highlighted.
    pub(crate) wanted: Vec<bool>,
    expr: Expr,
}

impl Matcher {
    /// File name pattern. A plain string matches as a substring; with `*` or `?`
    /// it must match the whole name. The same applies to each boolean term.
    pub fn name(pattern: &str, ignore_case: bool, syntax: Syntax) -> Result<Self, String> {
        Self::new(pattern, ignore_case, syntax, |term| {
            if term.contains(['*', '?']) {
                let body = regex::escape(term).replace(r"\*", ".*").replace(r"\?", ".");
                // A file name may hold a line break.
                format!("(?s)^{body}$")
            } else {
                regex::escape(term)
            }
        })
    }

    /// Content pattern. Terms are found line by line; a boolean expression is
    /// judged over the whole file.
    pub fn content(pattern: &str, ignore_case: bool, syntax: Syntax) -> Result<Self, String> {
        if syntax == Syntax::Hex {
            return Self::hex(pattern);
        }
        let mut matcher = Self::new(pattern, ignore_case, syntax, regex::escape)?;
        matcher.overlap = match syntax {
            Syntax::Regex => overlap_for(pattern, ignore_case),
            Syntax::Boolean => boolean_terms(pattern)?
                .iter()
                .map(|term| overlap_for(&regex::escape(term), ignore_case))
                .try_fold(0, |longest, overlap| Some(longest.max(overlap?))),
            _ => overlap_for(&regex::escape(pattern), ignore_case),
        };
        matcher.lines = match syntax {
            Syntax::Plain => line_filter(&[pattern.to_owned()], ignore_case),
            Syntax::Boolean => line_filter(&boolean_terms(pattern)?, ignore_case),
            _ => None,
        };
        if syntax == Syntax::Regex {
            matcher.block = block_filter(pattern, ignore_case);
            if matcher.block.is_some() {
                matcher.suffix = suffix_filter(pattern, ignore_case);
            }
        }
        matcher.raw = match syntax {
            Syntax::Plain => raw_filter(&[pattern.to_owned()], ignore_case),
            Syntax::Boolean => raw_filter(&boolean_terms(pattern)?, ignore_case),
            Syntax::Regex => raw_regex_filter(pattern, ignore_case),
            Syntax::Hex => None,
        };
        Ok(matcher)
    }

    /// As [`Matcher::content`], for matches that are whole words: with no
    /// letter, digit or underscore right before or right after. A byte search
    /// has no words and stays as it is.
    pub fn whole_words(pattern: &str, ignore_case: bool, syntax: Syntax) -> Result<Self, String> {
        let mut matcher = Self::content(pattern, ignore_case, syntax)?;
        // The filters that skip text are left alone: whatever holds a whole
        // word also holds the text they look for.
        for term in &mut matcher.terms {
            let source = format!(r"\b{{start-half}}(?:{})\b{{end-half}}", term.as_str());
            *term = RegexBuilder::new(&source)
                .case_insensitive(ignore_case)
                .build()
                .map_err(|e| e.to_string())?;
        }
        // A cut in a long line would pass for the edge of a word.
        matcher.overlap = None;
        Ok(matcher)
    }

    fn hex(pattern: &str) -> Result<Self, String> {
        let help = || tr("ERR_HEX");
        let digits = pattern.strip_prefix(['x', 'X']).ok_or_else(help)?;
        let valid = !digits.is_empty()
            && digits.len().is_multiple_of(2)
            && digits.bytes().all(|b| b.is_ascii_hexdigit());
        if !valid {
            return Err(help());
        }
        let mut source = String::from("(?-u)");
        for pair in digits.as_bytes().chunks(2) {
            source.push_str("\\x");
            source.extend(pair.iter().map(|&b| char::from(b)));
        }
        let regex = ByteRegex::new(&source).map_err(|e| e.to_string())?;
        Ok(Self {
            terms: Vec::new(),
            bytes: Some((regex, digits.len() / 2)),
            literal: false,
            raw: None,
            lines: None,
            block: None,
            suffix: None,
            overlap: None,
            boolean: false,
            wanted: Vec::new(),
            expr: Expr::Term(0),
        })
    }

    fn new(
        pattern: &str,
        ignore_case: bool,
        syntax: Syntax,
        literal: impl Fn(&str) -> String,
    ) -> Result<Self, String> {
        let (sources, expr) = match syntax {
            Syntax::Regex => (vec![pattern.to_owned()], Expr::Term(0)),
            Syntax::Plain => (vec![literal(pattern)], Expr::Term(0)),
            Syntax::Hex => return Err(tr("ERR_HEX_NAMES")),
            Syntax::Boolean => {
                let mut parser = Parser {
                    tokens: lex(pattern)?,
                    at: 0,
                    terms: Vec::new(),
                };
                let expr = parser.or()?;
                if parser.at < parser.tokens.len() {
                    return Err(tr("ERR_UNEXPECTED_PAREN"));
                }
                (parser.terms.iter().map(|t| literal(t)).collect(), expr)
            }
        };
        let terms = sources
            .iter()
            .map(|source| {
                RegexBuilder::new(source)
                    .case_insensitive(ignore_case)
                    .build()
                    .map_err(|e| e.to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut wanted = vec![false; terms.len()];
        expr.mark_wanted(false, &mut wanted);
        Ok(Self {
            terms,
            bytes: None,
            literal: syntax != Syntax::Regex,
            raw: None,
            lines: None,
            block: None,
            suffix: None,
            overlap: None,
            boolean: syntax == Syntax::Boolean,
            wanted,
            expr,
        })
    }

    /// Where the next line worth trying starts in `block`, which holds whole
    /// lines of valid UTF-8. `filter` is `self.block`.
    pub(crate) fn next_line(&self, filter: &ByteRegex, block: &[u8]) -> Option<usize> {
        let start_of = |at: usize| memchr::memrchr(b'\n', &block[..at]).map_or(0, |i| i + 1);
        let Some(suffix) = &self.suffix else {
            return filter.find(block).map(|m| start_of(m.start()));
        };
        let mut from = 0;
        while let Some(m) = suffix.find_at(block, from) {
            let start = start_of(m.start());
            let end =
                memchr::memchr(b'\n', &block[m.end()..]).map_or(block.len(), |i| m.end() + i + 1);
            if filter.is_match(&block[start..end]) {
                return Some(start);
            }
            from = end;
        }
        None
    }

    /// Whether a scan of a large file in pieces may end at the first match. A
    /// boolean search needs the rest of the file, as the pieces before the one
    /// that settles it may hold some of its terms.
    pub(crate) fn stops_early(&self) -> bool {
        !self.boolean
    }

    /// Whether the file matches, if the rest of it cannot change that.
    pub(crate) fn settled(&self, found: &[bool]) -> Option<bool> {
        self.expr.settled(found)
    }

    /// Whether this searches for raw bytes.
    pub(crate) fn is_bytes(&self) -> bool {
        self.bytes.is_some()
    }

    /// Whether the expression holds, given which terms were found.
    pub(crate) fn satisfied(&self, found: &[bool]) -> bool {
        self.expr.eval(&|i| found[i])
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.expr.eval(&|i| self.terms[i].is_match(text))
    }
}

fn boolean_terms(pattern: &str) -> Result<Vec<String>, String> {
    let mut parser = Parser {
        tokens: lex(pattern)?,
        at: 0,
        terms: Vec::new(),
    };
    parser.or()?;
    Ok(parser.terms)
}

/// The longest a match of `pattern` can be, plus room for moving a cut to a
/// character boundary. `None` if matches have no longest length, or if the
/// expression looks at what is around them, as `^`, `$` and `\b` do: a cut
/// would pass for the start or the end of the line.
fn overlap_for(pattern: &str, ignore_case: bool) -> Option<usize> {
    let hir = regex_syntax::ParserBuilder::new()
        .case_insensitive(ignore_case)
        .build()
        .parse(pattern)
        .ok()?;
    let properties = hir.properties();
    if !properties.look_set().is_empty() {
        return None;
    }
    let overlap = properties.maximum_len()? + 12;
    (overlap <= 512 << 10).then_some(overlap)
}

/// One expression that finds any of the terms in text that has not been
/// decoded, wherever a line holding it could match: in UTF-8, and in the
/// Windows-1252 that lines which are not UTF-8 are read as. `None` only if the
/// expression cannot be built.
fn line_filter(terms: &[String], ignore_case: bool) -> Option<ByteRegex> {
    let mut forms = Vec::new();
    for term in terms {
        // ASCII reads the same in both, and this also finds the UTF-8 of the
        // characters that ignoring case adds.
        let fold = if ignore_case { "i" } else { "-i" };
        forms.push(format!("(?{fold}:{})", regex::escape(term)));
        if !term.is_ascii()
            && let Some(latin) = windows_1252_form(term, ignore_case)
        {
            forms.push(latin);
        }
    }
    ByteRegex::new(&forms.join("|")).ok()
}

/// The bytes `term` can be in Windows-1252, each character in any case that
/// encoding has when `ignore_case`. `None` when some character is not in it.
fn windows_1252_form(term: &str, ignore_case: bool) -> Option<String> {
    let mut form = String::from("(?-u:");
    for c in term.chars() {
        let mut class = ClassUnicode::new([ClassUnicodeRange::new(c, c)]);
        if ignore_case {
            class.case_fold_simple();
        }
        let mut bytes = Vec::new();
        for range in class.iter() {
            for v in range.start()..=range.end() {
                let mut utf8 = [0; 4];
                let text: &str = v.encode_utf8(&mut utf8);
                let (encoded, _, unmappable) = encoding_rs::WINDOWS_1252.encode(text);
                if !unmappable && encoded.len() == 1 {
                    bytes.push(encoded[0]);
                }
            }
        }
        if bytes.is_empty() {
            return None;
        }
        form.push('[');
        for b in bytes {
            form.push_str(&format!("\\x{b:02X}"));
        }
        form.push(']');
    }
    form.push(')');
    Some(form)
}

/// A regular expression that finds, in a block of whole UTF-8 lines, every line
/// `pattern` matches on its own. It may stop at lines that turn out not to match.
/// `None` when no such expression can be made, as with `\A` and `\z`.
fn block_filter(pattern: &str, ignore_case: bool) -> Option<ByteRegex> {
    let hir = regex_syntax::ParserBuilder::new()
        .case_insensitive(ignore_case)
        .multi_line(true)
        .build()
        .parse(pattern)
        .ok()?;
    let looks = hir.properties().look_set();
    if looks.contains(Look::Start) || looks.contains(Look::End) {
        return None;
    }
    ByteRegex::new(&within_a_line(hir).to_string()).ok()
}

/// Finds the ASCII strings one of which ends every match of `pattern`, if
/// there are a few of them and none is very short.
fn suffix_filter(pattern: &str, ignore_case: bool) -> Option<ByteRegex> {
    let hir = regex_syntax::ParserBuilder::new()
        .case_insensitive(ignore_case)
        .build()
        .parse(pattern)
        .ok()?;
    let mut extractor = Extractor::new();
    extractor.kind(ExtractKind::Suffix);
    let found = extractor.extract(&hir);
    let literals = found.literals()?;
    let usable = |l: &[u8]| l.len() >= 2 && l.is_ascii() && !l.contains(&b'\n');
    if literals.is_empty() || literals.len() > 32 || !literals.iter().all(|l| usable(l.as_bytes()))
    {
        return None;
    }
    let forms: Vec<String> = literals
        .iter()
        .map(|l| regex::escape(std::str::from_utf8(l.as_bytes()).unwrap_or_default()))
        .collect();
    ByteRegex::new(&forms.join("|")).ok()
}

/// ASCII strings one of which every match of `pattern` ends with (or else
/// starts with), when case is not ignored, if there are a few and none is
/// very short.
fn required_literals(pattern: &str) -> Option<Vec<String>> {
    let hir = regex_syntax::Parser::new().parse(pattern).ok()?;
    let usable = |l: &[u8]| l.len() >= 2 && l.is_ascii() && !l.contains(&b'\n');
    [ExtractKind::Suffix, ExtractKind::Prefix]
        .into_iter()
        .find_map(|kind| {
            let mut extractor = Extractor::new();
            extractor.kind(kind);
            let found = extractor.extract(&hir);
            let literals = found.literals()?;
            let ok = !literals.is_empty()
                && literals.len() <= 32
                && literals.iter().all(|l| usable(l.as_bytes()));
            ok.then(|| {
                literals
                    .iter()
                    .map(|l| String::from_utf8_lossy(l.as_bytes()).into_owned())
                    .collect()
            })
        })
}

/// As [`raw_filter`], for a regular expression: finds the plain text every
/// match must hold, as single bytes or UTF-16LE. Ignoring case maps each
/// character to characters, so a match ignoring case holds one of the strings
/// in some mix of cases.
fn raw_regex_filter(pattern: &str, ignore_case: bool) -> Option<ByteRegex> {
    let literals = required_literals(pattern)?;
    // `raw_filter` already writes both forms of plain ASCII text; Unicode
    // case folding is applied to the single byte form.
    raw_filter(&literals, ignore_case)
}

/// The same expression, unable to match across a newline.
fn within_a_line(hir: Hir) -> Hir {
    match hir.into_kind() {
        HirKind::Empty => Hir::empty(),
        HirKind::Literal(literal) if literal.0.contains(&b'\n') => Hir::fail(),
        HirKind::Literal(literal) => Hir::literal(literal.0),
        HirKind::Class(Class::Unicode(mut class)) => {
            class.difference(&ClassUnicode::new([ClassUnicodeRange::new('\n', '\n')]));
            Hir::class(Class::Unicode(class))
        }
        HirKind::Class(Class::Bytes(mut class)) => {
            class.difference(&ClassBytes::new([ClassBytesRange::new(b'\n', b'\n')]));
            Hir::class(Class::Bytes(class))
        }
        // A line's text ends before its `\r\n`.
        HirKind::Look(Look::EndLF) => Hir::look(Look::EndCRLF),
        HirKind::Look(look) => Hir::look(look),
        HirKind::Repetition(mut repetition) => {
            repetition.sub = Box::new(within_a_line(*repetition.sub));
            Hir::repetition(repetition)
        }
        HirKind::Capture(capture) => within_a_line(*capture.sub),
        HirKind::Concat(parts) => Hir::concat(parts.into_iter().map(within_a_line).collect()),
        HirKind::Alternation(parts) => {
            Hir::alternation(parts.into_iter().map(within_a_line).collect())
        }
    }
}

/// One expression for every way the terms can appear among the bytes of a
/// binary: UTF-8, Latin-1 and UTF-16LE.
fn raw_filter(terms: &[String], ignore_case: bool) -> Option<ByteRegex> {
    let fold = if ignore_case { "i" } else { "-i" };
    let bytes = |data: &[u8]| -> String { data.iter().map(|b| format!("\\x{b:02X}")).collect() };
    let mut forms = Vec::new();
    for term in terms {
        // Only ASCII folds case the same way in every encoding.
        if ignore_case && !term.is_ascii() {
            return None;
        }
        forms.push(format!("(?{fold}:{})", regex::escape(term)));
        if term.is_ascii() {
            let wide: String = term
                .chars()
                .map(|c| format!("{}\\x00", regex::escape(&c.to_string())))
                .collect();
            let flags = if ignore_case { "i-u" } else { "-iu" };
            forms.push(format!("(?{flags}:{wide})"));
        } else {
            let (latin, _, unmappable) = encoding_rs::WINDOWS_1252.encode(term);
            if !unmappable {
                forms.push(format!("(?-u:{})", bytes(&latin)));
            }
        }
    }
    ByteRegex::new(&forms.join("|")).ok()
}

#[derive(Debug, PartialEq)]
enum Token {
    Open,
    Close,
    And,
    Or,
    Not,
    Term(String),
}

fn lex(text: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let token = match c {
            c if c.is_whitespace() => continue,
            '(' => Token::Open,
            ')' => Token::Close,
            '"' => {
                let mut phrase = String::new();
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some(c) => phrase.push(c),
                        None => return Err(tr("ERR_MISSING_QUOTE")),
                    }
                }
                Token::Term(phrase)
            }
            c => {
                let mut word = String::from(c);
                while let Some(&c) = chars.peek() {
                    if c.is_whitespace() || matches!(c, '(' | ')' | '"') {
                        break;
                    }
                    word.push(c);
                    chars.next();
                }
                // Operators are upper case so that "and" can be searched for.
                match word.as_str() {
                    "AND" => Token::And,
                    "OR" => Token::Or,
                    "NOT" => Token::Not,
                    _ => Token::Term(word),
                }
            }
        };
        tokens.push(token);
        if tokens.len() > MAX_TOKENS {
            return Err(tr("ERR_TOO_LONG"));
        }
    }
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    terms: Vec<String>,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn take(&mut self, token: &Token) -> bool {
        let found = self.peek() == Some(token);
        self.at += usize::from(found);
        found
    }

    fn or(&mut self) -> Result<Expr, String> {
        let mut left = self.and()?;
        while self.take(&Token::Or) {
            left = Expr::Or(Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Expr, String> {
        let mut left = self.unary()?;
        loop {
            // Terms side by side mean AND.
            let explicit = self.take(&Token::And);
            let implicit = matches!(self.peek(), Some(Token::Term(_) | Token::Not | Token::Open));
            if !explicit && !implicit {
                return Ok(left);
            }
            left = Expr::And(Box::new(left), Box::new(self.unary()?));
        }
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if self.take(&Token::Not) {
            return Ok(Expr::Not(Box::new(self.unary()?)));
        }
        if self.take(&Token::Open) {
            let inner = self.or()?;
            return if self.take(&Token::Close) {
                Ok(inner)
            } else {
                Err(tr("ERR_MISSING_PAREN"))
            };
        }
        match self.tokens.get(self.at) {
            Some(Token::Term(term)) if !term.is_empty() => {
                self.terms.push(term.clone());
                self.at += 1;
                Ok(Expr::Term(self.terms.len() - 1))
            }
            _ => Err(tr("ERR_MISSING_WORD")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(pattern: &str) -> Matcher {
        Matcher::name(pattern, true, Syntax::Plain).unwrap()
    }

    fn boolean(pattern: &str) -> Matcher {
        Matcher::name(pattern, true, Syntax::Boolean).unwrap()
    }

    #[test]
    fn plain_is_substring_and_literal() {
        assert!(name("a.c").is_match("xxa.cyy"));
        assert!(!name("a.c").is_match("abc"));
    }

    #[test]
    fn wildcards_match_whole_name() {
        assert!(name("*.rs").is_match("main.rs"));
        assert!(!name("*.rs").is_match("main.rs.bak"));
        assert!(name("a?c*").is_match("ABCdef"));
        assert!(!name("a?c*").is_match("xabc"));
    }

    #[test]
    fn wildcards_match_names_with_line_breaks() {
        assert!(name("*").is_match("new\nline.txt"));
        assert!(name("*.txt").is_match("new\nline.txt"));
        assert!(name("new?line.*").is_match("new\nline.txt"));
        assert!(name("new*").is_match("new\r\nline"));
        assert!(!name("*.txt").is_match("a.txt\n.bak"));
        assert!(
            Matcher::name("*.txt AND new*", true, Syntax::Boolean)
                .unwrap()
                .is_match("new\nline.txt")
        );
    }

    #[test]
    fn case_flag() {
        let strict = Matcher::content("Año", false, Syntax::Plain).unwrap();
        assert!(!strict.is_match("AÑO"));
        let loose = Matcher::content("Año", true, Syntax::Plain).unwrap();
        assert!(loose.is_match("AÑO"));
    }

    #[test]
    fn boolean_precedence_and_grouping() {
        let m = boolean("a OR b AND NOT c");
        assert!(m.is_match("a c"));
        assert!(m.is_match("b"));
        assert!(!m.is_match("b c"));
        let m = boolean("(a OR b) c");
        assert!(m.is_match("ac"));
        assert!(!m.is_match("a"));
        assert!(boolean("\"and or\" NOT zzz").is_match("sand order"));
        assert!(boolean("and").is_match("sand"));
        assert!(boolean("*.rs OR *.toml").is_match("Cargo.toml"));
    }

    #[test]
    fn excluded_terms_are_not_highlighted() {
        assert_eq!(boolean("a NOT b").wanted, [true, false]);
        assert_eq!(boolean("NOT (a OR NOT b)").wanted, [false, true]);
    }

    #[test]
    fn invalid_input_is_an_error() {
        assert!(Matcher::content("(", false, Syntax::Regex).is_err());
        assert!(Matcher::content("(", false, Syntax::Plain).is_ok());
        for bad in ["", "a AND", "OR a", "(a", "a)", "\"open", "NOT", "\"\""] {
            assert!(
                Matcher::content(bad, false, Syntax::Boolean).is_err(),
                "{bad:?}"
            );
        }
        let deep = "(".repeat(100_000);
        assert!(Matcher::content(&deep, false, Syntax::Boolean).is_err());
    }
}
