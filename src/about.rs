//! The "About", search syntax and keyboard shortcuts panels.

use eframe::egui::{self, RichText};
use ransack::lang::tr;

// Shown here rather than linked: the app cannot open web pages.
const LICENCE: &str = include_str!("../LICENSE");
const NOTICES: &str = include_str!("../THIRD-PARTY-NOTICES.txt");

#[derive(Clone, Copy, Default, PartialEq)]
enum Page {
    #[default]
    Summary,
    Licence,
    Notices,
}

impl Page {
    /// The long text this page shows, if it is one of those.
    fn text(self) -> Option<&'static str> {
        match self {
            Page::Summary => None,
            Page::Licence => Some(LICENCE),
            Page::Notices => Some(NOTICES),
        }
    }
}

#[derive(Default)]
pub struct About {
    page: Page,
}

impl About {
    /// Draws the panel over the window. False once it has been closed.
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("about")).show(ctx, |ui| {
            let text = self.page.text();
            ui.set_width(if text.is_some() { 640.0 } else { 380.0 });
            ui.heading(concat!("Ransack ", env!("CARGO_PKG_VERSION")));
            ui.label(tr("TAGLINE"));
            ui.add_space(8.0);
            if let Some(text) = text {
                let lines: Vec<&str> = text.lines().collect();
                let height = ui.text_style_height(&egui::TextStyle::Monospace);
                egui::ScrollArea::both()
                    // Each page starts at its own top.
                    .id_salt(self.page as u8)
                    .max_height(360.0)
                    .auto_shrink(false)
                    .show_rows(ui, height, lines.len(), |ui, shown| {
                        for line in &lines[shown] {
                            ui.add(egui::Label::new(RichText::new(*line).monospace()).extend());
                        }
                    });
            } else {
                ui.label(tr("FREE_SOFTWARE"));
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if text.is_some() {
                    if ui.button(tr("BACK")).clicked() {
                        self.page = Page::Summary;
                    }
                } else {
                    if ui.button(tr("READ_LICENCE")).clicked() {
                        self.page = Page::Licence;
                    }
                    if ui.button(tr("THIRD_PARTY")).clicked() {
                        self.page = Page::Notices;
                    }
                }
                close = ui.button(tr("CLOSE")).clicked();
            });
        });
        !(close || modal.should_close())
    }
}

/// What can be typed in "File name": the kind, and how it works.
const NAMES: [(&str, &str); 4] = [
    ("PLAIN", "SYNTAX_NAME_PLAIN"),
    ("WILDCARDS", "SYNTAX_NAME_WILDCARDS"),
    ("BOOLEAN", "SYNTAX_NAME_BOOLEAN"),
    ("REGEX", "SYNTAX_NAME_REGEX"),
];

/// What can be typed in "Containing text".
const CONTENTS: [(&str, &str); 4] = [
    ("PLAIN", "SYNTAX_TEXT_PLAIN"),
    ("BOOLEAN", "SYNTAX_TEXT_BOOLEAN"),
    ("REGEX", "SYNTAX_TEXT_REGEX"),
    ("HEX", "SYNTAX_TEXT_HEX"),
];

/// Draws the search syntax panel over the window. False once it has been closed.
pub fn syntax_help(ctx: &egui::Context) -> bool {
    let mut close = false;
    let modal = egui::Modal::new(egui::Id::unique("syntax")).show(ctx, |ui| {
        ui.set_width(560.0);
        ui.heading(tr("SYNTAX"));
        for (title, rows) in [("SYNTAX_FILE_NAME", &NAMES), ("SYNTAX_TEXT", &CONTENTS)] {
            ui.add_space(8.0);
            ui.strong(tr(title));
            for (kind, text) in rows {
                ui.add_space(4.0);
                ui.horizontal_top(|ui| {
                    let size = egui::vec2(130.0, ui.text_style_height(&egui::TextStyle::Body));
                    ui.allocate_ui_with_layout(
                        size,
                        egui::Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            ui.set_min_width(size.x);
                            ui.label(tr(kind));
                        },
                    );
                    ui.add(egui::Label::new(tr(text)).wrap());
                });
            }
        }
        ui.add_space(8.0);
        ui.label(tr("SYNTAX_FOOTER"));
        ui.add_space(12.0);
        close = ui.button(tr("CLOSE")).clicked();
    });
    !(close || modal.should_close())
}

const KEYS: [(&str, &str); 10] = [
    ("Enter", "KEY_ENTER"),
    ("Tab, Shift+Tab", "KEY_TAB"),
    ("Up, Down", "KEY_UP_DOWN"),
    ("Ctrl+click", "KEY_CTRL_CLICK"),
    ("Shift+click", "KEY_SHIFT_CLICK"),
    ("Ctrl+A", "KEY_CTRL_A"),
    ("F3, Shift+F3", "KEY_F3"),
    ("Escape", "KEY_ESCAPE"),
    ("F10", "KEY_F10"),
    ("Ctrl+Q", "KEY_QUIT"),
];

/// Draws the keyboard shortcuts panel. False once it has been closed.
pub fn shortcuts_help(ctx: &egui::Context) -> bool {
    let mut close = false;
    let modal = egui::Modal::new(egui::Id::unique("shortcuts")).show(ctx, |ui| {
        ui.set_width(440.0);
        ui.heading(tr("SHORTCUTS"));
        ui.add_space(8.0);
        egui::Grid::new("keys")
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                for (keys, what) in KEYS {
                    ui.strong(keys);
                    ui.label(tr(what));
                    ui.end_row();
                }
            });
        ui.add_space(12.0);
        close = ui.button(tr("CLOSE")).clicked();
    });
    !(close || modal.should_close())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_licence_is_shown_in_the_app() {
        assert!(
            Page::Licence
                .text()
                .unwrap()
                .contains("GNU GENERAL PUBLIC LICENSE")
        );
        assert!(Page::Summary.text().is_none());
    }
}
