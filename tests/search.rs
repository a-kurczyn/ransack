//! End-to-end searches over a temporary tree.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use ransack::matcher::{Matcher, Syntax};
use ransack::ownership::{PermissionMatch, Permissions};
use ransack::search::{DateRange, Found, MAX_DEPTH, Query, Selection, details, spawn};

fn write(root: &Path, name: &str, data: &[u8]) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in entries {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn tar_gz_bytes(name: &str, data: &[u8]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(1_000_000);
    tar.append_data(&mut header, name, data).unwrap();
    tar.into_inner().unwrap().finish().unwrap()
}

fn query(root: &Path) -> Query {
    Query {
        root: root.to_owned(),
        subfolders: true,
        documents: true,
        ..Query::default()
    }
}

fn name(pattern: &str) -> Option<Matcher> {
    Some(Matcher::name(pattern, true, Syntax::Plain).unwrap())
}

fn content(pattern: &str) -> Option<Matcher> {
    Some(Matcher::content(pattern, true, Syntax::Plain).unwrap())
}

/// Runs a query and returns results as sorted "path[!member]" strings.
fn run(q: Query) -> Vec<String> {
    let root = q.root.canonicalize().unwrap();
    let handle = spawn(q);
    let mut out: Vec<String> = handle
        .results
        .iter()
        .map(|f: Found| {
            let path = f.path.strip_prefix(&root).unwrap().display().to_string();
            match f.member {
                Some(m) => format!("{path}!{m}"),
                None => path,
            }
        })
        .collect();
    out.sort();
    out
}

fn tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "report.txt", b"the needle is here\n");
    write(root, "sub/Report2.log", b"nothing\n");
    write(root, "sub/deep/.hidden_report", b"NEEDLE\n");
    write(root, "sub/blob.bin", b"needle\0needle");
    write(
        root,
        "doc.docx",
        &zip_bytes(&[(
            "word/document.xml",
            b"<w:document><w:body><w:p><w:r><w:t>a nee</w:t></w:r><w:r><w:t>dle &amp; thread</w:t></w:r></w:p></w:body></w:document>",
        )]),
    );
    write(
        root,
        "sheet.xlsx",
        &zip_bytes(&[
            ("xl/sharedStrings.xml", b"<sst><si><t>haystack</t></si><si><t>needle</t></si></sst>".as_slice()),
            ("xl/worksheets/sheet1.xml", b"<worksheet><sheetData><row><c t=\"s\"><v>1</v></c><c><v>42</v></c></row></sheetData></worksheet>"),
        ]),
    );
    write(
        root,
        "text.odt",
        &zip_bytes(&[(
            "content.xml",
            b"<office:document-content><text:p>one <text:span>needle</text:span></text:p></office:document-content>",
        )]),
    );
    write(
        root,
        "pack.zip",
        &zip_bytes(&[("inner/report.md", b"needle")]),
    );
    write(
        root,
        "pack.tar.gz",
        &tar_gz_bytes("old/report.cfg", b"needle"),
    );
    dir
}

#[test]
fn name_only() {
    let dir = tree();
    let mut q = query(dir.path());
    q.name = name("report");
    assert_eq!(
        run(q),
        ["report.txt", "sub/Report2.log", "sub/deep/.hidden_report"]
    );
}

#[test]
fn content_reads_text_and_documents_but_not_binaries() {
    let dir = tree();
    let mut q = query(dir.path());
    q.content = content("needle");
    assert_eq!(
        run(q),
        [
            "doc.docx",
            "report.txt",
            "sheet.xlsx",
            "sub/deep/.hidden_report",
            "text.odt"
        ]
    );
}

#[test]
fn name_and_content_combine() {
    let dir = tree();
    let mut q = query(dir.path());
    q.name = name("report");
    q.content = content("needle");
    assert_eq!(run(q), ["report.txt", "sub/deep/.hidden_report"]);
}

#[test]
fn archives_only_when_asked() {
    let dir = tree();
    let mut q = query(dir.path());
    q.name = name("report.*");
    q.content = content("needle");
    q.archives = true;
    assert_eq!(
        run(q),
        [
            "pack.tar.gz!old/report.cfg",
            "pack.zip!inner/report.md",
            "report.txt"
        ]
    );
}

#[test]
fn without_subfolders() {
    let dir = tree();
    let mut q = query(dir.path());
    q.name = name("report");
    q.subfolders = false;
    assert_eq!(run(q), ["report.txt"]);
}

#[test]
fn size_bounds_are_inclusive() {
    let dir = tempfile::tempdir().unwrap();
    for n in [1, 5, 10] {
        write(dir.path(), &format!("f{n}"), &vec![b'a'; n]);
    }
    let mut q = query(dir.path());
    q.min_size = Some(5);
    q.max_size = Some(10);
    assert_eq!(run(q), ["f10", "f5"]);
}

#[test]
fn modified_range() {
    let dir = tempfile::tempdir().unwrap();
    let at = |secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    for secs in [100, 200, 300] {
        write(dir.path(), &format!("t{secs}"), b"x");
        let file = fs::File::options()
            .write(true)
            .open(dir.path().join(format!("t{secs}")))
            .unwrap();
        file.set_modified(at(secs)).unwrap();
    }
    let mut q = query(dir.path());
    q.modified = DateRange {
        from: Some(at(200)),
        until: Some(at(300)),
    };
    assert_eq!(run(q), ["t200"]);
}

