//! Line-by-line matching over a byte stream, with bounded memory.

use std::borrow::Cow;
use std::cell::Cell;
use std::io::{self, BufRead, BufReader, Read};

use encoding_rs_io::DecodeReaderBytesBuilder;
use memchr::{memchr_iter, memrchr};

use crate::matcher::Matcher;

pub mod split;

/// Lines longer than this are matched in pieces, which overlap by as much as
/// [`Matcher::overlap`] says.
const MAX_SEGMENT: usize = 1 << 20;
/// The longest line that is read whole, for searches that cannot take it in
/// pieces. A file with a longer one is reported as not searched.
const MAX_LINE: usize = if cfg!(test) { 8 << 20 } else { 1 << 30 };

/// How long a line may get before it is cut, or given up on.
fn longest(matcher: &Matcher) -> usize {
    match matcher.overlap {
        Some(_) => MAX_SEGMENT,
        None => MAX_LINE,
    }
}

fn too_long() -> io::Error {
    io::Error::other("a line is too long to search with this expression")
}
/// Matching lines kept per file for the preview; `hits` counts all matches.
const MAX_LINES: usize = 200;
const SNIPPET: usize = 300;
const SNIFF: usize = 8192;

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Line number, or the byte offset when `at_offset` is set.
    pub number: u64,
    pub at_offset: bool,
    pub text: String,
    /// Byte ranges of the matches inside `text`.
    pub ranges: Vec<(usize, usize)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Matches {
    pub hits: u64,
    pub lines: Vec<Line>,
    /// Set when the scan stopped as soon as the file was known to match, so
    /// the hits and lines are not complete.
    pub partial: Option<Resume>,
}

/// Where to take up a scan that stopped early. Nothing before it matches.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Resume {
    /// Bytes into the file.
    pub offset: u64,
    /// Number of the line starting there, or zero at the start.
    pub line: u64,
}

/// Returns `None` for binary data or when the matcher is not satisfied. `keep_going` is polled during long reads;
/// when it returns false the scan ends with what it has.
pub fn scan(
    reader: impl Read,
    matcher: &Matcher,
    keep_going: &dyn Fn() -> bool,
) -> io::Result<Option<Matches>> {
    scan_with(reader, matcher, false, false, keep_going)
}

/// Goes on from where a scan of a text file stopped. The reader must be at
/// `from.offset`.
pub fn scan_rest(
    reader: impl Read,
    matcher: &Matcher,
    from: Resume,
    keep_going: &dyn Fn() -> bool,
) -> io::Result<Option<Matches>> {
    let reader = BufReader::with_capacity(CHUNK, reader);
    scan_lines(reader, matcher, false, from, keep_going)
}

/// As [`scan`], but with `binaries` the text inside binary data is searched too,
/// and with `first` the scan may end as soon as the file is known to match.
pub fn scan_with(
    mut reader: impl Read,
    matcher: &Matcher,
    binaries: bool,
    first: bool,
    keep_going: &dyn Fn() -> bool,
) -> io::Result<Option<Matches>> {
    if let Some((regex, length)) = &matcher.bytes {
        return scan_bytes(reader, regex, *length, keep_going);
    }
    let mut buffer = FileBuffer::new();
    buffer.read_at_least(&mut reader, SNIFF)?;
    let head = &buffer.data[..buffer.end.min(SNIFF)];

    let utf16 = head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]);
    if !utf16 && head.contains(&0) {
        return if binaries {
            scan_strings(buffer.data[..buffer.end].chain(reader), matcher, keep_going)
        } else {
            Ok(None)
        };
    }
    let skip = if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };
    if utf16 {
        let stream = buffer.data[..buffer.end].chain(reader);
        let decoded = DecodeReaderBytesBuilder::new().build(stream);
        // Offsets in the decoded text are not offsets in the file.
        let reader = BufReader::with_capacity(CHUNK, decoded);
        scan_lines(reader, matcher, false, Resume::default(), keep_going)
    } else {
        let from = Resume {
            offset: skip as u64,
            line: 1,
        };
        buffer.pos = skip;
        let reader = Buffered {
            inner: reader,
            buffer,
        };
        scan_lines(reader, matcher, first, from, keep_going)
    }
}

thread_local! {
    static SPARE: Cell<Option<Box<[u8]>>> = const { Cell::new(None) };
}

/// The memory a file is read into. Each thread keeps one and uses it for every
/// file: allocating and copying per file shows up in trees of small files.
struct FileBuffer {
    data: Box<[u8]>,
    /// The bytes read and not yet consumed are `data[pos..end]`.
    pos: usize,
    end: usize,
}

impl FileBuffer {
    fn new() -> Self {
        let data = SPARE
            .take()
            .unwrap_or_else(|| vec![0; CHUNK].into_boxed_slice());
        Self {
            data,
            pos: 0,
            end: 0,
        }
    }

    /// Reads until `wanted` bytes are held or the data ends.
    fn read_at_least(&mut self, reader: &mut impl Read, wanted: usize) -> io::Result<()> {
        while self.end < wanted {
            match reader.read(&mut self.data[self.end..]) {
                Ok(0) => break,
                Ok(n) => self.end += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

impl Drop for FileBuffer {
    fn drop(&mut self) {
        SPARE.set(Some(std::mem::take(&mut self.data)));
    }
}

/// A `BufReader` over a [`FileBuffer`], which may already hold the start of
/// the data.
struct Buffered<R> {
    inner: R,
    buffer: FileBuffer,
}

impl<R: Read> Read for Buffered<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.fill_buf()?.read(out)?;
        self.consume(n);
        Ok(n)
    }
}

impl<R: Read> BufRead for Buffered<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let b = &mut self.buffer;
        if b.pos == b.end {
            (b.pos, b.end) = (0, 0);
            b.read_at_least(&mut self.inner, 1)?;
        }
        Ok(&b.data[b.pos..b.end])
    }

    fn consume(&mut self, amount: usize) {
        self.buffer.pos = (self.buffer.pos + amount).min(self.buffer.end);
    }
}

