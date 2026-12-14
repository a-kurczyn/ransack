//! Line-by-line matching over a byte stream, with bounded memory.

use std::borrow::Cow;
use std::io::{self, BufRead, BufReader, Read};

use encoding_rs_io::DecodeReaderBytesBuilder;

use crate::matcher::Matcher;

/// Lines longer than this are matched in overlapping pieces.
const MAX_SEGMENT: usize = 1 << 20;
const OVERLAP: usize = 4096;
/// Matching lines kept per file for the preview; `hits` counts all matches.
const MAX_LINES: usize = 200;
const SNIPPET: usize = 300;
const SNIFF: usize = 8192;

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub number: u64,
    pub text: String,
    /// Byte ranges of the matches inside `text`.
    pub ranges: Vec<(usize, usize)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Matches {
    pub hits: u64,
    pub lines: Vec<Line>,
}

/// Returns `None` for binary data. `keep_going` is polled during long reads;
/// when it returns false the scan ends with what it has.
pub fn scan(
    mut reader: impl Read,
    matcher: &Matcher,
    keep_going: &dyn Fn() -> bool,
) -> io::Result<Option<Matches>> {
    let mut head = Vec::with_capacity(SNIFF);
    (&mut reader).take(SNIFF as u64).read_to_end(&mut head)?;

    let utf16 = head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]);
    if !utf16 && head.contains(&0) {
        return Ok(None);
    }
    let skip = if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };
    let stream = io::Cursor::new(&head[skip..]).chain(reader);

    if utf16 {
        let decoded = DecodeReaderBytesBuilder::new().build(stream);
        scan_lines(BufReader::new(decoded), matcher, keep_going).map(Some)
    } else {
        scan_lines(BufReader::new(stream), matcher, keep_going).map(Some)
    }
}

fn scan_lines(
    mut reader: impl BufRead,
    matcher: &Matcher,
    keep_going: &dyn Fn() -> bool,
) -> io::Result<Matches> {
    let mut found = Matches::default();
    let mut buf = Vec::new();
    let mut number = 1u64;
    let mut iterations = 0u32;
    loop {
        iterations = iterations.wrapping_add(1);
        if iterations.is_multiple_of(512) && !keep_going() {
            break;
        }
        let room = (MAX_SEGMENT - buf.len()) as u64;
        let read = (&mut reader).take(room).read_until(b'\n', &mut buf)?;
        if buf.is_empty() {
            break;
        }
        let complete = buf.ends_with(b"\n") || read == 0 || buf.len() < MAX_SEGMENT;
        if complete {
            let mut end = buf.len();
            while end > 0 && matches!(buf[end - 1], b'\n' | b'\r') {
                end -= 1;
            }
            match_piece(
                &decode(&buf[..end]),
                usize::MAX,
                number,
                matcher,
                &mut found,
            );
            buf.clear();
            number += 1;
        } else {
            // Keep the tail for the next round, starting on a UTF-8 boundary.
            let mut keep = buf.len() - OVERLAP;
            while keep < buf.len() && buf[keep] & 0xC0 == 0x80 {
                keep += 1;
            }
            let end = match std::str::from_utf8(&buf) {
                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                _ => buf.len(),
            };
            let text = decode(&buf[..end]);
            // Matches starting in the tail are counted on the next round. The
            // prefix must be measured with the same encoding as the whole piece.
            let limit = match text {
                Cow::Borrowed(_) => keep,
                Cow::Owned(_) => encoding_rs::WINDOWS_1252
                    .decode_without_bom_handling(&buf[..keep])
                    .0
                    .len(),
            };
            match_piece(&text, limit, number, matcher, &mut found);
            buf.drain(..keep);
            if !keep_going() {
                break;
            }
        }
    }
    Ok(found)
}

/// UTF-8 when valid, otherwise Windows-1252 (covers Latin-1 files).
fn decode(bytes: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Cow::Borrowed(s),
        Err(_) => {
            encoding_rs::WINDOWS_1252
                .decode_without_bom_handling(bytes)
                .0
        }
    }
}