#[test]
fn broken_documents_are_counted_not_fatal() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "bad.pdf", b"%PDF-1.4 garbage");
    write(dir.path(), "bad.docx", b"not a zip");
    write(dir.path(), "good.txt", b"needle");
    let mut q = query(dir.path());
    q.content = content("needle");
    let handle = spawn(q);
    let results: Vec<Found> = handle.results.iter().collect();
    let mut unreadable: Vec<_> = results
        .iter()
        .filter(|f| f.error.is_some())
        .map(|f| f.path.file_name().unwrap().to_str().unwrap())
        .collect();
    unreadable.sort();
    assert_eq!(unreadable, ["bad.docx", "bad.pdf"]);
    assert_eq!(results.len(), 3);
    assert_eq!(
        handle
            .shared
            .errors
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );
}

#[test]
fn files_ruled_out_by_name_are_counted_and_archives_still_opened() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "keep.txt", b"x");
    write(dir.path(), "other.log", b"x");
    write(
        dir.path(),
        "pack.zip",
        &zip_bytes(&[("inside.txt", b"x"), ("inside.log", b"x")]),
    );
    write(dir.path(), "bad.zip", b"not a zip");
    let mut q = query(dir.path());
    q.name = name(".txt");
    assert_eq!(run(q.clone()), ["keep.txt"]);
    let handle = spawn(q.clone());
    assert_eq!(handle.results.iter().count(), 1);
    assert_eq!(handle.shared.checked.load(Ordering::Relaxed), 4);

    q.archives = true;
    let handle = spawn(q);
    let results: Vec<Found> = handle.results.iter().collect();
    let members: Vec<_> = results.iter().filter_map(|f| f.member.as_deref()).collect();
    assert_eq!(members, ["inside.txt"]);
    let unreadable: Vec<_> = results.iter().filter(|f| f.error.is_some()).collect();
    assert_eq!(unreadable.len(), 1);
    assert!(unreadable[0].path.ends_with("bad.zip"));
    assert_eq!(unreadable[0].size, 9);
}

#[test]
fn stop_ends_a_paused_search() {
    let dir = tree();
    let handle = spawn(query(dir.path()));
    handle.shared.set_paused(true);
    handle.shared.stop();
    // The channel closes only once every worker has exited.
    let _ = handle.results.iter().count();
}

#[test]
fn access_and_creation_ranges() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "old", b"x");
    write(dir.path(), "new", b"x");
    let file = fs::File::options()
        .write(true)
        .open(dir.path().join("old"))
        .unwrap();
    let times = fs::FileTimes::new().set_accessed(SystemTime::UNIX_EPOCH);
    file.set_times(times).unwrap();
    let recent = Some(SystemTime::now() - Duration::from_secs(3600));
    let mut q = query(dir.path());
    q.accessed.from = recent;
    assert_eq!(run(q), ["new"]);
    // Creation time cannot be set, and not every filesystem records it.
    if fs::metadata(dir.path().join("old"))
        .unwrap()
        .created()
        .is_ok()
    {
        let mut q = query(dir.path());
        q.created.until = recent;
        assert!(run(q).is_empty());
    }
}

#[test]
fn documents_can_be_left_out() {
    let dir = tree();
    let mut q = query(dir.path());
    q.content = content("needle");
    q.documents = false;
    assert_eq!(run(q), ["report.txt", "sub/deep/.hidden_report"]);
}

#[test]
fn boolean_search() {
    let dir = tree();
    let mut q = query(dir.path());
    q.name = Some(Matcher::name("report NOT *.log", true, Syntax::Boolean).unwrap());
    q.content = Some(Matcher::content("needle AND NOT here", true, Syntax::Boolean).unwrap());
    assert_eq!(run(q), ["sub/deep/.hidden_report"]);
}

#[test]
fn owner_group_and_permissions() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    for (name, mode) in [("plain", 0o644), ("script", 0o755)] {
        write(dir.path(), name, b"x");
        let permissions = fs::Permissions::from_mode(mode);
        fs::set_permissions(dir.path().join(name), permissions).unwrap();
    }
    let me = fs::metadata(dir.path().join("plain")).unwrap();
    let with = |change: &dyn Fn(&mut Query)| {
        let mut q = query(dir.path());
        change(&mut q);
        run(q)
    };
    assert_eq!(with(&|q| q.owner = Some(me.uid())), ["plain", "script"]);
    assert!(with(&|q| q.owner = Some(me.uid() + 1)).is_empty());
    assert_eq!(with(&|q| q.group = Some(me.gid())), ["plain", "script"]);
    assert!(with(&|q| q.group = Some(me.gid() + 1)).is_empty());
    let executable = Permissions {
        bits: 0o111,
        kind: PermissionMatch::AnyOf,
    };
    assert_eq!(with(&|q| q.permissions = Some(executable)), ["script"]);
}

#[test]
fn archive_members_keep_their_attributes() {
    let dir = tree();
    let mut q = query(dir.path());
    q.name = name("report.cfg");
    q.archives = true;
    q.permissions = Some(Permissions {
        bits: 0o644,
        kind: PermissionMatch::Exactly,
    });
    q.owner = Some(0);
    // The fixture's tar header leaves the owner blank, which is not a match.
    assert!(run(q.clone()).is_empty());
    q.owner = None;
    assert_eq!(run(q), ["pack.tar.gz!old/report.cfg"]);
}

