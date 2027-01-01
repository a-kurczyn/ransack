//! Searches one large file on several threads. The file is cut where no line,
//! or in binary data no run of text, carries across, and the threads take the
//! pieces in order. The results are those of a single scan.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::{
    CHUNK, MAX_LINES, Matches, Part, Resume, SNIFF, breaks_text, lines_part, scan_with,
    strings_part,
};
use crate::matcher::Matcher;

/// Bytes per piece. Small enough to even out the work, since some stretches of
/// a file take far longer than others.
pub const PIECE: u64 = 16 << 20;

/// The threads a search may keep busy, shared by all the files being read.
pub struct Crew<'a> {
    /// Threads at work now, the caller's included.
    pub busy: &'a AtomicUsize,
    pub limit: usize,
    /// Adds up the bytes read, as they are read.
    pub bytes: &'a AtomicU64,
}

/// A reader that adds what it hands out to a running total.
pub struct Counted<'a, R> {
    pub inner: R,
    pub total: &'a AtomicU64,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.total.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl Crew<'_> {
    /// Takes a place for one more thread, if there is one.
    fn recruit(&self) -> bool {
        self.busy
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |busy| {
                (busy < self.limit).then_some(busy + 1)
            })
            .is_ok()
    }
}

/// What to scan, and how.
pub struct Job<'a> {
    pub path: &'a Path,
    pub size: u64,
    pub matcher: &'a Matcher,
    pub binaries: bool,
    pub first: bool,
    /// Where to start in a text file a first scan stopped in.
    pub from: Option<Resume>,
    pub piece: u64,
}

/// As [`scan_with`], on as many threads as the crew can spare. UTF-16 files
/// and byte searches are left to one.
pub fn scan(
    job: &Job,
    crew: &Crew,
    open: &(dyn Fn(&Path) -> io::Result<File> + Sync),
    keep_going: &(dyn Fn() -> bool + Sync),
) -> io::Result<Option<Matches>> {
    let mut file = open(job.path)?;
    let mut head = Vec::new();
    (&mut file).take(SNIFF as u64).read_to_end(&mut head)?;
    crew.bytes.fetch_add(head.len() as u64, Ordering::Relaxed);
    let utf16 = head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]);
    // A resumed file was found to be text by the first scan.
    let binary = job.from.is_none() && head.contains(&0);
    if utf16 || (binary && !job.binaries) || job.matcher.is_bytes() {
        file.rewind()?;
        let file = Counted {
            inner: file.take(job.size),
            total: crew.bytes,
        };
        return scan_with(file, job.matcher, job.binaries, job.first, keep_going);
    }
    let start = match job.from {
        Some(from) => from,
        None => Resume {
            offset: if !binary && head.starts_with(&[0xEF, 0xBB, 0xBF]) {
                3
            } else {
                0
            },
            line: 1,
        },
    };

    let mut cuts = vec![start.offset];
    let mut target = start.offset + job.piece;
    while target < job.size {
        let cut = boundary(&mut file, target, job.size, binary)?;
        if cut >= job.size {
            break;
        }
        cuts.push(cut);
        target = cut.max(target) + job.piece;
        if !keep_going() {
            break;
        }
    }
    cuts.push(job.size);

    let pieces = Pieces {
        job,
        cuts,
        binary,
        first: job.first && !binary && job.matcher.stops_early(),
        bytes: crew.bytes,
        next: AtomicUsize::new(0),
        earliest: AtomicUsize::new(usize::MAX),
        done: Mutex::new(Vec::new()),
    };
    std::thread::scope(|scope| {
        // The caller works too, and asks for help before each piece.
        let pieces = &pieces;
        let mut helpers = Vec::new();
        loop {
            while pieces.left() > 1 && crew.recruit() {
                let matcher = job.matcher.clone();
                helpers.push(scope.spawn(move || {
                    while pieces.take(&matcher, open, keep_going) {}
                    crew.busy.fetch_sub(1, Ordering::Relaxed);
                }));
            }
            if !pieces.take(job.matcher, open, keep_going) {
                break;
            }
        }
    });
    pieces.merge(start)
}