fn match_piece(text: &str, limit: usize, number: u64, matcher: &Matcher, found: &mut Matches) {
    let mut ranges = Vec::new();
    for m in matcher.0.find_iter(text).take_while(|m| m.start() < limit) {
        found.hits += 1;
        if ranges.len() < 32 {
            ranges.push((m.start(), m.end()));
        }
    }
    if !ranges.is_empty()
        && found.lines.len() < MAX_LINES
        && found.lines.last().is_none_or(|l| l.number != number)
    {
        found.lines.push(snippet(text, &ranges, number));
    }
}

/// Cuts a window around the first match and re-bases the ranges onto it.
fn snippet(text: &str, ranges: &[(usize, usize)], number: u64) -> Line {
    let mut start = ranges[0].0.saturating_sub(SNIPPET / 4);
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + SNIPPET).min(text.len());
    while !text.is_char_boundary(end) {
        end += 1;
    }
    let ranges = ranges
        .iter()
        .filter(|&&(s, _)| s >= start && s < end)
        .map(|&(s, e)| (s - start, e.min(end) - start))
        .collect();
    Line {
        number,
        text: text[start..end].to_owned(),
        ranges,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(data: &[u8], pattern: &str) -> Option<Matches> {
        let m = Matcher::content(pattern, false, false).unwrap();
        scan(data, &m, &|| true).unwrap()
    }

    #[test]
    fn counts_hits_and_numbers_lines() {
        let found = run(b"foo\r\nbar foo foo\n\nfoo", "foo").unwrap();
        assert_eq!(found.hits, 4);
        let numbers: Vec<_> = found.lines.iter().map(|l| l.number).collect();
        assert_eq!(numbers, [1, 2, 4]);
        assert_eq!(found.lines[1].ranges, [(4, 7), (8, 11)]);
    }

    #[test]
    fn skips_binary() {
        assert!(run(b"foo\0foo", "foo").is_none());
    }

    #[test]
    fn reads_utf16_latin1_and_bom() {
        let mut utf16 = vec![0xFF, 0xFE];
        utf16.extend("hola año\n".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(run(&utf16, "año").unwrap().hits, 1);
        assert_eq!(run(b"a\xF1o", "año").unwrap().hits, 1);
        assert_eq!(
            run(b"\xEF\xBB\xBFfoo", "foo").unwrap().lines[0].ranges,
            [(0, 3)]
        );
    }

    #[test]
    fn huge_line_finds_each_match_once() {
        // Matches before, across and after the segment boundaries.
        for at in [
            10,
            MAX_SEGMENT - OVERLAP - 3,
            MAX_SEGMENT - 3,
            MAX_SEGMENT + 50,
            3 * MAX_SEGMENT,
        ] {
            let mut data = vec![b'x'; 4 * MAX_SEGMENT];
            data[at..at + 6].copy_from_slice(b"needle");
            data.extend_from_slice(b"\nneedle\n");
            let found = run(&data, "needle").unwrap();
            assert_eq!(found.hits, 2, "offset {at}");
            assert_eq!(found.lines[1].number, 2, "offset {at}");
        }
    }

    #[test]
    fn huge_multibyte_line() {
        let mut text = "ñ".repeat(MAX_SEGMENT);
        text.push_str("año");
        assert_eq!(run(text.as_bytes(), "año").unwrap().hits, 1);
    }

    #[test]
    fn huge_line_with_mixed_encodings() {
        // Valid UTF-8 up to the overlap, a Latin-1 byte inside it.
        let mut data = "ñ".repeat(MAX_SEGMENT / 2).into_bytes();
        data.truncate(MAX_SEGMENT);
        let at = MAX_SEGMENT - OVERLAP - 100;
        data[at..at + 6].copy_from_slice(b"needle");
        data[MAX_SEGMENT - 50] = 0xF1;
        data.extend_from_slice(&[b'x'; 100]);
        assert_eq!(run(&data, "needle").unwrap().hits, 1);
    }
}