#[test]
fn results_carry_all_three_times() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "f", b"x");
    let found: Vec<Found> = spawn(query(dir.path())).results.iter().collect();
    let meta = fs::metadata(dir.path().join("f")).unwrap();
    assert_eq!(found[0].modified, meta.modified().ok());
    assert_eq!(found[0].created, meta.created().ok());
    assert_eq!(found[0].accessed, meta.accessed().ok());
}

fn within(entries: &[(&Path, Option<&str>)]) -> Query {
    let selection = Selection::new(entries.iter().copied());
    Query {
        selection: Some(Arc::new(selection)),
        ..Query::default()
    }
}

#[test]
fn a_selection_limits_the_search_to_its_files() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        write(dir.path(), name, b"needle");
    }
    let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    let gone = dir.path().join("gone.txt");
    let query = Query {
        content: Some(Matcher::content("needle", false, Syntax::Plain).unwrap()),
        ..within(&[(&a, None), (&b, None), (&a, None), (&gone, None)])
    };
    assert_eq!(query.selection.as_ref().unwrap().len(), 3);
    let handle = spawn(query);
    let mut found: Vec<Found> = handle.results.iter().collect();
    found.sort_by(|x, y| x.path.cmp(&y.path));
    let listed: Vec<_> = found.iter().map(|f| (&f.path, f.error.is_some())).collect();
    assert_eq!(listed, [(&a, false), (&b, false), (&gone, true)]);
    assert!(handle.shared.is_finished() || handle.results.recv().is_err());
}

#[test]
fn a_selected_archive_member_is_searched_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    for name in ["one.txt", "two.txt"] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"needle").unwrap();
    }
    zip.finish().unwrap();

    // Picked from the results, so searched even with "Archives" off.
    let query = within(&[(&path, Some("two.txt"))]);
    let found: Vec<Found> = spawn(query).results.iter().collect();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].member.as_deref(), Some("two.txt"));
}

#[test]
fn several_folders_are_searched_without_repeats() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a/one", b"x");
    write(dir.path(), "a/deep/two", b"x");
    write(dir.path(), "b/three", b"x");
    write(dir.path(), "c/four", b"x");
    let names = |query: Query| {
        let mut names: Vec<_> = spawn(query)
            .results
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let both = |subfolders| Query {
        more_roots: vec![
            dir.path().join("b"),
            dir.path().join("a/deep"),
            dir.path().join("a"),
        ],
        subfolders,
        ..query(&dir.path().join("a"))
    };
    assert_eq!(names(both(true)), ["one", "three", "two"]);
    // Without subfolders a nested folder is not covered by its parent.
    assert_eq!(names(both(false)), ["one", "three", "two"]);

    // A parent, its child, the same folder twice and a link to it.
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(dir.path().join("a"), &link).unwrap();
    let overlapping = Query {
        more_roots: vec![
            dir.path().join("a"),
            dir.path().join("a/deep"),
            dir.path().into(),
            link,
        ],
        ..query(dir.path())
    };
    let handle = spawn(overlapping);
    assert_eq!(handle.results.iter().count(), 4);
    assert_eq!(handle.shared.checked.load(Ordering::Relaxed), 4);
}

#[test]
fn binaries_and_hex_searches() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "tool.bin", b"\0\x1b\xff\xdb\0version needle\0");
    write(dir.path(), "note.txt", b"needle");
    let count = |pattern: &str, syntax, binaries| {
        let query = Query {
            content: Some(Matcher::content(pattern, false, syntax).unwrap()),
            binaries,
            ..query(dir.path())
        };
        spawn(query).results.iter().count()
    };
    assert_eq!(count("needle", Syntax::Plain, false), 1);
    assert_eq!(count("needle", Syntax::Plain, true), 2);
    // Bytes are searched whether or not "Binaries" is on.
    assert_eq!(count("x1BFFDB", Syntax::Hex, false), 1);
}

fn archived(dir: &Path, pattern: &str) -> Query {
    Query {
        content: Some(Matcher::content(pattern, false, Syntax::Plain).unwrap()),
        archives: true,
        ..query(dir)
    }
}

fn members(found: &[Found]) -> Vec<&str> {
    let mut names: Vec<_> = found.iter().filter_map(|f| f.member.as_deref()).collect();
    names.sort_unstable();
    names
}

#[test]
fn archives_inside_archives_are_opened() {
    let dir = tempfile::tempdir().unwrap();
    let inner = zip_bytes(&[("deep/note.txt", b"needle")]);
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(inner.len() as u64);
    header.set_mode(0o644);
    tar.append_data(&mut header, "inner.zip", &inner[..])
        .unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), Default::default());
    gz.write_all(&tar.into_inner().unwrap()).unwrap();
    let middle = gz.finish().unwrap();
    write(
        dir.path(),
        "outer.zip",
        &zip_bytes(&[("middle.tar.gz", &middle)]),
    );

    let path = "middle.tar.gz/inner.zip/deep/note.txt";
    let found: Vec<Found> = spawn(archived(dir.path(), "needle"))
        .results
        .iter()
        .collect();
    assert!(members(&found).contains(&path), "{:?}", members(&found));

    // Picking that one result later finds it again, and nothing else.
    let outer = dir.path().join("outer.zip");
    let query = Query {
        content: Some(Matcher::content("needle", false, Syntax::Plain).unwrap()),
        ..within(&[(&outer, Some(path))])
    };
    let found: Vec<Found> = spawn(query).results.iter().collect();
    assert_eq!(members(&found), [path]);
}