/// Bytes read at a time when searching raw data.
const CHUNK: usize = 64 << 10;
/// Shortest run of printable characters taken as text in a binary file.
const MIN_RUN: usize = 4;
/// Bytes shown on each side of a byte match.
const CONTEXT: usize = 8;

/// Without a place to cut after this much, the data is decoded unfiltered.
const MAX_BLOCK: usize = 4 << 20;

fn printable(b: u8) -> bool {
    b == b'\t' || (0x20..0x7F).contains(&b)
}

/// A byte that no run of single byte text continues through.
fn breaks_text(b: u8) -> bool {
    !printable(b) && b < 0x80
}

/// A run being collected, and where it started.
#[derive(Default)]
struct Run {
    bytes: Vec<u8>,
    start: u64,
    /// Per term: bytes at the start that a match already counted runs into.
    /// Empty unless the run is the rest of one that was cut.
    covered: Vec<usize>,
}

impl Run {
    fn push(&mut self, b: u8, at: u64) {
        if self.bytes.is_empty() {
            self.start = at;
        }
        self.bytes.push(b);
    }
}

/// Collects the runs of printable text in binary data, as `strings` does:
/// single bytes (UTF-8 or Latin-1) and UTF-16LE.
struct Strings<'a> {
    matcher: &'a Matcher,
    found: Matches,
    seen: Vec<bool>,
    single: Run,
    /// UTF-16LE text may start on an even or an odd offset.
    wide: [Run; 2],
    previous: u8,
    /// Offset of the next byte.
    at: u64,
    /// Set when a run outgrew what can be searched.
    too_long: bool,
}

impl Strings<'_> {
    fn feed(&mut self, data: &[u8]) {
        for &b in data {
            let at = self.at;
            if !breaks_text(b) {
                self.single.push(b, at);
                if self.single.bytes.len() >= longest(self.matcher) {
                    self.cut(0);
                }
            } else if !self.single.bytes.is_empty() {
                self.flush(0);
            }
            if at > 0 {
                let parity = (at % 2) as usize;
                if b == 0 && printable(self.previous) {
                    self.wide[parity].push(self.previous, at - 1);
                    if self.wide[parity].bytes.len() >= longest(self.matcher) {
                        self.cut(1 + parity);
                    }
                } else if !self.wide[parity].bytes.is_empty() {
                    self.flush(1 + parity);
                }
            }
            self.previous = b;
            self.at += 1;
        }
    }

    /// Matches a run that has grown too long, all but its tail, which stays to
    /// be matched with what follows.
    fn cut(&mut self, which: usize) {
        let (run, width) = match which {
            0 => (&mut self.single, 1),
            n => (&mut self.wide[n - 1], 2),
        };
        let Some(overlap) = self.matcher.overlap else {
            self.too_long = true;
            run.bytes.clear();
            return;
        };
        let bytes = &run.bytes;
        let mut keep = bytes.len() - overlap;
        while keep < bytes.len() && bytes[keep] & 0xC0 == 0x80 {
            keep += 1;
        }
        let end = match std::str::from_utf8(bytes) {
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            _ => bytes.len(),
        };
        let text = decode(&bytes[..end]);
        let latin = matches!(text, Cow::Owned(_));
        let limit = if latin {
            decode_latin(&bytes[..keep]).len()
        } else {
            keep
        };
        run.covered.resize(self.matcher.terms.len(), 0);
        let mut ends = decoded(&run.covered, &bytes[..end], &text, latin);
        let before = self.found.lines.len();
        match_piece(
            &text,
            limit,
            run.start,
            self.matcher,
            &mut ends,
            &mut self.seen,
            &mut self.found,
        );
        for line in &mut self.found.lines[before..] {
            line.at_offset = true;
        }
        for (covered, &end) in run.covered.iter_mut().zip(&ends) {
            *covered = match latin {
                _ if end <= limit => 0,
                false => end - limit,
                true => text[limit..end].chars().count(),
            };
        }
        run.bytes.drain(..keep);
        run.start += (keep * width) as u64;
    }

    /// Matches and empties one run: 0 for single bytes, 1 and 2 for wide.
    fn flush(&mut self, which: usize) {
        let run = match which {
            0 => &mut self.single,
            n => &mut self.wide[n - 1],
        };
        if run.bytes.len() >= MIN_RUN {
            let before = self.found.lines.len();
            let text = decode(&run.bytes);
            let (matcher, seen, found) = (self.matcher, &mut self.seen, &mut self.found);
            run.covered.resize(matcher.terms.len(), 0);
            let latin = matches!(text, Cow::Owned(_));
            let mut ends = decoded(&run.covered, &run.bytes, &text, latin);
            match_piece(
                &text,
                usize::MAX,
                run.start,
                matcher,
                &mut ends,
                seen,
                found,
            );
            for line in &mut found.lines[before..] {
                line.at_offset = true;
            }
        }
        run.bytes.clear();
        run.covered.clear();
    }

    fn flush_all(&mut self) {
        for which in 0..3 {
            self.flush(which);
        }
        self.previous = 0;
    }
}

/// Searches the text in binary data. It is cut into blocks that no text runs
/// across, and only the blocks that hold a term's bytes are decoded.
fn scan_strings(
    mut reader: impl Read,
    matcher: &Matcher,
    keep_going: &dyn Fn() -> bool,
) -> io::Result<Option<Matches>> {
    let part = strings_part(&mut reader, matcher, 0, keep_going)?;
    Ok(part.finish(matcher))
}