struct Pieces<'a> {
    job: &'a Job<'a>,
    /// Where each piece starts, and the end of the last.
    cuts: Vec<u64>,
    binary: bool,
    first: bool,
    bytes: &'a AtomicU64,
    next: AtomicUsize,
    /// The earliest piece with a match, when the first is all that is wanted.
    earliest: AtomicUsize,
    done: Mutex<Vec<(usize, io::Result<Part>)>>,
}

impl Pieces<'_> {
    fn left(&self) -> usize {
        let taken = self.next.load(Ordering::Relaxed);
        if taken > self.earliest.load(Ordering::Relaxed) {
            return 0;
        }
        (self.cuts.len() - 1).saturating_sub(taken)
    }

    /// Scans the next piece. False when there is nothing left to do.
    fn take(
        &self,
        matcher: &Matcher,
        open: &(dyn Fn(&Path) -> io::Result<File> + Sync),
        keep_going: &(dyn Fn() -> bool + Sync),
    ) -> bool {
        let i = self.next.fetch_add(1, Ordering::Relaxed);
        // Pieces after a match are not needed, those before it are.
        let wanted = || i <= self.earliest.load(Ordering::Relaxed) && keep_going();
        if i + 1 >= self.cuts.len() || !wanted() {
            return false;
        }
        let (from, to) = (self.cuts[i], self.cuts[i + 1]);
        let part = open(self.job.path).and_then(|mut file| {
            file.seek(SeekFrom::Start(from))?;
            let piece = Counted {
                inner: file.take(to - from),
                total: self.bytes,
            };
            if self.binary {
                strings_part(piece, matcher, from, &wanted)
            } else {
                let start = Resume {
                    offset: from,
                    line: 1,
                };
                let reader = BufReader::with_capacity(CHUNK, piece);
                lines_part(reader, matcher, self.first, start, &wanted)
            }
        });
        if part.as_ref().is_ok_and(|p| p.found.partial.is_some()) {
            self.earliest.fetch_min(i, Ordering::Relaxed);
        }
        self.done.lock().unwrap().push((i, part));
        true
    }

    /// Puts the pieces together in order, numbering their lines on from each
    /// other.
    fn merge(self, start: Resume) -> io::Result<Option<Matches>> {
        let mut done = self.done.into_inner().unwrap();
        done.sort_unstable_by_key(|(i, _)| *i);
        let mut all = Matches::default();
        let mut seen = vec![false; self.job.matcher.terms.len()];
        let mut lines_before = start.line.max(1) - 1;
        for (_, part) in done {
            let part = part?;
            if let Some(mut at) = part.found.partial {
                at.line += lines_before;
                all.partial = Some(at);
                return Ok(Some(all));
            }
            all.hits += part.found.hits;
            let room = MAX_LINES - all.lines.len();
            for mut line in part.found.lines.into_iter().take(room) {
                if !self.binary {
                    line.number += lines_before;
                }
                all.lines.push(line);
            }
            for (seen, here) in seen.iter_mut().zip(part.seen) {
                *seen |= here;
            }
            lines_before += part.next_line.saturating_sub(1);
        }
        Ok(self.job.matcher.satisfied(&seen).then_some(all))
    }
}