#[test]
fn very_deep_nesting_stops_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let mut data = zip_bytes(&[("bottom.txt", b"needle")]);
    for _ in 0..MAX_DEPTH {
        data = zip_bytes(&[("again.zip", &data)]);
    }
    write(dir.path(), "deep.zip", &data);
    let handle = spawn(Query {
        name: Some(Matcher::name("bottom", false, Syntax::Plain).unwrap()),
        archives: true,
        ..query(dir.path())
    });
    let found: Vec<Found> = handle.results.iter().collect();
    assert_eq!(found.len(), 1);
    assert!(found[0].error.as_deref().unwrap().contains("deep"));
}

#[test]
fn every_archive_type_is_searched() {
    use rars::{ArchiveVersion, Builder};
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};

    let dir = tempfile::tempdir().unwrap();
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(6);
    header.set_mode(0o644);
    tar.append_data(&mut header, "note.txt", &b"needle"[..])
        .unwrap();
    let tar = tar.into_inner().unwrap();

    let mut xz = lzma_rust2::XzWriter::new(Vec::new(), Default::default()).unwrap();
    xz.write_all(&tar).unwrap();
    write(dir.path(), "a.tar.xz", &xz.finish().unwrap());
    let mut bz = bzip2::write::BzEncoder::new(Vec::new(), Default::default());
    bz.write_all(&tar).unwrap();
    write(dir.path(), "a.tbz2", &bz.finish().unwrap());
    // Two frames, as parallel compressors write them.
    let (head, tail) = tar.split_at(600);
    let mut zst = zstd::encode_all(head, 1).unwrap();
    zst.extend(zstd::encode_all(tail, 1).unwrap());
    write(dir.path(), "a.tar.zst", &zst);

    let mut seven = ArchiveWriter::new(std::io::Cursor::new(Vec::new())).unwrap();
    for name in ["sub/one.txt", "sub/two.txt"] {
        seven
            .push_archive_entry(ArchiveEntry::new_file(name), Some(&b"needle"[..]))
            .unwrap();
    }
    let seven = seven.finish().unwrap().into_inner();
    write(dir.path(), "a.7z", &seven);

    for (file, solid) in [("plain.rar", false), ("solid.rar", true)] {
        let mut rar = Builder::new(ArchiveVersion::Rar50).solid(solid);
        for name in ["one.txt", "two.txt"] {
            let data = b"needle needle needle".to_vec();
            rar.add_bytes(name.into(), data, None, None).unwrap();
        }
        write(dir.path(), file, &rar.to_bytes().unwrap());
    }
    // A RAR inside a zip inside nothing else: every reader works nested too.
    let rar = fs::read(dir.path().join("plain.rar")).unwrap();
    write(
        dir.path(),
        "nest.zip",
        &zip_bytes(&[("in.rar", &rar), ("in.7z", &seven)]),
    );

    let found: Vec<Found> = spawn(archived(dir.path(), "needle"))
        .results
        .iter()
        .collect();
    let mut got: Vec<String> = found
        .iter()
        .filter_map(|f| {
            assert_eq!(f.error, None, "{}", f.path.display());
            let file = f.path.file_name().unwrap().to_string_lossy();
            Some(format!("{file}:{}", f.member.as_deref()?))
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            "a.7z:sub/one.txt",
            "a.7z:sub/two.txt",
            "a.tar.xz:note.txt",
            "a.tar.zst:note.txt",
            "a.tbz2:note.txt",
            "nest.zip:in.7z/sub/one.txt",
            "nest.zip:in.7z/sub/two.txt",
            "nest.zip:in.rar/one.txt",
            "nest.zip:in.rar/two.txt",
            "plain.rar:one.txt",
            "plain.rar:two.txt",
            "solid.rar:one.txt",
            "solid.rar:two.txt",
        ]
    );
}

#[test]
fn a_damaged_archive_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "bad.rar",
        b"Rar!\x1a\x07\x01\x00garbage garbage",
    );
    write(dir.path(), "bad.7z", b"7z\xbc\xaf\x27\x1cgarbage garbage");
    let found: Vec<Found> = spawn(archived(dir.path(), "needle"))
        .results
        .iter()
        .collect();
    assert_eq!(found.iter().filter(|f| f.error.is_some()).count(), 2);
}

/// Data that does not compress, so that it really is spread over volumes.
fn noise(seed: u32, length: usize) -> Vec<u8> {
    let mut x = seed;
    (0..length)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            b'a' + (x % 26) as u8
        })
        .collect()
}

fn rar_set(first: &Path, version: rars::ArchiveVersion, solid: bool) -> Vec<std::path::PathBuf> {
    let mut rar = rars::Builder::new(version)
        .store(!solid)
        .solid(solid)
        .volume_size(Some(2000));
    for (name, seed) in [("one.txt", 1), ("two.txt", 2)] {
        let mut data = noise(seed, 5000);
        data.extend_from_slice(b"\nNEEDLE\n");
        rar.add_bytes(name.into(), data, None, None).unwrap();
    }
    rar.write_volumes_to_path(first, false, &Default::default(), None)
        .unwrap()
}