fn strings_part(
    mut reader: impl Read,
    matcher: &Matcher,
    start: u64,
    keep_going: &dyn Fn() -> bool,
) -> io::Result<Part> {
    let mut strings = Strings {
        matcher,
        found: Matches::default(),
        seen: vec![false; matcher.terms.len()],
        single: Run::default(),
        wide: Default::default(),
        previous: 0,
        at: start,
        too_long: false,
    };
    let filter = matcher.raw.as_ref();
    // Set while going through a stretch with no place to cut it.
    let mut uncut = false;
    // Bytes at the start of `buf` known to hold no place to cut.
    let mut clean = 0usize;
    let mut buf = Vec::new();
    loop {
        let end = (&mut reader).take(CHUNK as u64).read_to_end(&mut buf)? == 0;
        if let (Some(wanted), false) = (filter, uncut) {
            // Two breaking bytes in a row end text of either width.
            let cut = if end {
                Some(buf.len())
            } else {
                // What was looked through last time without luck is not again:
                // a stretch with no place to cut would otherwise cost the
                // square of its length.
                let from = clean.saturating_sub(1);
                let cut = buf[from..]
                    .windows(2)
                    .rposition(|w| breaks_text(w[0]) && breaks_text(w[1]))
                    .map(|i| from + i + 2);
                clean = if cut.is_some() { 0 } else { buf.len() };
                cut
            };
            match cut {
                Some(cut) => {
                    if wanted.is_match(&buf[..cut]) {
                        strings.feed(&buf[..cut]);
                        strings.flush_all();
                    } else {
                        strings.at += cut as u64;
                    }
                    buf.drain(..cut);
                }
                None if buf.len() >= MAX_BLOCK => (uncut, clean) = (true, 0),
                None => {}
            }
        }
        if filter.is_none() {
            strings.feed(&buf);
            buf.clear();
        } else if uncut {
            // Decode up to the next place to cut, then skip again. The last
            // byte stays, as it may be half of such a place.
            let cut = buf
                .windows(2)
                .position(|w| breaks_text(w[0]) && breaks_text(w[1]))
                .map(|i| i + 2);
            let upto = match cut {
                Some(cut) => cut,
                None if end => buf.len(),
                None => buf.len().saturating_sub(1),
            };
            strings.feed(&buf[..upto]);
            buf.drain(..upto);
            if cut.is_some() {
                strings.flush_all();
                uncut = false;
            }
        }
        if end || !keep_going() {
            break;
        }
    }
    strings.flush_all();
    if strings.too_long {
        return Err(too_long());
    }
    Ok(Part {
        found: strings.found,
        seen: strings.seen,
        next_line: 0,
    })
}

/// Finds a byte sequence in any data.
fn scan_bytes(
    mut reader: impl Read,
    regex: &regex::bytes::Regex,
    length: usize,
    keep_going: &dyn Fn() -> bool,
) -> io::Result<Option<Matches>> {
    let mut found = Matches::default();
    let mut buf: Vec<u8> = Vec::new();
    // Offset of `buf[0]` in the data, and where the next match may start.
    let (mut base, mut next) = (0u64, 0u64);
    loop {
        let read = (&mut reader).take(CHUNK as u64).read_to_end(&mut buf)?;
        let end = read == 0;
        // A match cut off by the end of the buffer is left for the next round.
        let limit = if end {
            buf.len()
        } else {
            buf.len().saturating_sub(length - 1)
        };
        let from = (next.saturating_sub(base) as usize).min(buf.len());
        for m in regex.find_iter(&buf[from..]) {
            let start = from + m.start();
            if start >= limit {
                break;
            }
            next = base + (start + length) as u64;
            found.hits += 1;
            if found.lines.len() < MAX_LINES {
                found.lines.push(dump(&buf, base, start, length));
            }
        }
        if end || !keep_going() {
            break;
        }
        // Keep enough to finish a cut-off match and to show what precedes it.
        let keep = buf.len().min(length - 1 + CONTEXT);
        let drop = buf.len() - keep;
        buf.drain(..drop);
        base += drop as u64;
    }
    Ok((found.hits > 0).then_some(found))
}

/// The matched bytes and their neighbours, in hex.
fn dump(buf: &[u8], base: u64, start: usize, length: usize) -> Line {
    let from = start.saturating_sub(CONTEXT);
    // Long patterns are cut to keep the line readable.
    let shown = length.min(SNIPPET / 3);
    let to = (start + shown + CONTEXT).min(buf.len());
    let bytes: Vec<_> = buf[from..to].iter().map(|b| format!("{b:02X}")).collect();
    let first = (start - from) * 3;
    Line {
        number: base + start as u64,
        at_offset: true,
        text: bytes.join(" "),
        ranges: vec![(first, first + shown * 3 - 1)],
    }
}

fn scan_lines(
    reader: impl BufRead,
    matcher: &Matcher,
    first: bool,
    from: Resume,
    keep_going: &dyn Fn() -> bool,
) -> io::Result<Option<Matches>> {
    let part = lines_part(reader, matcher, first, from, keep_going)?;
    Ok(part.finish(matcher))
}

/// What one stretch of a file held.
struct Part {
    found: Matches,
    seen: Vec<bool>,
    /// Number of the line after the stretch.
    next_line: u64,
}

impl Part {
    fn finish(self, matcher: &Matcher) -> Option<Matches> {
        if self.found.partial.is_some() {
            return Some(self.found);
        }
        matcher.satisfied(&self.seen).then_some(self.found)
    }
}

