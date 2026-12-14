//! End-to-end searches over a temporary tree.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

use ransack::matcher::Matcher;
use ransack::search::{Found, Query, spawn};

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
        ..Query::default()
    }
}

fn name(pattern: &str) -> Option<Matcher> {
    Some(Matcher::name(pattern, true, false).unwrap())
}

fn content(pattern: &str) -> Option<Matcher> {
    Some(Matcher::content(pattern, true, false).unwrap())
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
    q.modified_from = Some(at(200));
    q.modified_until = Some(at(300));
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
    assert_eq!(handle.results.iter().count(), 1);
    assert_eq!(
        handle
            .shared
            .errors
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );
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