/// The first place at or after `from` where the file may be cut: after a
/// newline in text, after two bytes that no text runs across in binary data.
fn boundary(file: &mut File, from: u64, size: u64, binary: bool) -> io::Result<u64> {
    file.seek(SeekFrom::Start(from))?;
    // Text nearly always has a newline close by.
    let mut buf = vec![0; 4 << 10];
    let (mut at, mut broke) = (from, false);
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            return Ok(size);
        }
        for (i, &b) in buf[..read].iter().enumerate() {
            let cut = if binary {
                let both = broke && breaks_text(b);
                broke = breaks_text(b);
                both
            } else {
                b == b'\n'
            };
            if cut {
                return Ok(at + i as u64 + 1);
            }
        }
        at += read as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matcher::Syntax;
    use std::io::Write;

    /// Scans `data` whole and in small pieces, and expects the same.
    fn check(data: &[u8], pattern: &str, syntax: Syntax) {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(data).unwrap();
        let matcher = Matcher::content(pattern, true, syntax).unwrap();
        for first in [false, true] {
            // Pieces cannot settle a boolean search early: each sees only
            // its own terms.
            let early = first && matcher.stops_early();
            let whole = scan_with(data, &matcher, true, early, &|| true).unwrap();
            for piece in [1, 7, 100, 5000, 1 << 30] {
                for limit in [1, 4] {
                    let busy = AtomicUsize::new(1);
                    let job = Job {
                        path: file.path(),
                        size: data.len() as u64,
                        matcher: &matcher,
                        binaries: true,
                        first,
                        from: None,
                        piece,
                    };
                    let bytes = AtomicU64::new(0);
                    let crew = Crew {
                        busy: &busy,
                        limit,
                        bytes: &bytes,
                    };
                    let open = |p: &Path| File::open(p);
                    let split = scan(&job, &crew, &open, &|| true).unwrap();
                    if pattern == "absent" && !first {
                        // Nothing stops the read early, so all of it is counted.
                        let read = bytes.load(Ordering::Relaxed);
                        assert!(read >= data.len() as u64, "{read} bytes of {}", data.len());
                    }
                    assert_eq!(
                        split, whole,
                        "{pattern} first={first} piece={piece} limit={limit}"
                    );
                    assert_eq!(busy.load(Ordering::Relaxed), 1, "helpers not released");
                }
            }
        }
    }

    #[test]
    fn text_in_pieces_reads_as_a_whole() {
        let mut data = b"\xEF\xBB\xBF".to_vec();
        for i in 0..900 {
            match i {
                300 => data.extend_from_slice(b"a needle here\r\n"),
                500 => data.extend_from_slice(b"thread and needle needle\n"),
                800 => data.extend_from_slice(b"caf\xE9 needle\n"),
                _ => data.extend_from_slice(b"nothing to see\n"),
            }
        }
        data.extend_from_slice(b"needle without newline");
        for pattern in ["needle", "absent", "needle AND thread", "needle NOT thread"] {
            check(&data, pattern, Syntax::Boolean);
        }
        check(&data, "ne+dle$", Syntax::Regex);
        check(b"", "needle", Syntax::Plain);
    }

    #[test]
    fn binary_data_in_pieces_reads_as_a_whole() {
        let wide: Vec<u8> = "wide needle"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut data = vec![0u8, 0];
        for i in 0..400u32 {
            data.extend_from_slice(&i.wrapping_mul(2_654_435_761).to_le_bytes());
            match i % 90 {
                10 => data.extend_from_slice(b"\0\x01a needle\x02\0"),
                40 => data.extend_from_slice(&wide),
                70 => data.extend_from_slice(b"one\0two\0needle\0"),
                _ => {}
            }
        }
        check(&data, "needle", Syntax::Plain);
        check(&data, "absent", Syntax::Plain);
    }

    #[test]
    fn a_resumed_scan_keeps_its_line_numbers() {
        let data = b"x\n".repeat(400);
        let data = [&data[..], b"needle\n", &data[..], b"needle\n"].concat();
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&data).unwrap();
        let matcher = Matcher::content("needle", true, Syntax::Plain).unwrap();
        let open = |p: &Path| File::open(p);
        let busy = AtomicUsize::new(1);
        let bytes = AtomicU64::new(0);
        let crew = Crew {
            busy: &busy,
            limit: 4,
            bytes: &bytes,
        };
        let mut job = Job {
            path: file.path(),
            size: data.len() as u64,
            matcher: &matcher,
            binaries: false,
            first: true,
            from: None,
            piece: 64,
        };
        let at = scan(&job, &crew, &open, &|| true)
            .unwrap()
            .unwrap()
            .partial
            .unwrap();
        assert_eq!((at.offset, at.line), (800, 401));
        (job.first, job.from) = (false, Some(at));
        let found = scan(&job, &crew, &open, &|| true).unwrap().unwrap();
        let numbers: Vec<_> = found.lines.iter().map(|l| l.number).collect();
        assert_eq!((found.hits, numbers), (2, vec![401, 802]));
    }
}