fn lines_part(
    mut reader: impl BufRead,
    matcher: &Matcher,
    first: bool,
    from: Resume,
    keep_going: &dyn Fn() -> bool,
) -> io::Result<Part> {
    let mut found = Matches::default();
    let mut seen = vec![false; matcher.terms.len()];
    let mut buf = Vec::new();
    // Per term: bytes at the start of `buf` that a match already counted in
    // the previous piece of the same line runs into.
    let mut covered = vec![0; matcher.terms.len()];
    let mut number = from.line.max(1);
    // Where the reader is, and where the first matching line starts.
    let mut offset = from.offset;
    let mut line_start = offset;
    let mut hit = None;
    // Terms found as of the last look at whether the file is settled.
    let mut known_before = 0;
    let mut iterations = 0u32;
    // Bytes of a block that holds a match, still to be gone through by line.
    let mut by_line = 0;
    // Bytes of whole lines ahead that are known to be valid UTF-8.
    let mut valid = 0;
    loop {
        iterations = iterations.wrapping_add(1);
        if iterations.is_multiple_of(512) && !keep_going() {
            break;
        }
        // Most lines match nothing. With plain terms a whole block of them can
        // be ruled out at once.
        if matcher.literal && buf.is_empty() && by_line == 0 {
            let chunk = reader.fill_buf()?;
            if let Some(last) = memrchr(b'\n', chunk) {
                let block = &chunk[..=last];
                if let Some(filter) = &matcher.lines {
                    // Jump to the line of the next match, if there is one.
                    let found = filter.find(block);
                    let skip = match &found {
                        Some(m) => memrchr(b'\n', &block[..m.start()]).map_or(0, |at| at + 1),
                        None => block.len(),
                    };
                    let none = found.is_none();
                    number += memchr_iter(b'\n', &block[..skip]).count() as u64;
                    reader.consume(skip);
                    offset += skip as u64;
                    if none {
                        continue;
                    }
                } else if std::str::from_utf8(block)
                    .is_ok_and(|text| !matcher.terms.iter().any(|t| t.is_match(text)))
                {
                    number += memchr_iter(b'\n', block).count() as u64;
                    reader.consume(last + 1);
                    offset += last as u64 + 1;
                    continue;
                } else {
                    by_line = last + 1;
                }
            }
        }
        // The same for a regular expression, which needs valid UTF-8 to see
        // what it would see in the decoded line.
        if let Some(filter) = &matcher.block
            && buf.is_empty()
        {
            let chunk = reader.fill_buf()?;
            if valid == 0
                && let Some(last) = memrchr(b'\n', chunk)
            {
                let block = &chunk[..=last];
                valid = match std::str::from_utf8(block) {
                    Ok(_) => block.len(),
                    Err(e) => memrchr(b'\n', &block[..e.valid_up_to()]).map_or(0, |at| at + 1),
                };
            }
            if valid > 0 {
                let block = &chunk[..valid];
                let skip = matcher.next_line(filter, block).unwrap_or(block.len());
                number += memchr_iter(b'\n', &block[..skip]).count() as u64;
                reader.consume(skip);
                offset += skip as u64;
                valid -= skip;
                if valid == 0 {
                    continue;
                }
            }
        }
        if buf.is_empty() {
            line_start = offset;
        }
        let room = (longest(matcher) - buf.len()) as u64;
        let read = (&mut reader).take(room).read_until(b'\n', &mut buf)?;
        if buf.is_empty() {
            break;
        }
        by_line = by_line.saturating_sub(read);
        valid = valid.saturating_sub(read);
        offset += read as u64;
        let line = number;
        let complete = buf.ends_with(b"\n") || read == 0 || buf.len() < longest(matcher);
        if complete {
            let mut end = buf.len();
            while end > 0 && matches!(buf[end - 1], b'\n' | b'\r') {
                end -= 1;
            }
            let text = decode(&buf[..end]);
            let mut skip = decoded(&covered, &buf[..end], &text, matches!(text, Cow::Owned(_)));
            match_piece(
                &text,
                usize::MAX,
                number,
                matcher,
                &mut skip,
                &mut seen,
                &mut found,
            );
            covered.fill(0);
            buf.clear();
            // One very long line should not hold its memory for the rest.
            buf.shrink_to(4 * MAX_SEGMENT);
            number += 1;
        } else {
            // Keep the tail for the next round, starting on a UTF-8 boundary.
            let Some(overlap) = matcher.overlap else {
                return Err(too_long());
            };
            let mut keep = buf.len() - overlap;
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
            let mut ends = decoded(&covered, &buf[..end], &text, matches!(text, Cow::Owned(_)));
            match_piece(
                &text, limit, number, matcher, &mut ends, &mut seen, &mut found,
            );
            for (covered, &end) in covered.iter_mut().zip(&ends) {
                *covered = match text {
                    _ if end <= limit => 0,
                    Cow::Borrowed(_) => end - limit,
                    // One byte of the file per character.
                    Cow::Owned(_) => text[limit..end].chars().count(),
                };
            }
            buf.drain(..keep);
            if !keep_going() {
                break;
            }
        }
        // Settled only by a line with a term on it. Resuming at the first such
        // line finds every term again.
        let known = seen.iter().filter(|&&s| s).count();
        if known > 0 && known != known_before {
            known_before = known;
            let at = *hit.get_or_insert(Resume {
                offset: line_start,
                line,
            });
            match matcher.settled(&seen) {
                Some(true) if first => {
                    return Ok(Part {
                        found: Matches {
                            partial: Some(at),
                            ..Matches::default()
                        },
                        seen,
                        next_line: number,
                    });
                }
                // Nothing further can make it match.
                Some(false) => {
                    return Ok(Part {
                        found,
                        seen,
                        next_line: number,
                    });
                }
                _ => {}
            }
        }
    }
    Ok(Part {
        found,
        seen,
        next_line: number,
    })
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

/// Positions in `bytes` as positions in `text`, which is `bytes` decoded.
fn decoded(positions: &[usize], bytes: &[u8], text: &str, latin: bool) -> Vec<usize> {
    positions
        .iter()
        .map(|&at| match latin {
            _ if at == 0 => 0,
            true => decode_latin(&bytes[..at.min(bytes.len())]).len(),
            _ => {
                let mut at = at.min(text.len());
                while !text.is_char_boundary(at) {
                    at += 1;
                }
                at
            }
        })
        .collect()
}

fn decode_latin(bytes: &[u8]) -> Cow<'_, str> {
    encoding_rs::WINDOWS_1252
        .decode_without_bom_handling(bytes)
        .0
}