/// Cuts `data` into `name.001`, `name.002`, ...
fn split(dir: &Path, name: &str, data: &[u8]) {
    for (i, piece) in data.chunks(data.len() / 3 + 1).enumerate() {
        write(dir, &format!("{name}.{:03}", i + 1), piece);
    }
}

#[test]
fn volume_sets_are_read_as_one_archive() {
    use rars::ArchiveVersion::{Rar40, Rar50};

    let dir = tempfile::tempdir().unwrap();
    let parts = rar_set(&dir.path().join("new.part1.rar"), Rar50, false);
    assert!(parts.len() > 3, "{parts:?}");
    rar_set(&dir.path().join("old.rar"), Rar40, false);
    assert!(dir.path().join("old.r00").is_file());
    rar_set(&dir.path().join("solid.part1.rar"), Rar50, true);

    let mut zip = Vec::new();
    zip.extend(zip_bytes(&[("in.txt", b"NEEDLE")]));
    split(dir.path(), "cut.zip", &zip);
    let mut seven = sevenz_rust2::ArchiveWriter::new(std::io::Cursor::new(Vec::new())).unwrap();
    seven
        .push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("in.txt"),
            Some(&b"NEEDLE"[..]),
        )
        .unwrap();
    split(dir.path(), "cut.7z", &seven.finish().unwrap().into_inner());

    let found: Vec<Found> = spawn(archived(dir.path(), "NEEDLE"))
        .results
        .iter()
        .collect();
    let mut got: Vec<String> = found
        .iter()
        .filter_map(|f| {
            assert_eq!(f.error, None, "{}", f.path.display());
            let file = f.path.file_name().unwrap().to_string_lossy();
            Some(format!("{file}:{}", f.member.as_deref()?))
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            "cut.7z.001:in.txt",
            "cut.zip.001:in.txt",
            "new.part01.rar:one.txt",
            "new.part01.rar:two.txt",
            "old.rar:one.txt",
            "old.rar:two.txt",
            "solid.part01.rar:one.txt",
            "solid.part01.rar:two.txt",
        ]
    );

    // A picked result is found again through its first volume.
    let first = parts[0].clone();
    let query = Query {
        content: Some(Matcher::content("NEEDLE", false, Syntax::Plain).unwrap()),
        ..within(&[(&first, Some("two.txt"))])
    };
    let found: Vec<Found> = spawn(query).results.iter().collect();
    assert_eq!(members(&found), ["two.txt"]);
}

#[test]
fn a_missing_volume_is_reported_once() {
    let dir = tempfile::tempdir().unwrap();
    let errors = |dir: &Path| -> Vec<String> {
        spawn(archived(dir, "NEEDLE"))
            .results
            .iter()
            .filter_map(|f| f.error)
            .collect()
    };

    let parts = rar_set(
        &dir.path().join("a.part1.rar"),
        rars::ArchiveVersion::Rar50,
        false,
    );
    fs::remove_file(parts.last().unwrap()).unwrap();
    let got = errors(dir.path());
    assert!(got.len() == 1 && got[0].contains("missing"), "{got:?}");

    // Upper case names are one set too, not an orphan and a first volume.
    let upper = tempfile::tempdir().unwrap();
    rar_set(
        &upper.path().join("B.RAR"),
        rars::ArchiveVersion::Rar40,
        false,
    );
    assert!(upper.path().join("B.R00").is_file());
    assert_eq!(errors(upper.path()), Vec::<String>::new());

    fs::remove_file(&parts[0]).unwrap();
    let got = errors(dir.path());
    assert_eq!(got, ["the first volume of this set is missing"]);
}

#[test]
fn the_unpack_limit_can_be_set() {
    let dir = tempfile::tempdir().unwrap();
    let inner = zip_bytes(&[("in.txt", b"NEEDLE")]);
    write(
        dir.path(),
        "outer.zip",
        &zip_bytes(&[("inner.zip", &inner)]),
    );
    let mut rar = rars::Builder::new(rars::ArchiveVersion::Rar50).solid(true);
    for (name, size) in [("big.txt", 5000), ("small.txt", 10)] {
        let mut data = noise(7, size);
        data.extend_from_slice(b"\nNEEDLE\n");
        rar.add_bytes(name.into(), data, None, None).unwrap();
    }
    write(dir.path(), "solid.rar", &rar.to_bytes().unwrap());

    let query = Query {
        unpack_limit: Some(100),
        ..archived(dir.path(), "NEEDLE")
    };
    let found: Vec<Found> = spawn(query).results.iter().collect();
    let refused: Vec<_> = found.iter().filter(|f| f.error.is_some()).collect();
    assert_eq!(refused.len(), 2, "{refused:?}");
    assert!(
        refused
            .iter()
            .all(|f| f.error.as_ref().unwrap().contains("limit"))
    );
    // What comes after the oversized member is still searched.
    assert!(
        found
            .iter()
            .any(|f| f.member.as_deref() == Some("small.txt"))
    );
}

/// Every result of a query, by name and member.
fn all(q: &Query) -> Vec<Found> {
    let mut found: Vec<Found> = spawn(q.clone()).results.iter().collect();
    found.sort_by(|a, b| (&a.path, &a.member).cmp(&(&b.path, &b.member)));
    found
}

