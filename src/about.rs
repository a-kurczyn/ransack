//! The "About" and search syntax panels.

use eframe::egui::{self, RichText};

const NOTICES: &str = include_str!("../THIRD-PARTY-NOTICES.txt");

#[derive(Default)]
pub struct About {
    /// Whether the third-party notices are shown in place of the summary.
    notices: bool,
}

impl About {
    /// Draws the panel over the window. False once it has been closed.
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("about")).show(ctx, |ui| {
            ui.set_width(if self.notices { 640.0 } else { 380.0 });
            ui.heading(concat!("Ransack ", env!("CARGO_PKG_VERSION")));
            ui.label("Find files by name or contents.");
            ui.add_space(8.0);
            if self.notices {
                let lines: Vec<&str> = NOTICES.lines().collect();
                let height = ui.text_style_height(&egui::TextStyle::Monospace);
                egui::ScrollArea::both()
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
                ui.hyperlink_to(
                    "Read the licence",
                    "https://www.gnu.org/licenses/gpl-3.0.html",
                );
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let other = if self.notices {
                    "Back"
                } else {
                    "Third-party notices"
                };
                if ui.button(other).clicked() {
                    self.notices = !self.notices;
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
