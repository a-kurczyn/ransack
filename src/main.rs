mod style;
mod ui;

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

/// The folder to search, from a path or a `file://` URL. A file means its folder.
fn folder_argument(argument: OsString) -> Option<PathBuf> {
    let path = match argument.to_str().and_then(|a| a.strip_prefix("file://")) {
        Some(url) => PathBuf::from(OsString::from_vec(percent_decode(url))),
        None => PathBuf::from(argument),
    };
    if path.is_file() {
        return std::path::absolute(&path).ok()?.parent().map(PathBuf::from);
    }
    path.is_dir()
        .then(|| std::path::absolute(&path).ok())
        .flatten()
}

fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    out
}

fn main() -> eframe::Result {
    // Optional first argument: the folder to search in.
    let root = std::env::args_os().nth(1).and_then(folder_argument);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Ransack")
            .with_app_id("ransack")
            .with_inner_size([1280.0, 720.0])
            .with_min_inner_size([900.0, 500.0]),
        ..Default::default()
    };
    eframe::run_native(
        "ransack",
        options,
        Box::new(|cc| Ok(Box::new(ui::App::new(cc, root)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_from_path_url_or_file() {
        let dir = tempfile::tempdir().unwrap();
        let spaced = dir.path().join("año 1");
        std::fs::create_dir(&spaced).unwrap();
        std::fs::write(spaced.join("f"), b"").unwrap();
        let url = format!("file://{}/a%C3%B1o%201", dir.path().display());
        assert_eq!(folder_argument(url.into()), Some(spaced.clone()));
        assert_eq!(folder_argument(spaced.join("f").into()), Some(spaced));
        assert_eq!(folder_argument("/no/such/place".into()), None);
        assert_eq!(percent_decode("100%"), b"100%");
    }
}