#[test]
fn stopping_at_the_first_match_loses_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let late = [
        &b"nothing\r\n".repeat(30_000)[..],
        b"a needle\r\n",
        &b"filler\n".repeat(30_000),
        b"caf\xE9 needle needle\n",
    ]
    .concat();
    write(dir.path(), "late.txt", &late);
    write(dir.path(), "bom.txt", b"\xEF\xBB\xBFx\nneedle\nx\nneedle");
    write(dir.path(), "none.txt", b"nothing here\n");

    for syntax in [Syntax::Plain, Syntax::Regex] {
        let mut q = query(dir.path());
        q.content = Some(Matcher::content("needle", true, syntax).unwrap());
        let full = all(&q);
        q.first_only = true;
        let first = all(&q);
        assert_eq!(first.len(), full.len());
        for (first, full) in first.iter().zip(&full) {
            assert!(first.partial.is_some());
            assert!(first.lines.is_empty());
            let found: Vec<Found> = details(&q, first).results.iter().collect();
            assert_eq!(found[0].hits, full.hits, "{:?}", full.path);
            assert_eq!(found[0].lines, full.lines, "{:?}", full.path);
        }
    }
}

#[test]
fn what_cannot_be_resumed_is_read_in_full() {
    let dir = tempfile::tempdir().unwrap();
    let zipped = zip_bytes(&[("in.txt", b"needle\nneedle\n")]);
    write(dir.path(), "box.zip", &zipped);
    let wide: Vec<u8> = "\u{feff}needle\nneedle\n"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    write(dir.path(), "wide.txt", &wide);
    write(dir.path(), "data.bin", b"\0needle\0needle\0");
    let docx = zip_bytes(&[(
        "word/document.xml",
        b"<w:document><w:p><w:t>needle needle</w:t></w:p></w:document>",
    )]);
    write(dir.path(), "letter.docx", &docx);

    let mut q = query(dir.path());
    q.content = content("needle");
    q.archives = true;
    q.binaries = true;
    q.first_only = true;
    let found = all(&q);
    for name in ["in.txt", "wide.txt", "data.bin", "letter.docx"] {
        let one = found
            .iter()
            .find(|f| f.member.as_deref() == Some(name) || f.path.ends_with(name))
            .unwrap_or_else(|| panic!("{name} not found"));
        assert!(one.partial.is_none(), "{name}");
        assert_eq!(one.hits, 2, "{name}");
    }
}

#[test]
fn a_file_changed_since_the_search_is_read_from_the_start() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.txt", b"one\ntwo\nneedle\n");
    let mut q = query(dir.path());
    q.content = content("needle");
    q.first_only = true;
    let first = all(&q).remove(0);
    write(dir.path(), "a.txt", b"needle\nlonger than before\n");
    let found: Vec<Found> = details(&q, &first).results.iter().collect();
    assert_eq!((found[0].hits, found[0].lines[0].number), (1, 1));
}

#[test]
fn boolean_searches_are_read_in_full() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.txt", b"needle\nthread\n");
    write(dir.path(), "b.txt", b"needle\nneedle\n");
    let mut q = query(dir.path());
    q.content = Some(Matcher::content("needle NOT thread", true, Syntax::Boolean).unwrap());
    q.first_only = true;
    let found = all(&q);
    assert_eq!(found.len(), 1);
    assert!(found[0].partial.is_none());
    assert_eq!(found[0].hits, 2);
}

/// Which files of `files` match, and how many hits each has.
fn word_hits(
    pattern: &str,
    ignore_case: bool,
    syntax: Syntax,
    files: &[(&str, &[u8])],
) -> Vec<(String, u64)> {
    let dir = tempfile::tempdir().unwrap();
    for (name, contents) in files {
        std::fs::write(dir.path().join(name), contents).unwrap();
    }
    let handle = ransack::search::spawn(Query {
        root: dir.path().into(),
        subfolders: true,
        content: Some(Matcher::whole_words(pattern, ignore_case, syntax).unwrap()),
        ..Query::default()
    });
    let mut found: Vec<_> = handle
        .results
        .iter()
        .map(|f| {
            (
                f.path.file_name().unwrap().to_string_lossy().into_owned(),
                f.hits,
            )
        })
        .collect();
    found.sort();
    found
}

#[test]
fn whole_words_only() {
    let files: &[(&str, &[u8])] = &[
        ("yes", b"cat\n(cat) cat. CAT-nap\nthe cat"),
        ("no", b"concat cats cat_ cat9 _cat"),
        ("accent-after", "cat\u{e9}".as_bytes()),
        ("latin-1", b"cat\xe9 and caf\xe9 cat"),
    ];
    let found = word_hits("cat", true, Syntax::Plain, files);
    assert_eq!(found, [("latin-1".to_owned(), 1), ("yes".to_owned(), 5)]);
    let found = word_hits("cat", false, Syntax::Plain, files);
    assert_eq!(found, [("latin-1".to_owned(), 1), ("yes".to_owned(), 4)]);
}

