//! Plain text out of PDF, Office and OpenDocument files.

use crate::lang::{tr, trf};
use std::io::{Cursor, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};

use quick_xml::Reader;
use quick_xml::events::Event;
use zip::ZipArchive;

/// Largest document, or XML part inside one, that will be loaded into memory.
pub const MAX_DOCUMENT: u64 = 256 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Pdf,
    Docx,
    Xlsx,
    Pptx,
    OpenDocument,
}

pub fn kind(name: &str) -> Option<Kind> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "pdf" => Kind::Pdf,
        "docx" | "docm" => Kind::Docx,
        "xlsx" | "xlsm" => Kind::Xlsx,
        "pptx" | "pptm" => Kind::Pptx,
        "odt" | "ods" | "odp" => Kind::OpenDocument,
        _ => return None,
    })
}

/// Reads all of `reader`, refusing anything over [`MAX_DOCUMENT`].
pub fn read_limited(reader: impl Read) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    reader
        .take(MAX_DOCUMENT + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() as u64 > MAX_DOCUMENT {
        return Err(tr("ERR_DOCUMENT_TOO_LARGE"));
    }
    Ok(data)
}

pub fn text(kind: Kind, data: &[u8]) -> Result<String, String> {
    match kind {
        // pdf-extract panics on some malformed files.
        Kind::Pdf => catch_unwind(AssertUnwindSafe(|| {
            pdf_extract::extract_text_from_mem(data)
        }))
        .map_err(|_| tr("ERR_PDF"))?
        .map_err(|e| trf("ERR_PDF_DETAIL", &[&e.to_string()])),
        _ => office(kind, data),
    }
}

type Zip<'a> = ZipArchive<Cursor<&'a [u8]>>;

fn office(kind: Kind, data: &[u8]) -> Result<String, String> {
    let mut zip = ZipArchive::new(Cursor::new(data)).map_err(|e| e.to_string())?;
    let mut names: Vec<String> = zip
        .file_names()
        .filter_map(|n| Some(n.ok()?.into_owned()))
        .collect();
    names.sort_by_key(|n| (n.len(), n.clone()));
    let mut out = String::new();

    let shared = match kind {
        Kind::Xlsx if names.iter().any(|n| n == "xl/sharedStrings.xml") => {
            shared_strings(&part(&mut zip, "xl/sharedStrings.xml")?)?
        }
        _ => Vec::new(),
    };

    for name in &names {
        let wanted = name.ends_with(".xml")
            && match kind {
                Kind::Docx => {
                    name == "word/document.xml"
                        || [
                            "word/header",
                            "word/footer",
                            "word/footnotes",
                            "word/endnotes",
                            "word/comments",
                        ]
                        .iter()
                        .any(|p| name.starts_with(p))
                }
                Kind::Xlsx => name.starts_with("xl/worksheets/"),
                Kind::Pptx => {
                    name.starts_with("ppt/slides/slide") || name.starts_with("ppt/notesSlides/")
                }
                Kind::OpenDocument => name == "content.xml",
                Kind::Pdf => false,
            };
        if !wanted {
            continue;
        }
        let xml = part(&mut zip, name)?;
        if kind == Kind::Xlsx {
            sheet(&xml, &shared, &mut out)?;
        } else {
            paragraphs(&xml, &mut out)?;
        }
        if out.len() as u64 > MAX_DOCUMENT {
            return Err(tr("ERR_DOCUMENT_TOO_LARGE"));
        }
    }
    Ok(out)
}

fn part(zip: &mut Zip, name: &str) -> Result<String, String> {
    let file = zip.by_name(name).map_err(|e| e.to_string())?;
    String::from_utf8(read_limited(file)?).map_err(|e| e.to_string())
}

fn entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix('x') {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)?
        }
    })
}

/// Walks an XML document, calling `f` for every event.
fn walk(xml: &str, mut f: impl FnMut(Event)) -> Result<(), String> {
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Eof => return Ok(()),
            event => f(event),
        }
    }
}

/// Element name without its namespace prefix.
fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// Word, PowerPoint and OpenDocument: one output line per paragraph.
fn paragraphs(xml: &str, out: &mut String) -> Result<(), String> {
    // OOXML keeps text in `t` elements; OpenDocument puts it directly in `p`/`h`.
    let mut depth = 0usize;
    walk(xml, |event| match event {
        Event::Start(e) => {
            if matches!(local(e.name().as_ref()), "t" | "p" | "h") {
                depth += 1;
            }
        }
        Event::End(e) => match local(e.name().as_ref()) {
            "t" => depth = depth.saturating_sub(1),
            "p" | "h" => {
                depth = depth.saturating_sub(1);
                out.push('\n');
            }
            _ => {}
        },
        Event::Empty(e) => match local(e.name().as_ref()) {
            "tab" => out.push('\t'),
            "br" | "line-break" => out.push('\n'),
            "s" => out.push(' '),
            _ => {}
        },
        Event::Text(t) if depth > 0 => {
            let text = t.xml10_content();
            // Indentation between elements is not document text.
            if !(text.contains('\n') && text.trim().is_empty()) {
                out.push_str(&text);
            }
        }
        Event::GeneralRef(r) if depth > 0 => out.extend(entity(&r)),
        _ => {}
    })
}

fn shared_strings(xml: &str) -> Result<Vec<String>, String> {
    let mut strings = Vec::new();
    let mut current = String::new();
    let mut in_text = false;
    walk(xml, |event| match event {
        Event::Start(e) if local(e.name().as_ref()) == "t" => in_text = true,
        Event::End(e) => match local(e.name().as_ref()) {
            "t" => in_text = false,
            "si" => strings.push(std::mem::take(&mut current)),
            _ => {}
        },
        Event::Empty(e) if local(e.name().as_ref()) == "si" => strings.push(String::new()),
        Event::Text(t) if in_text => current.push_str(&t.xml10_content()),
        Event::GeneralRef(r) if in_text => current.extend(entity(&r)),
        _ => {}
    })?;
    Ok(strings)
}

/// One output line per row, cells separated by tabs.
fn sheet(xml: &str, shared: &[String], out: &mut String) -> Result<(), String> {
    let mut is_shared = false;
    let mut in_value = false;
    let mut value = String::new();
    walk(xml, |event| match event {
        Event::Start(e) => match local(e.name().as_ref()) {
            "c" => {
                is_shared = e
                    .attributes()
                    .flatten()
                    .any(|a| a.key.as_ref() == "t" && a.value.as_ref() == "s");
            }
            "v" | "t" => {
                in_value = true;
                value.clear();
            }
            _ => {}
        },
        Event::End(e) => match local(e.name().as_ref()) {
            "v" | "t" => {
                in_value = false;
                let cell = if is_shared {
                    value
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| shared.get(i))
                        .map(String::as_str)
                } else {
                    Some(value.as_str())
                };
                if let Some(cell) = cell {
                    out.push_str(cell);
                    out.push('\t');
                }
            }
            "row" => out.push('\n'),
            _ => {}
        },
        Event::Text(t) if in_value => value.push_str(&t.xml10_content()),
        Event::GeneralRef(r) if in_value => value.extend(entity(&r)),
        _ => {}
    })
}
