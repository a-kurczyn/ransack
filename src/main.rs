mod about;
mod style;
mod ui;
mod update;

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

/// The path named by an argument, which may be a `file://` URL. Nothing is
/// read: the path may be on a share that does not answer.
fn path_argument(argument: OsString) -> Option<PathBuf> {
    let path = match argument.to_str().and_then(|a| a.strip_prefix("file://")) {
        Some(url) => PathBuf::from(OsString::from_vec(percent_decode(url))),
        None => PathBuf::from(argument),
    };
    std::path::absolute(path).ok()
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
    let root = std::env::args_os().nth(1).and_then(path_argument);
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
    fn path_from_argument_or_url() {
        let path = |a: &str| path_argument(a.into());
        assert_eq!(path("file:///a/a%C3%B1o%201"), Some("/a/año 1".into()));
        assert_eq!(path("/no/such/place"), Some("/no/such/place".into()));
        assert_eq!(path(""), None);
        assert_eq!(percent_decode("100%"), b"100%");
    }
}