#[test]
fn whole_words_with_accents_in_both_encodings() {
    let files: &[(&str, &[u8])] = &[
        ("utf8", "un caf\u{e9} solo".as_bytes()),
        ("latin-1", b"un caf\xe9 solo"),
        ("longer", "cafeter\u{ed}a caf\u{e9}s".as_bytes()),
    ];
    let found = word_hits("caf\u{e9}", false, Syntax::Plain, files);
    assert_eq!(found, [("latin-1".to_owned(), 1), ("utf8".to_owned(), 1)]);
}

#[test]
fn whole_words_in_regular_expressions_and_boolean_terms() {
    let files: &[(&str, &[u8])] = &[
        ("a", b"int x; print(x); uint y"),
        ("b", b"print only"),
        ("c", b"int and long"),
    ];
    let found = word_hits("in.|long", false, Syntax::Regex, files);
    assert_eq!(found, [("a".to_owned(), 1), ("c".to_owned(), 2)]);
    // The excluded term is a whole word too: "a" has "uint", not "long".
    let found = word_hits("int NOT long", false, Syntax::Boolean, files);
    assert_eq!(found, [("a".to_owned(), 1)]);
}

fn folders_tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "FOTOS_ACTUALIZADO/a.jpg", b"x");
    write(root, "deep/er/fotos_actualizado/b.jpg", b"x");
    write(root, "deep/note.txt", b"needle");
    write(root, "empty_actualizado/.keep", b"");
    fs::create_dir_all(root.join("really_empty_actualizado")).unwrap();
    write(root, "actualizado.txt", b"hello");
    dir
}

#[test]
fn a_name_search_lists_matching_folders() {
    let dir = folders_tree();
    let found = run(Query {
        name: name("actualizado"),
        ..query(dir.path())
    });
    assert_eq!(
        found,
        [
            "FOTOS_ACTUALIZADO",
            "actualizado.txt",
            "deep/er/fotos_actualizado",
            "empty_actualizado",
            "really_empty_actualizado",
        ]
    );
}

#[test]
fn listed_folders_say_so_and_have_no_size_or_hits() {
    let dir = folders_tree();
    let handle = spawn(Query {
        name: name("FOTOS_ACTUALIZADO"),
        ..query(dir.path())
    });
    let mut all: Vec<Found> = handle.results.iter().collect();
    all.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|f| f.folder && f.size == 0 && f.hits == 0));
    assert!(all.iter().all(|f| f.partial.is_none() && f.error.is_none()));
    assert!(all.iter().all(|f| f.modified.is_some()));
    assert_eq!(handle.shared.found.load(Ordering::Relaxed), 2);
}

#[test]
fn wildcards_and_boolean_names_reach_folders() {
    let dir = folders_tree();
    let wild = run(Query {
        name: name("*_actualizado"),
        ..query(dir.path())
    });
    assert_eq!(
        wild,
        [
            "FOTOS_ACTUALIZADO",
            "deep/er/fotos_actualizado",
            "empty_actualizado",
            "really_empty_actualizado",
        ]
    );
    let boolean = run(Query {
        name: Some(Matcher::name("fotos AND NOT empty", true, Syntax::Boolean).unwrap()),
        ..query(dir.path())
    });
    assert_eq!(boolean, ["FOTOS_ACTUALIZADO", "deep/er/fotos_actualizado"]);
}

#[test]
fn the_folder_searched_is_not_listed_and_without_subfolders_only_its_children_are() {
    let dir = folders_tree();
    let root_name = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let all = run(Query {
        name: name(&root_name),
        ..query(dir.path())
    });
    assert!(all.is_empty(), "{all:?}");
    let top = run(Query {
        name: name("actualizado"),
        subfolders: false,
        ..query(dir.path())
    });
    assert_eq!(
        top,
        [
            "FOTOS_ACTUALIZADO",
            "actualizado.txt",
            "empty_actualizado",
            "really_empty_actualizado",
        ]
    );
}

#[test]
fn folders_are_not_listed_when_looking_for_text_or_with_a_size_limit() {
    let dir = folders_tree();
    let text = run(Query {
        name: name("deep"),
        content: content("needle"),
        ..query(dir.path())
    });
    assert!(text.is_empty(), "name 'deep' is on no file: {text:?}");
    let by_text = run(Query {
        content: content("needle"),
        ..query(dir.path())
    });
    assert_eq!(by_text, ["deep/note.txt"]);
    let sized = run(Query {
        name: name("actualizado"),
        min_size: Some(1),
        ..query(dir.path())
    });
    assert_eq!(sized, ["actualizado.txt"]);
}

#[test]
fn folders_obey_the_date_and_owner_filters() {
    let dir = folders_tree();
    let future = SystemTime::now() + Duration::from_secs(3600);
    let late = run(Query {
        name: name("actualizado"),
        modified: DateRange {
            from: Some(future),
            until: None,
        },
        ..query(dir.path())
    });
    assert!(late.is_empty(), "{late:?}");
    let other = run(Query {
        name: name("actualizado"),
        owner: Some(u32::MAX - 1),
        ..query(dir.path())
    });
    assert!(other.is_empty(), "{other:?}");
}

