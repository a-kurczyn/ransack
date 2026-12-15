//! The "About", search syntax and keyboard shortcuts panels.

use eframe::egui::{self, RichText};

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
            ui.label("Find files by name or contents.");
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
                ui.label(
                    "Free software under the GNU General Public License, version 3 only. \
                     It comes with no warranty.",
                );
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if text.is_some() {
                    if ui.button("Back").clicked() {
                        self.page = Page::Summary;
                    }
                } else {
                    if ui.button("Read the licence").clicked() {
                        self.page = Page::Licence;
                    }
                    if ui.button("Third-party notices").clicked() {
                        self.page = Page::Notices;
                    }
                }
                close = ui.button("Close").clicked();
            });
        });
        !(close || modal.should_close())
    }
}

/// What can be typed in "File name".
const NAMES: [(&str, &str); 4] = [
    ("Plain text", "Part of the name: report"),
    (
        "Wildcards",
        "With * (any text) or ? (one character) the whole name must match: *.pdf",
    ),
    ("Boolean", "Each word works as above: *.txt AND NOT draft"),
    (
        "Regular expression",
        "Matches anywhere in the name: ^img_[0-9]+\\.jpg$",
    ),
];

/// What can be typed in "Containing text".
const CONTENTS: [(&str, &str); 4] = [
    (
        "Plain text",
        "Exactly what you type. * and ? are ordinary characters",
    ),
    (
        "Boolean",
        "AND, OR, NOT (in capitals), parentheses and \"quoted phrases\". Words side by side \
         mean AND. Judged over the whole file: invoice AND (2025 OR 2026) NOT draft",
    ),
    (
        "Regular expression",
        "Matched line by line: colou?r|TODO:\\s+\\w+",
    ),
    (
        "Hex",
        "Raw bytes, x followed by pairs with no spaces: x1BFFDB",
    ),
];

/// Draws the search syntax panel over the window. False once it has been closed.
pub fn syntax_help(ctx: &egui::Context) -> bool {
    let mut close = false;
    let modal = egui::Modal::new(egui::Id::unique("syntax")).show(ctx, |ui| {
        ui.set_width(560.0);
        ui.heading("Search syntax");
        for (title, rows) in [("File name", &NAMES), ("Containing text", &CONTENTS)] {
            ui.add_space(8.0);
            ui.strong(title);
            for (kind, text) in rows {
                ui.add_space(4.0);
                ui.horizontal_top(|ui| {
                    let size = egui::vec2(130.0, ui.text_style_height(&egui::TextStyle::Body));
                    ui.allocate_ui_with_layout(
                        size,
                        egui::Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            ui.set_min_width(size.x);
                            ui.label(*kind);
                        },
                    );
                    ui.add(egui::Label::new(*text).wrap());
                });
            }
        }
        ui.add_space(8.0);
        ui.label(
            "Choose the kind of search with the advanced options button. The Aa buttons switch \
             between ignoring and matching case, except for hex.",
        );
        ui.add_space(12.0);
        close = ui.button("Close").clicked();
    });
    !(close || modal.should_close())
}

const KEYS: [(&str, &str); 9] = [
    (
        "Enter",
        "In a field, start the search; on a result, open it",
    ),
    ("Tab, Shift+Tab", "Move between the fields"),
    (
        "Up, Down",
        "Move through the results; with Shift, select more",
    ),
    ("Ctrl+click", "Add a result to the selection"),
    ("Shift+click", "Select a range of results"),
    ("Ctrl+A", "Select all results shown"),
    ("Escape", "Close a panel or menu"),
    ("F10", "Open the main menu"),
    ("Ctrl+Q", "Quit"),
];

/// Draws the keyboard shortcuts panel. False once it has been closed.
pub fn shortcuts_help(ctx: &egui::Context) -> bool {
    let mut close = false;
    let modal = egui::Modal::new(egui::Id::unique("shortcuts")).show(ctx, |ui| {
        ui.set_width(440.0);
        ui.heading("Keyboard shortcuts");
        ui.add_space(8.0);
        egui::Grid::new("keys")
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                for (keys, what) in KEYS {
                    ui.strong(keys);
                    ui.label(what);
                    ui.end_row();
                }
            });
        ui.add_space(12.0);
        close = ui.button("Close").clicked();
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