/// Counts the matches in `text` that start before `limit`. `ends` holds per
/// term where to start looking, and is left at the end of the last match.
fn match_piece(
    text: &str,
    limit: usize,
    number: u64,
    matcher: &Matcher,
    ends: &mut [usize],
    seen: &mut [bool],
    found: &mut Matches,
) {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (i, term) in matcher.terms.iter().enumerate() {
        seen[i] = seen[i] || term.is_match(text);
        // Excluded terms only matter for whether the file qualifies.
        if !matcher.wanted[i] || !seen[i] {
            continue;
        }
        let from = ends[i];
        let after = |m: &regex::Match<'_>| {
            let next = match m.is_empty() {
                true => m.end() + text[m.end()..].chars().next()?.len_utf8(),
                false => m.end(),
            };
            term.find_at(text, next)
        };
        for (n, m) in std::iter::successors(term.find_at(text, from), after)
            .take_while(|m| m.start() < limit)
            .enumerate()
        {
            ends[i] = m.end();
            found.hits += 1;
            if n < 32 {
                ranges.push((m.start(), m.end()));
            }
        }
    }
    if !ranges.is_empty()
        && found.lines.len() < MAX_LINES
        && found.lines.last().is_none_or(|l| l.number != number)
    {
        // Highlights from different terms may overlap.
        ranges.sort_unstable();
        ranges.dedup_by(|next, kept| {
            let overlaps = next.0 < kept.1;
            if overlaps {
                kept.1 = kept.1.max(next.1);
            }
            overlaps
        });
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
        at_offset: false,
        text: text[start..end].to_owned(),
        ranges,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matcher::Syntax;

    fn run(data: &[u8], pattern: &str) -> Option<Matches> {
        let m = Matcher::content(pattern, false, Syntax::Plain).unwrap();
        scan(data, &m, &|| true).unwrap()
    }

    /// Skipping to the lines a regular expression can match must find what
    /// trying every line finds.
    #[test]
    fn regex_block_filter_gives_the_same_results() {
        let pieces: &[&[u8]] = &[
            b"",
            b"foo",
            b"  foo  ",
            b"foobar",
            b"bar foo",
            b"FOO_SUSPEND",
            b"x PM_SUSPEND y",
            b"caf\xC3\xA9 foo",
            b"caf\xE9 foo",
            b"\xE9",
            b"a\tb",
            b"foo\r",
            b"\r",
            b"a\rb",
            b"\xCE\xA9mega",
            b"12345 67890",
            b"end foo",
            b"foo end",
            b"nothing to see",
        ];
        let patterns = [
            "foo",
            "^foo",
            "foo$",
            "^$",
            r"^\s*$",
            r"\s+",
            r"foo\s",
            r"\sfoo",
            r"foo\nbar",
            r"\Afoo",
            r"foo\z",
            r"\bfoo\b",
            r"\Bfoo",
            r"[A-Z]+_SUSPEND",
            r"\b(?:[A-Z]+_SUSPEND)\b",
            r"[^x]+y",
            r"a.b",
            r"(?s)a.b",
            r"\p{Greek}",
            r"\w{5}\s+\w{5}",
            "caf.",
            r"\W",
            "x*",
            "foo|bar",
            r"\wfoo",
            r"\s+end",
            r"o(o|bar)",
            r"\wSUSPEND\b",
            r"(?-m)^foo",
            r"(?m)foo$",
            "(?i)foo",
            r"[\n]",
            r"e\w",
        ];
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as usize
        };
        for round in 0..60 {
            let mut data = Vec::new();
            for _ in 0..(1 + next() % 400) {
                data.extend_from_slice(pieces[next() % pieces.len()]);
                data.extend_from_slice(if next() % 4 == 0 { b"\r\n" } else { b"\n" });
            }
            if round % 2 == 0 {
                data.pop();
            }
            for pattern in patterns {
                for ignore_case in [false, true] {
                    let fast = Matcher::content(pattern, ignore_case, Syntax::Regex).unwrap();
                    let mut slow = fast.clone();
                    slow.block = None;
                    // Small buffers put block edges in awkward places.
                    for capacity in [7, 64, CHUNK] {
                        for first in [false, true] {
                            let run = |m: &Matcher| {
                                let reader = BufReader::with_capacity(capacity, data.as_slice());
                                let from = Resume { offset: 0, line: 1 };
                                scan_lines(reader, m, first, from, &|| true).unwrap()
                            };
                            assert_eq!(run(&fast), run(&slow), "{pattern} {ignore_case} {first}");
                        }
                    }
                }
            }
        }
    }

    /// Hands out a few bytes at a time, and is interrupted between them.
    struct Trickle<'a> {
        data: &'a [u8],
        step: usize,
        interrupt: bool,
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.interrupt = !self.interrupt;
            if self.interrupt {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = self.data.len().min(out.len()).min(self.step);
            out[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    /// Sizes on both sides of the binary check and of the buffer's end, with
    /// a match at the start, across each edge and at the very end.
    #[test]
    fn reading_into_the_shared_buffer_loses_nothing() {
        let m = Matcher::content("needle", false, Syntax::Plain).unwrap();
        let sizes = [
            6,
            SNIFF - 1,
            SNIFF,
            SNIFF + 1,
            CHUNK - 1,
            CHUNK,
            CHUNK + 1,
            2 * CHUNK + 17,
        ];
        for bom in [&b""[..], b"\xEF\xBB\xBF"] {
            for size in sizes {
                let places = [0, size / 2, SNIFF - 3, CHUNK - 3, size - 6];
                for at in places.into_iter().filter(|at| at + 6 <= size) {
                    let mut text: Vec<u8> = (0..size)
                        .map(|i| if i % 61 == 60 { b'\n' } else { b'.' })
                        .collect();
                    text[at..at + 6].copy_from_slice(b"needle");
                    let from = Resume { offset: 0, line: 1 };
                    let expected = scan_lines(text.as_slice(), &m, false, from, &|| true).unwrap();
                    assert!(expected.is_some());
                    let data = [bom, &text].concat();
                    let whole = scan(data.as_slice(), &m, &|| true).unwrap();
                    assert_eq!(whole, expected, "size {size}, match at {at}");
                    for step in [1000, CHUNK - 1] {
                        let reader = Trickle {
                            data: &data,
                            step,
                            interrupt: false,
                        };
                        let pieces = scan(reader, &m, &|| true).unwrap();
                        assert_eq!(pieces, expected, "size {size}, match at {at}, step {step}");
                    }
                }
            }
        }
    }

    /// The buffer is reused, so a file must never see what the last one held.
    #[test]
    fn a_file_does_not_see_the_one_before_it() {
        let long = b"needle\n".repeat(CHUNK);
        assert!(run(&long, "needle").is_some());
        assert_eq!(run(b"", "needle"), None);
        assert_eq!(run(b"nee", "needle"), None);
        assert!(run(&long, "needle").is_some());
        assert_eq!(run(b"\0binary", "needle"), None);
        assert_eq!(run(b"short\nneedle", "needle").unwrap().hits, 1);
    }

    #[test]
    fn where_an_early_stop_resumes_counts_the_byte_order_mark() {
        let m = Matcher::content("needle", false, Syntax::Plain).unwrap();
        let data = b"\xEF\xBB\xBFone\ntwo\nneedle\n";
        let found = scan_with(&data[..], &m, false, true, &|| true).unwrap();
        let at = found.unwrap().partial.unwrap();
        assert_eq!((at.offset, at.line), (11, 3));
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
    fn lines_are_numbered_across_blocks_that_are_skipped() {
        let mut data = b"nothing here\r\n".repeat(20_000);
        data.extend_from_slice(b"needle\r\n");
        data.extend(b"nothing here\n".repeat(20_000));
        data.extend_from_slice(b"caf\xE9 needle\nneedle");
        let found = run(&data, "needle").unwrap();
        let numbers: Vec<_> = found.lines.iter().map(|l| l.number).collect();
        assert_eq!(numbers, [20_001, 40_002, 40_003]);
        assert_eq!(found.hits, 3);
    }

    /// Skipping blocks must not change what is found.
    #[test]
    fn filtered_binaries_give_the_same_results() {
        let mut x = 7u32;
        let mut noise = move || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        };
        let wide = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let words: [Vec<u8>; 6] = [
            b"a NeedLe here".to_vec(),
            wide("wide needle text"),
            "caf\u{e9} needle".into(),
            b"caf\xE9 au lait".to_vec(),
            wide("other"),
            b"nee".to_vec(),
        ];
        let mut data = vec![0u8];
        // Long enough for many blocks, with stretches that have no place to cut.
        for round in 0..6000 {
            match noise() % 4 {
                0 => data.extend((0..noise() % 200).map(|_| noise() as u8)),
                1 => data.extend(std::iter::repeat_n(b'x', (noise() % 300) as usize)),
                2 => data.extend(std::iter::repeat_n(0, (noise() % 5) as usize)),
                _ => data.extend(&words[round % words.len()]),
            }
        }
        data.extend(std::iter::repeat_n(b'y', 2 * CHUNK));
        data.extend(b" needle at the end");

        for (pattern, fold, syntax) in [
            ("needle", false, Syntax::Plain),
            ("NEEDLE", true, Syntax::Plain),
            ("caf\u{e9}", false, Syntax::Plain),
            ("needle AND other", false, Syntax::Boolean),
            ("NOT absent", false, Syntax::Boolean),
            ("absent", true, Syntax::Plain),
            (r"ne+dle\b", false, Syntax::Regex),
            (r"\w+ needle", true, Syntax::Regex),
            (r"wide\s+\w+", false, Syntax::Regex),
            (r"NeedLe|lait$", true, Syntax::Regex),
            (r"\Acaf.", false, Syntax::Regex),
        ] {
            let filtered = Matcher::content(pattern, fold, syntax).unwrap();
            assert!(filtered.raw.is_some(), "{pattern}");
            let mut plain = filtered.clone();
            plain.raw = None;
            let scan = |m: &Matcher| scan_with(&data[..], m, true, false, &|| true).unwrap();
            let (a, b) = (scan(&filtered), scan(&plain));
            let sum = |m: &Option<Matches>| {
                m.as_ref().map(|m| {
                    (
                        m.hits,
                        m.lines.len(),
                        m.lines.iter().map(|l| l.number).take(8).collect::<Vec<_>>(),
                    )
                })
            };
            assert_eq!(sum(&a), sum(&b), "{pattern}");
            let diff = a
                .iter()
                .flat_map(|m| &m.lines)
                .zip(b.iter().flat_map(|m| &m.lines))
                .find(|(x, y)| x != y);
            assert_eq!(diff, None, "{pattern}");
        }
    }

    /// A stretch longer than `MAX_BLOCK` with no place to cut, then more.
    #[test]
    fn long_uncut_stretch_gives_the_same_results() {
        let mut data = b"\0\x01needle\x01\x02".to_vec();
        data.extend(std::iter::repeat_n(b'y', MAX_BLOCK + 3 * CHUNK + 5));
        data.extend(b"needle\x01\x02");
        data.extend(std::iter::repeat_n(0x90u8, 2 * CHUNK));
        data.extend(b"\x01\x02x needle\x01\x02");
        data.extend(std::iter::repeat_n(b'z', MAX_BLOCK + 7));
        let filtered = Matcher::content("needle", false, Syntax::Plain).unwrap();
        let mut plain = filtered.clone();
        plain.raw = None;
        let scan = |m: &Matcher| scan_with(&data[..], m, true, false, &|| true).unwrap();
        let (a, b) = (scan(&filtered), scan(&plain));
        assert_eq!(a.as_ref().map(|m| m.hits), Some(3));
        assert_eq!(a, b);
    }

    /// The byte filter for terms that are not ASCII must find what going
    /// line by line finds, in UTF-8 and in Windows-1252.
    #[test]
    fn non_ascii_terms_give_the_same_results() {
        let pieces: &[&[u8]] = &[
            "Шерлок Холмс".as_bytes(),
            "шерлок".as_bytes(),
            b"caf\xE9 au lait",
            b"CAF\xC9",
            "café".as_bytes(),
            "CAFÉ x".as_bytes(),
            b"M\xFCller",
            b"M\xDCLLER",
            "Müller".as_bytes(),
            b"plain text",
            b"",
            "ШЕРЛОК\r".as_bytes(),
            b"\xC3",
            b"\xE9\xC3\xA9",
            "Ωmega ω".as_bytes(),
            b"\x8A\x9A",
            "Šš ſ K".as_bytes(),
            b"stra\xDFe",
            "STRASSE".as_bytes(),
        ];
        let mut state = 0x1234_5678_9ABC_DEF1u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as usize
        };
        for round in 0..20 {
            let mut data = Vec::new();
            for _ in 0..(1 + next() % 3000) {
                data.extend_from_slice(pieces[next() % pieces.len()]);
                data.extend_from_slice(if next() % 3 == 0 { b"\r\n" } else { b"\n" });
            }
            for (pattern, syntax) in [
                ("Шерлок", Syntax::Plain),
                ("café", Syntax::Plain),
                ("müller", Syntax::Plain),
                ("š", Syntax::Plain),
                ("straße", Syntax::Plain),
                ("Шерлок AND café", Syntax::Boolean),
                ("ω NOT café", Syntax::Boolean),
                ("s K", Syntax::Plain),
            ] {
                for fold in [false, true] {
                    let fast = Matcher::content(pattern, fold, syntax).unwrap();
                    assert!(fast.lines.is_some(), "{pattern}");
                    let mut slow = fast.clone();
                    slow.lines = None;
                    for first in [false, true] {
                        let run = |m: &Matcher| {
                            let reader = BufReader::with_capacity(4096, data.as_slice());
                            let from = Resume { offset: 0, line: 1 };
                            scan_lines(reader, m, first, from, &|| true).unwrap()
                        };
                        assert_eq!(run(&fast), run(&slow), "{round} {pattern} {fold} {first}");
                    }
                }
            }
        }
    }

    /// A boolean search stops once the rest of the file cannot change the
    /// answer, and resuming at the first line with a term gives the full one.
    #[test]
    fn boolean_stops_once_settled() {
        let data = b"zero\nbeta one\nalpha\nbeta\nalpha beta\ngamma\n";
        for pattern in [
            "alpha AND beta",
            "alpha OR gamma",
            "alpha NOT gamma",
            "NOT delta",
            "beta NOT alpha",
            "(alpha OR delta) AND NOT zero",
            "delta OR NOT alpha",
        ] {
            let m = Matcher::content(pattern, false, Syntax::Boolean).unwrap();
            let whole = scan(&data[..], &m, &|| true).unwrap();
            let early = scan_with(&data[..], &m, false, true, &|| true).unwrap();
            match (&whole, &early) {
                (Some(whole), Some(early)) if early.partial.is_some() => {
                    let at = early.partial.unwrap();
                    let rest = &data[at.offset as usize..];
                    let resumed = scan_rest(rest, &m, at, &|| true).unwrap();
                    assert_eq!(resumed.as_ref(), Some(whole), "{pattern}");
                }
                _ => assert_eq!(whole, early, "{pattern}"),
            }
        }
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
            MAX_SEGMENT - 4096 - 3,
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

    /// A line too long for one piece is searched in overlapping pieces. A match
    /// that runs from one into the next is one match.
    #[test]
    fn huge_line_counts_matches_across_pieces_once() {
        let mut data = vec![b'a'; 3 * MAX_SEGMENT];
        data.push(b'\n');
        let expected = (3 * MAX_SEGMENT / 7) as u64;
        assert_eq!(run(&data, "aaaaaaa").unwrap().hits, expected);

        // A match placed at every position around the first cut.
        let cut = MAX_SEGMENT - m_overlap();
        for latin in [false, true] {
            for shift in 0..40 {
                let mut data = vec![b'.'; MAX_SEGMENT + 3 * 4096];
                if latin {
                    data[10] = 0xE9;
                    data[cut + 100] = 0xE9;
                }
                let at = cut - 20 + shift;
                data[at..at + 6].copy_from_slice(b"xyxyxy");
                assert_eq!(run(&data, "xyxy").unwrap().hits, 1, "{latin} {shift}");
                let m = Matcher::content("y?xy", false, Syntax::Regex).unwrap();
                let found = scan(data.as_slice(), &m, &|| true).unwrap();
                assert_eq!(found.unwrap().hits, 3, "{latin} {shift}");
            }
        }
    }

    fn m_overlap() -> usize {
        Matcher::content("xyxy", false, Syntax::Plain)
            .unwrap()
            .overlap
            .unwrap()
    }

    /// However long the search text is, a match sitting on a cut is found.
    #[test]
    fn huge_line_finds_a_long_term_on_a_cut() {
        for length in [6, 4000, 6000, 20_000] {
            let term = "q".repeat(length - 1) + "z";
            let mut data = vec![b'.'; 2 * MAX_SEGMENT];
            let at = MAX_SEGMENT - length + length / 3;
            data[at..at + length].copy_from_slice(term.as_bytes());
            let hits = run(&data, &term).map_or(0, |found| found.hits);
            assert_eq!(hits, 1, "term of {length} bytes");
        }
    }

    /// The same for a long run of text in a binary file, in both encodings.
    #[test]
    fn huge_binary_run_finds_a_match_on_a_cut() {
        let m = Matcher::content("needle", false, Syntax::Plain).unwrap();
        for wide in [false, true] {
            for shift in (0..=40).step_by(5) {
                let mut text = vec![b'.'; MAX_SEGMENT + 5000];
                let at = MAX_SEGMENT - 20 + shift;
                text[at..at + 6].copy_from_slice(b"needle");
                let mut data = vec![0, 1];
                if wide {
                    data.extend(text.iter().flat_map(|&b| [b, 0]));
                } else {
                    data.extend(&text);
                }
                data.extend([1, 2]);
                let found = scan_with(data.as_slice(), &m, true, false, &|| true).unwrap();
                assert_eq!(found.map_or(0, |f| f.hits), 1, "wide {wide}, shift {shift}");
            }
        }
    }

    fn regex_hits(data: &[u8], pattern: &str, binaries: bool) -> u64 {
        let m = Matcher::content(pattern, false, Syntax::Regex).unwrap();
        let found = scan_with(data, &m, binaries, false, &|| true).unwrap();
        found.map_or(0, |found| found.hits)
    }

    #[test]
    fn huge_line_match_with_far_apart_ends_is_found() {
        let mut data = vec![b'.'; 3 * MAX_SEGMENT];
        data[100..105].copy_from_slice(b"start");
        data[2 * MAX_SEGMENT + 500..2 * MAX_SEGMENT + 503].copy_from_slice(b"end");
        assert_eq!(regex_hits(&data, "start.*end", false), 1);
        let binary = [&[0, 1][..], &data, &[1, 2]].concat();
        assert_eq!(regex_hits(&binary, "start.*end", true), 1);
    }

    #[test]
    fn huge_line_open_match_is_counted_once() {
        let mut data = vec![b'.'; 3 * MAX_SEGMENT];
        data[MAX_SEGMENT - 6000..MAX_SEGMENT + 6000].fill(b'q');
        assert_eq!(regex_hits(&data, "q+", false), 1);
    }

    /// Never a quiet wrong answer: what cannot be searched is an error.
    #[test]
    fn a_line_too_long_to_search_whole_is_an_error() {
        let data = vec![b'.'; MAX_LINE + 10];
        let m = Matcher::content("start.*end", false, Syntax::Regex).unwrap();
        assert!(scan(data.as_slice(), &m, &|| true).is_err());
        let binary = [&[0, 1][..], &data].concat();
        assert!(scan_with(binary.as_slice(), &m, true, false, &|| true).is_err());
        let plain = Matcher::content("start", false, Syntax::Plain).unwrap();
        assert!(scan(data.as_slice(), &plain, &|| true).unwrap().is_none());
    }

    /// Where a line is cut is neither the start nor the end of anything.
    #[test]
    fn huge_line_cuts_are_not_line_or_word_edges() {
        for overlap in [15, 4096] {
            let cut = MAX_SEGMENT - overlap;
            let mut data = vec![b'x'; 2 * MAX_SEGMENT];
            data[cut..cut + 3].copy_from_slice(b"foo");
            data[cut + 3] = b'.';
            assert_eq!(regex_hits(&data, "^foo", false), 0, "^ {overlap}");
            assert_eq!(regex_hits(&data, r"\bfoo", false), 0, "\\b {overlap}");
            data[MAX_SEGMENT - 3..MAX_SEGMENT].copy_from_slice(b"bar");
            assert_eq!(regex_hits(&data, "bar$", false), 0, "$ {overlap}");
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
        let at = MAX_SEGMENT - 100;
        data[at..at + 6].copy_from_slice(b"needle");
        data[MAX_SEGMENT - 50] = 0xF1;
        data.extend_from_slice(&[b'x'; 100]);
        assert_eq!(run(&data, "needle").unwrap().hits, 1);
    }

    #[test]
    fn boolean_is_judged_over_the_whole_file() {
        let check = |pattern: &str| {
            let m = Matcher::content(pattern, false, Syntax::Boolean).unwrap();
            scan(&b"alpha\nbeta\nalphabet"[..], &m, &|| true).unwrap()
        };
        assert_eq!(check("alpha AND beta").unwrap().hits, 3);
        assert!(check("alpha AND gamma").is_none());
        assert!(check("alpha NOT beta").is_none());
        assert_eq!(check("NOT gamma").unwrap().hits, 0);
        // Overlapping highlights are merged.
        let found = check("alphabet OR bet").unwrap();
        assert_eq!(found.lines.last().unwrap().ranges, [(0, 8)]);
    }

    fn hex(data: &[u8], pattern: &str) -> Option<Matches> {
        let m = Matcher::content(pattern, true, Syntax::Hex).unwrap();
        scan(data, &m, &|| true).unwrap()
    }

    #[test]
    fn hex_patterns_need_the_x() {
        let parse = |p| Matcher::content(p, false, Syntax::Hex);
        assert!(parse("x1BFFDB").is_ok() && parse("X1bffdb").is_ok());
        for bad in [
            "1BFFDB", "x", "x1", "x1BF", "xZZ", "x1B FF", "x 1B", " x1B", "x1B ",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn hex_finds_bytes_in_any_data() {
        let found = hex(b"\0\0\x1b\xff\xdb\0\n\x1b\xff\xdb", "x1BFFDB").unwrap();
        assert_eq!(found.hits, 2);
        let offsets: Vec<_> = found.lines.iter().map(|l| l.number).collect();
        assert_eq!(offsets, [2, 7]);
        let (from, to) = found.lines[0].ranges[0];
        assert_eq!(&found.lines[0].text[from..to], "1B FF DB");
        // Case never applies to bytes.
        assert!(hex(b"a", "x41").is_none());
        assert!(hex(b"", "x00").is_none());
    }

    #[test]
    fn hex_counts_each_match_once_across_chunks() {
        for at in [CHUNK - 3, CHUNK - 2, CHUNK - 1, CHUNK, 2 * CHUNK - 1] {
            let mut data = vec![0; 3 * CHUNK];
            data[at..at + 3].copy_from_slice(b"abc");
            let found = hex(&data, "x616263").unwrap();
            assert_eq!(found.hits, 1, "offset {at}");
            assert_eq!(found.lines[0].number, at as u64, "offset {at}");
        }
        // Matches do not overlap, wherever the chunks fall.
        assert_eq!(
            hex(&vec![b'a'; CHUNK + 2], "x6161").unwrap().hits,
            CHUNK as u64 / 2 + 1
        );
    }

    #[test]
    fn binaries_are_searched_for_text_when_asked() {
        let find = |data: &[u8], pattern: &str| {
            let m = Matcher::content(pattern, true, Syntax::Plain).unwrap();
            scan_with(data, &m, true, false, &|| true).unwrap()
        };
        let mut data = b"\x7fELF\0\0\x01hello World\0\x02".to_vec();
        for odd in [false, true] {
            if odd != (data.len() % 2 == 1) {
                data.push(1);
            }
            data.extend("Wide Text".encode_utf16().flat_map(u16::to_le_bytes));
            data.push(0);
        }
        let found = find(&data, "world").unwrap();
        assert_eq!((found.hits, found.lines[0].number), (1, 7));
        assert!(found.lines[0].at_offset);
        assert_eq!(find(&data, "wide text").unwrap().hits, 2);
        assert!(find(&data, "absent").is_none());
        // Runs shorter than four characters are noise.
        assert!(find(b"\0abc\0", "abc").is_none());
    }
}