#[test]
fn a_folder_that_cannot_be_opened_is_still_reported_once() {
    use std::os::unix::fs::PermissionsExt;
    let dir = folders_tree();
    let locked = dir.path().join("locked_actualizado");
    fs::create_dir_all(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    // The superuser can open it all the same.
    if fs::read_dir(&locked).is_ok() {
        return;
    }
    let handle = spawn(Query {
        name: name("locked_actualizado"),
        ..query(dir.path())
    });
    let all: Vec<Found> = handle.results.iter().collect();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    // Once, in red.
    assert_eq!(all.len(), 1, "{all:?}");
    assert!(all[0].folder && all[0].error.is_some());
}

#[test]
fn a_locked_folder_is_reported_once_with_or_without_subfolders() {
    use std::os::unix::fs::PermissionsExt;
    for subfolders in [true, false] {
        let dir = folders_tree();
        let locked = dir.path().join("locked_actualizado");
        fs::create_dir_all(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        // The superuser can open it all the same.
        if fs::read_dir(&locked).is_ok() {
            return;
        }
        let handle = spawn(Query {
            name: name("locked_actualizado"),
            subfolders,
            ..query(dir.path())
        });
        let all: Vec<Found> = handle.results.iter().collect();
        let errors = handle.shared.errors.load(Ordering::Relaxed);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(all.len(), 1, "subfolders {subfolders}: {all:?}");
        assert!(
            all[0].folder && all[0].error.is_some(),
            "subfolders {subfolders}"
        );
        assert_eq!(errors, 1, "subfolders {subfolders}");
    }
}

fn mixed_tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "plain.txt", b"the needle\n");
    write(root, "program.bin", b"\0\0needle in a program\0\0");
    write(root, "notes.md", b"needle again\n");
    write(
        root,
        "doc.docx",
        &zip_bytes(&[(
            "word/document.xml",
            b"<w:document><w:body><w:p><w:r><w:t>a needle here</w:t></w:r></w:p></w:body></w:document>",
        )]),
    );
    write(
        root,
        "bundle.zip",
        &zip_bytes(&[
            ("inside.txt", b"needle in the bundle\n"),
            ("other.log", b"nothing\n"),
        ]),
    );
    write(
        root,
        "sub/second.tar.gz",
        &tar_gz_bytes("deep.txt", b"a needle in a tarball\n"),
    );
    dir
}

#[test]
fn other_files_can_be_left_out_to_search_only_documents_and_archives() {
    let dir = mixed_tree();
    let all = run(Query {
        content: content("needle"),
        archives: true,
        binaries: true,
        ..query(dir.path())
    });
    assert_eq!(
        all,
        [
            "bundle.zip!inside.txt",
            "doc.docx",
            "notes.md",
            "plain.txt",
            "program.bin",
            "sub/second.tar.gz!deep.txt",
        ]
    );
    let only = run(Query {
        content: content("needle"),
        archives: true,
        binaries: true,
        documents_and_archives_only: true,
        ..query(dir.path())
    });
    assert_eq!(
        only,
        [
            "bundle.zip!inside.txt",
            "doc.docx",
            "sub/second.tar.gz!deep.txt"
        ],
        "the text and binary files are not read; what is inside an archive still is"
    );
}

#[test]
fn leaving_other_files_out_leaves_documents_or_archives_alone_when_those_are_off() {
    let dir = mixed_tree();
    let documents = run(Query {
        content: content("needle"),
        documents_and_archives_only: true,
        ..query(dir.path())
    });
    assert_eq!(documents, ["doc.docx"]);
    let archives = run(Query {
        content: content("needle"),
        archives: true,
        documents: false,
        documents_and_archives_only: true,
        ..query(dir.path())
    });
    assert_eq!(
        archives,
        ["bundle.zip!inside.txt", "sub/second.tar.gz!deep.txt"]
    );
    let nothing = run(Query {
        content: content("needle"),
        documents: false,
        documents_and_archives_only: true,
        ..query(dir.path())
    });
    assert!(nothing.is_empty(), "{nothing:?}");
}

#[test]
fn leaving_other_files_out_does_not_change_a_search_by_name() {
    let dir = mixed_tree();
    let found = run(Query {
        name: name("*"),
        documents_and_archives_only: true,
        ..query(dir.path())
    });
    assert!(found.contains(&"plain.txt".to_owned()), "{found:?}");
    assert!(found.contains(&"program.bin".to_owned()), "{found:?}");
}

#[test]
fn leaving_other_files_out_applies_to_hex_searches_too() {
    let dir = mixed_tree();
    let hex = Some(Matcher::content("x6e6565646c65", true, Syntax::Hex).unwrap());
    let all = run(Query {
        content: hex.clone(),
        ..query(dir.path())
    });
    assert!(
        all.contains(&"plain.txt".to_owned()) && all.contains(&"program.bin".to_owned()),
        "{all:?}"
    );
    let only = run(Query {
        content: hex,
        documents_and_archives_only: true,
        ..query(dir.path())
    });
    assert!(
        !only.contains(&"plain.txt".to_owned()) && !only.contains(&"program.bin".to_owned()),
        "{only:?}"
    );
}

#[test]
fn leaving_other_files_out_applies_to_a_selection_as_well() {
    let dir = mixed_tree();
    let (plain, docx) = (dir.path().join("plain.txt"), dir.path().join("doc.docx"));
    let selection = Selection::new([(plain.as_path(), None), (docx.as_path(), None)]);
    let found = run(Query {
        content: content("needle"),
        selection: Some(Arc::new(selection)),
        documents_and_archives_only: true,
        ..query(dir.path())
    });
    assert_eq!(found, ["doc.docx"]);
}
