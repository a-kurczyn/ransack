//! Archives split over several files.
//!
//! RAR names its volumes `name.part1.rar`, `name.part2.rar`, ... or `name.rar`,
//! `name.r00`, ...; the library that reads it joins them. Everything else is cut
//! into `name.ext.001`, `name.ext.002`, ..., which only needs reading in order.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use rars::volume_name::{self, VolumeNaming};

use crate::search::open;

/// What a file is to a set of volumes.
#[derive(Debug, PartialEq)]
pub enum Volumes {
    /// The files to read, in order. A file that is not split is a set of one.
    Set(Vec<PathBuf>),
    /// A later piece, read along with the first.
    Later,
    /// A later piece of a set whose first one is not there.
    Orphan,
}

/// Works out the set that `path` belongs to. `name` is the archive's name
/// without any `.001` suffix, as returned by [`archive_name`].
pub fn volumes(path: &Path, name: &str) -> Volumes {
    let numbered = name.len() < path.file_name().map_or(0, |n| n.len());
    if numbered {
        let number = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let width = number.len();
        let piece = |i: usize| path.with_extension(format!("{i:0width$}"));
        return match number.parse::<usize>() {
            Ok(1) => Volumes::Set(
                (1..)
                    .map(piece)
                    .take_while(|p| p.is_file())
                    .collect::<Vec<_>>(),
            ),
            // Reported once, not for every piece.
            Ok(2) if !piece(1).is_file() => Volumes::Orphan,
            _ => Volumes::Later,
        };
    }

    let alone = || Volumes::Set(vec![path.to_path_buf()]);
    let Some(volume) = volume_name::parse(path).filter(|v| !v.self_extracting) else {
        return alone();
    };
    let following = |first: &Path, next: &dyn Fn(usize) -> Option<PathBuf>| {
        let mut set = vec![first.to_path_buf()];
        set.extend((1..).map_while(next).take_while(|p| p.is_file()));
        Volumes::Set(set)
    };
    match (volume.naming, volume.index) {
        (VolumeNaming::Part, Some(0)) => {
            following(path, &|i| volume_name::part_style(path, i, volume.width))
        }
        (VolumeNaming::Old, Some(0)) => following(path, &|i| volume_name::old_style(path, i)),
        (VolumeNaming::Part, Some(i)) => {
            match volume_name::part_style(path, 0, volume.width) {
                Some(first) if first.is_file() => Volumes::Later,
                // Without the first, only the second speaks up.
                _ if i == 1 => Volumes::Orphan,
                _ => Volumes::Later,
            }
        }
        (VolumeNaming::Old, Some(i)) => {
            let first = |e: &&str| path.with_extension(e).is_file();
            if i == 1 && !["rar", "RAR", "Rar"].iter().any(first) {
                Volumes::Orphan
            } else {
                Volumes::Later
            }
        }
        _ => alone(),
    }
}

/// The name that says what kind of archive `file_name` is: `a.7z` for
/// `a.7z.001`. RAR's own `.r00` volumes are reported as `.rar`.
pub fn archive_name(file_name: &str) -> String {
    if let Some((stem, number)) = file_name.rsplit_once('.') {
        if number.len() >= 3 && number.bytes().all(|b| b.is_ascii_digit()) {
            return stem.to_owned();
        }
        // `.r00`, the second file of an old-style RAR set.
        if number.eq_ignore_ascii_case("r00") {
            return format!("{stem}.rar");
        }
    }
    file_name.to_owned()
}

/// Several files read as one.
pub struct Joined {
    /// Each file with where it starts in the whole.
    parts: Vec<(u64, File)>,
    length: u64,
    position: u64,
}

impl Joined {
    pub fn open(paths: &[PathBuf]) -> io::Result<Self> {
        let mut parts = Vec::with_capacity(paths.len());
        let mut length = 0;
        for path in paths {
            let file = open(path)?;
            let size = file.metadata()?.len();
            parts.push((length, file));
            length += size;
        }
        Ok(Self {
            parts,
            length,
            position: 0,
        })
    }
}

impl Read for Joined {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.length {
            return Ok(0);
        }
        // The last part starting at or before the position.
        let at = self.parts.partition_point(|p| p.0 <= self.position) - 1;
        let end = self.parts.get(at + 1).map_or(self.length, |p| p.0);
        let (start, file) = &mut self.parts[at];
        let most = buffer.len().min((end - self.position) as usize);
        file.seek(SeekFrom::Start(self.position - *start))?;
        let read = file.read(&mut buffer[..most])?;
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for Joined {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let (from, by) = match to {
            SeekFrom::Start(p) => (p, 0),
            SeekFrom::End(by) => (self.length, by),
            SeekFrom::Current(by) => (self.position, by),
        };
        self.position = from
            .checked_add_signed(by)
            .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}
