//! Look and feel shared with SpaceScan: KDE's colours when there is a colour
//! scheme, else light or dark as the desktop asks, the same rounding and spacing, square icon buttons and pill-shaped
//! sort headers.

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Response, Stroke, Vec2};
use ransack::settings::ThemeChoice;

#[derive(Clone)]
pub struct KdeColors {
    window_bg: Color32,
    view_bg: Color32,
    text: Color32,
    accent: Color32,
    /// Text on the selection colour.
    accent_text: Option<Color32>,
    button_bg: Color32,
}

/// The colours from `~/.config/kdeglobals`, if it is there. Other desktops
/// may have the file left over, so theirs is not read.
pub fn read_kde_colors() -> Option<KdeColors> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if !may_be_kde(&desktop) {
        return None;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    parse_kde_colors(&std::fs::read_to_string(home.join(".config/kdeglobals")).ok()?)
}

/// True for KDE, and when the desktop does not say what it is.
fn may_be_kde(desktop: &str) -> bool {
    desktop.is_empty() || desktop.split(':').any(|name| name == "KDE")
}

/// Whether the desktop asks for dark windows, from the settings portal that
/// GNOME, KDE and others provide. None without an answer. It can be slow to
/// come, so ask off the window thread.
pub fn desktop_prefers_dark() -> Option<bool> {
    let bus = zbus::blocking::Connection::session().ok()?;
    let reply = bus
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Settings"),
            // Older than ReadOne, so every portal has it.
            "Read",
            &("org.freedesktop.appearance", "color-scheme"),
        )
        .ok()?;
    let value: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
    asks_for_dark(&value)
}

/// Reads a `color-scheme` answer: 1 is dark, 2 light and 0 no preference,
/// which GNOME shows as light. `Read` wraps it in a second variant.
fn asks_for_dark(value: &zbus::zvariant::Value) -> Option<bool> {
    match value {
        zbus::zvariant::Value::Value(inner) => asks_for_dark(inner),
        zbus::zvariant::Value::U32(scheme) => Some(*scheme == 1),
        _ => None,
    }
}

/// "r,g,b" as a colour.
fn parse_rgb(s: &str) -> Option<Color32> {
    let mut parts = s.trim().split(',');
    let mut next = || parts.next()?.trim().parse::<u8>().ok();
    Some(Color32::from_rgb(next()?, next()?, next()?))
}

fn parse_kde_colors(content: &str) -> Option<KdeColors> {
    let mut section = "";
    let [mut window_bg, mut view_bg, mut text] = [None; 3];
    let [mut accent, mut accent_text, mut button_bg] = [None; 3];
    for line in content.lines().map(str::trim) {
        if line.starts_with('[') && line.ends_with(']') {
            section = line;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match (section, key) {
            ("[Colors:Window]", "BackgroundNormal") => window_bg = parse_rgb(value),
            ("[Colors:Window]", "ForegroundNormal") => text = parse_rgb(value),
            ("[Colors:View]", "BackgroundNormal") => view_bg = parse_rgb(value),
            ("[Colors:Selection]", "BackgroundNormal") => accent = parse_rgb(value),
            ("[Colors:Selection]", "ForegroundNormal") => accent_text = parse_rgb(value),
            ("[Colors:Button]", "BackgroundNormal") => button_bg = parse_rgb(value),
            _ => {}
        }
    }
    let window_bg = window_bg?;
    let view_bg = view_bg.unwrap_or(window_bg);
    let default_text = if is_light(view_bg) {
        Color32::BLACK
    } else {
        Color32::WHITE
    };
    Some(KdeColors {
        window_bg,
        view_bg,
        text: text.unwrap_or(default_text),
        accent: accent?,
        accent_text,
        button_bg: button_bg.unwrap_or(window_bg),
    })
}

/// True for a light colour (relative luminance above one half).
fn is_light(c: Color32) -> bool {
    let lin = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b()) > 0.5
}

/// The theme for `choice`. Auto leaves it to KDE's colours where there are any,
/// else follows the desktop: the toolkit cannot tell on Linux, and would show
/// a dark window on a light desktop.
fn preference(choice: ThemeChoice, kde: bool, desktop_dark: bool) -> egui::ThemePreference {
    match choice {
        ThemeChoice::Auto if kde => egui::ThemePreference::System,
        ThemeChoice::Auto if desktop_dark => egui::ThemePreference::Dark,
        ThemeChoice::Auto | ThemeChoice::Light => egui::ThemePreference::Light,
        ThemeChoice::Dark => egui::ThemePreference::Dark,
    }
}

/// Applies the colours for `choice`, then rounding, spacing and scroll bars.
pub fn apply(
    ctx: &egui::Context,
    choice: ThemeChoice,
    kde: Option<&KdeColors>,
    desktop_dark: bool,
) {
    ctx.set_theme(preference(choice, kde.is_some(), desktop_dark));
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        ctx.set_visuals_of(theme, visuals(theme, choice, kde));
    }
    let radius = CornerRadius::from(6u8);
    ctx.all_styles_mut(|style| {
        let v = &mut style.visuals;
        v.window_corner_radius = radius;
        v.menu_corner_radius = radius;
        for widget in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.noninteractive,
            &mut v.widgets.open,
        ] {
            widget.corner_radius = radius;
        }
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(10.0, 5.0);
        style.spacing.window_margin = egui::Margin::same(10);
        style.spacing.interact_size.y = 24.0;
        style.spacing.scroll = egui::style::ScrollStyle {
            bar_width: 10.0,
            handle_min_length: 40.0,
            foreground_color: true,
            dormant_background_opacity: 0.8,
            active_background_opacity: 0.9,
            interact_background_opacity: 1.0,
            dormant_handle_opacity: 0.5,
            active_handle_opacity: 0.7,
            interact_handle_opacity: 0.9,
            ..egui::style::ScrollStyle::solid()
        };
    });
}

/// KDE's colours when its scheme is that light or dark (or always, for Auto),
/// else egui's own with KDE's selection colour.
fn visuals(theme: egui::Theme, choice: ThemeChoice, kde: Option<&KdeColors>) -> egui::Visuals {
    match kde {
        Some(kde)
            if choice == ThemeChoice::Auto
                || is_light(kde.view_bg) == (theme == egui::Theme::Light) =>
        {
            kde_visuals(kde)
        }
        Some(kde) => {
            let mut visuals = theme.default_visuals();
            visuals.selection.bg_fill = kde.accent;
            visuals.selection.stroke.color = kde.accent_text.unwrap_or(if is_light(kde.accent) {
                Color32::BLACK
            } else {
                Color32::WHITE
            });
            visuals.widgets.active.bg_fill = kde.accent;
            visuals
        }
        None => theme.default_visuals(),
    }
}

fn kde_visuals(kde: &KdeColors) -> egui::Visuals {
    let light = is_light(kde.view_bg);
    let mut visuals = if light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    visuals.override_text_color = Some(kde.text);
    visuals.panel_fill = kde.view_bg;
    visuals.window_fill = kde.window_bg;
    // Text fields and empty progress bars stand out from the panel.
    visuals.extreme_bg_color = if light {
        kde.view_bg.gamma_multiply(0.92)
    } else {
        let lift = |v: u8| (f32::from(v) + (255.0 - f32::from(v)) * 0.1) as u8;
        Color32::from_rgb(
            lift(kde.view_bg.r()),
            lift(kde.view_bg.g()),
            lift(kde.view_bg.b()),
        )
    };
    let shade =
        |c: Color32, amount: f32| c.gamma_multiply(if light { 1.0 - amount } else { 1.0 + amount });
    visuals.faint_bg_color = shade(kde.window_bg, 0.1);
    visuals.hyperlink_color = kde.accent;
    visuals.selection.bg_fill = kde.accent;
    visuals.selection.stroke.color = kde.accent_text.unwrap_or(kde.text);
    visuals.widgets.inactive.bg_fill = kde.button_bg;
    visuals.widgets.inactive.weak_bg_fill = kde.button_bg;
    visuals.widgets.hovered.bg_fill = shade(kde.button_bg, 0.25);
    visuals.widgets.hovered.weak_bg_fill = shade(kde.button_bg, 0.15);
    visuals.widgets.active.bg_fill = kde.accent;
    visuals.widgets.noninteractive.bg_fill = kde.window_bg;
    visuals
}

/// Icons are drawn as flat shapes in the button's text colour.
#[derive(Clone, Copy)]
pub enum Icon {
    Chevron,
    ChevronUp,
    Folder,
    /// One folder in front of another.
    Folders,
    Sliders,
    /// A cross, to drop something.
    Close,
    /// Three lines: the main menu.
    Menu,
}

/// A small icon for a row of the results: a folder, or a page for a file.
/// Drawn in `rect`, in `color`; a folder is filled.
pub fn paint_entry(painter: &egui::Painter, rect: Rect, folder: bool, color: Color32) {
    let at = |x: f32, y: f32| rect.min + Vec2::new(x * rect.width(), y * rect.height());
    if folder {
        let shape = vec![
            at(0.0, 0.12),
            at(0.38, 0.12),
            at(0.52, 0.3),
            at(1.0, 0.3),
            at(1.0, 0.92),
            at(0.0, 0.92),
        ];
        painter.add(egui::Shape::convex_polygon(shape, color, Stroke::NONE));
    } else {
        let stroke = Stroke::new(1.1, color);
        let page = vec![
            at(0.14, 0.04),
            at(0.58, 0.04),
            at(0.86, 0.32),
            at(0.86, 0.96),
            at(0.14, 0.96),
        ];
        painter.add(egui::Shape::closed_line(page, stroke));
        painter.add(egui::Shape::line(
            vec![at(0.58, 0.04), at(0.58, 0.32), at(0.86, 0.32)],
            stroke,
        ));
    }
}

/// The colour of a folder's icon.
pub fn folder_color(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(0xE0, 0xAC, 0x3E)
    } else {
        Color32::from_rgb(0xE6, 0xA7, 0x23)
    }
}

/// The side of every square button: as tall as a text button.
pub fn tool_size(ui: &egui::Ui) -> f32 {
    (ui.text_style_height(&egui::TextStyle::Button) + 2.0 * ui.spacing().button_padding.y)
        .max(ui.spacing().interact_size.y)
}

pub fn icon_button(ui: &mut egui::Ui, icon: Icon, selected: bool, name: &str) -> Response {
    let button = egui::Button::new("")
        .min_size(Vec2::splat(tool_size(ui)))
        .selected(selected);
    let response = ui.add(button);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), name));
    let color = ui
        .style()
        .interact_selectable(&response, selected)
        .text_color();
    let rect = response.rect.shrink(response.rect.width() * 0.26);
    let painter = ui.painter();
    let stroke = Stroke::new(1.3, color);
    let at = |x: f32, y: f32| rect.min + Vec2::new(x * rect.width(), y * rect.height());
    match icon {
        Icon::Chevron => chevron(painter, rect.center(), rect.width() * 0.4, false, color),
        Icon::ChevronUp => chevron(painter, rect.center(), rect.width() * 0.4, true, color),
        Icon::Folder => {
            let tab = vec![at(0.0, 0.0), at(0.45, 0.0), at(0.58, 0.22), at(0.0, 0.22)];
            painter.add(egui::Shape::closed_line(tab, stroke));
            painter.rect_stroke(
                Rect::from_min_max(at(0.0, 0.22), rect.max),
                CornerRadius::from(1u8),
                stroke,
                egui::StrokeKind::Outside,
            );
        }
        Icon::Folders => {
            // Only the edges of the back folder that the front one leaves showing.
            let back = vec![
                at(0.24, 0.24),
                at(0.24, 0.0),
                at(0.56, 0.0),
                at(0.68, 0.18),
                at(1.06, 0.18),
                at(1.06, 0.76),
                at(0.82, 0.76),
            ];
            painter.add(egui::Shape::line(back, stroke));
            let front = vec![
                at(-0.06, 0.24),
                at(0.3, 0.24),
                at(0.42, 0.44),
                at(0.82, 0.44),
                at(0.82, 1.0),
                at(-0.06, 1.0),
            ];
            painter.add(egui::Shape::closed_line(front, stroke));
        }
        Icon::Menu => {
            for y in [0.12, 0.5, 0.88] {
                painter.line_segment([at(0.0, y), at(1.0, y)], Stroke::new(1.8, color));
            }
        }
        Icon::Close => {
            painter.line_segment([at(0.1, 0.1), at(0.9, 0.9)], stroke);
            painter.line_segment([at(0.9, 0.1), at(0.1, 0.9)], stroke);
        }
        Icon::Sliders => {
            for (y, knob) in [(0.12, 0.7), (0.5, 0.3), (0.88, 0.6)] {
                painter.line_segment([at(0.0, y), at(1.0, y)], stroke);
                painter.circle_filled(at(knob, y), 2.2, color);
            }
        }
    }
    response.on_hover_text(name)
}

fn chevron(painter: &egui::Painter, center: Pos2, half_w: f32, up: bool, color: Color32) {
    let half_h = half_w * 0.55;
    let (tip, arms) = if up {
        (-half_h, half_h)
    } else {
        (half_h, -half_h)
    };
    painter.add(egui::Shape::line(
        vec![
            Pos2::new(center.x - half_w, center.y + arms),
            Pos2::new(center.x, center.y + tip),
            Pos2::new(center.x + half_w, center.y + arms),
        ],
        Stroke::new(1.5, color),
    ));
}

/// Text colour of results found inside an archive: a blue that reads well on a
/// dark or a light background.
pub fn archive_color(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(0x6C, 0xC4, 0xFF)
    } else {
        Color32::from_rgb(0x00, 0x58, 0xB0)
    }
}

/// Width of [`scroll_bar`].
pub const SCROLL_BAR: f32 = 10.0;

/// A vertical scroll bar drawn wherever the caller wants it. Returns the new
/// offset while it is being dragged or clicked.
pub fn scroll_bar(
    ui: &mut egui::Ui,
    track: Rect,
    offset: f32,
    view: f32,
    content: f32,
) -> Option<f32> {
    let hidden = content - view;
    if hidden <= 0.5 || track.height() <= 0.0 {
        return None;
    }
    let response = ui.interact(
        track,
        ui.scope_id().with("scroll bar"),
        egui::Sense::click_and_drag(),
    );
    let length = (track.height() * view / content)
        .max(40.0)
        .min(track.height());
    let travel = (track.height() - length).max(1.0);
    let top = track.top() + travel * (offset / hidden).clamp(0.0, 1.0);
    let handle = Rect::from_min_size(
        Pos2::new(track.left(), top),
        Vec2::new(track.width(), length),
    );
    let strength = if response.dragged() || response.hovered() {
        0.8
    } else {
        0.5
    };
    let radius = CornerRadius::from(5u8);
    let visuals = ui.visuals();
    ui.painter()
        .rect_filled(track, radius, visuals.extreme_bg_color);
    ui.painter().rect_filled(
        handle,
        radius,
        visuals.text_color().gamma_multiply(strength),
    );
    let pointer = response.interact_pointer_pos()?;
    Some(((pointer.y - length / 2.0 - track.top()) / travel).clamp(0.0, 1.0) * hidden)
}

/// The small drop-down beside a column header, lit while its filter is on.
pub fn filter_button(ui: &mut egui::Ui, active: bool, name: &str) -> Response {
    let size = Vec2::new(18.0, tool_size(ui));
    let response = ui.add(egui::Button::new("").min_size(size).selected(active));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), name));
    let color = ui
        .style()
        .interact_selectable(&response, active)
        .text_color();
    chevron(ui.painter(), response.rect.center(), 4.0, false, color);
    response.on_hover_text(name)
}

/// A column header button. `direction` is set on the sorted column
/// (true for ascending).
pub fn sort_header(ui: &mut egui::Ui, label: &str, direction: Option<bool>) -> Response {
    // Label and chevron are painted over an empty button, which always
    // reserves room for the chevron so widths do not jump.
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        egui::TextStyle::Button.resolve(ui.style()),
        Color32::PLACEHOLDER,
    );
    let pad = ui.spacing().button_padding;
    let chevron_w = galley.size().y * 0.55;
    let size = Vec2::new(pad.x * 2.8 + galley.size().x + chevron_w, tool_size(ui));
    // Draggable too, so that columns can be reordered.
    let button = egui::Button::new("")
        .min_size(size)
        .sense(egui::Sense::click_and_drag());
    let response = ui.add(button);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    let color = ui.style().interact(&response).text_color();
    let rect = response.rect;
    let at = Pos2::new(rect.left() + pad.x, rect.center().y - galley.size().y / 2.0);
    // Drawn twice, half a point apart, for a bold look.
    ui.painter().galley(at, galley.clone(), color);
    ui.painter().galley(at + Vec2::new(0.5, 0.0), galley, color);
    if let Some(ascending) = direction {
        let center = Pos2::new(rect.right() - pad.x - chevron_w / 2.0, rect.center().y);
        chevron(ui.painter(), center, chevron_w / 2.0, ascending, color);
    }
    response
}

/// A system font file (and face index, for collections) matching the
/// fontconfig `pattern`.
fn system_font(pattern: &str) -> Option<(std::path::PathBuf, u32)> {
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{index}\n%{file}", pattern])
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let (index, file) = text.split_once('\n')?;
    // For variable fonts the high bits hold a named instance.
    let index = index.parse::<u32>().ok()? & 0xFFFF;
    Some((file.into(), index))
}

/// Adds system fonts for Chinese and Japanese, which egui's own fonts lack, and
/// for Korean when `korean`: those are large, so only loaded when needed.
pub fn install_fallback_fonts(ctx: &egui::Context, korean: bool) {
    let mut fonts = egui::FontDefinitions::default();
    let mut add = |id: &str, font: Option<(std::path::PathBuf, u32)>| {
        let Some((path, index)) = font else { return };
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let mut data = egui::FontData::from_owned(bytes);
        data.index = index;
        fonts.font_data.insert(id.into(), std::sync::Arc::new(data));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push(id.into());
        }
    };
    let cjk = system_font("Droid Sans Fallback")
        .filter(|(p, _)| p.to_string_lossy().contains("DroidSansFallback"))
        .or_else(|| system_font("sans-serif:lang=ja"));
    add("cjk_fallback", cjk);
    if korean {
        add("korean_fallback", system_font("sans-serif:lang=ko"));
    }
    ctx.set_fonts(fonts);
}

#[cfg(test)]
mod tests {
    use super::*;

    const DARK: &str = "[Colors:Button]\nBackgroundNormal=68,69,75\n[Colors:Selection]\n\
        BackgroundNormal=86,87,245\n[Colors:View]\nBackgroundNormal=49,49,58\n\
        [Colors:Window]\nBackgroundNormal=49,49,58\nForegroundNormal=211,218,227\n";

    #[test]
    fn kde_scheme_is_followed_when_it_fits_the_choice() {
        let kde = parse_kde_colors(DARK).unwrap();
        let auto = visuals(egui::Theme::Light, ThemeChoice::Auto, Some(&kde));
        assert!(auto.dark_mode);
        assert_eq!(auto.panel_fill, Color32::from_rgb(49, 49, 58));
        let light = visuals(egui::Theme::Light, ThemeChoice::Light, Some(&kde));
        assert!(!light.dark_mode);
        assert_eq!(light.selection.bg_fill, Color32::from_rgb(86, 87, 245));
        assert!(parse_kde_colors("").is_none());
    }

    #[test]
    fn without_kde_colours_auto_follows_the_desktop() {
        use egui::ThemePreference::{Dark, Light, System};
        assert_eq!(preference(ThemeChoice::Auto, false, false), Light);
        assert_eq!(preference(ThemeChoice::Auto, false, true), Dark);
        assert_eq!(preference(ThemeChoice::Auto, true, false), System);
        assert_eq!(preference(ThemeChoice::Light, false, true), Light);
        assert_eq!(preference(ThemeChoice::Dark, false, false), Dark);
        assert!(may_be_kde("KDE") && may_be_kde(""));
        assert!(!may_be_kde("ubuntu:GNOME"));
    }

    #[test]
    fn portal_colour_scheme_is_read_through_its_wrapping() {
        use zbus::zvariant::Value;
        let wrapped = |n: u32| Value::Value(Box::new(Value::U32(n)));
        assert_eq!(asks_for_dark(&wrapped(1)), Some(true));
        assert_eq!(asks_for_dark(&wrapped(2)), Some(false));
        assert_eq!(asks_for_dark(&Value::U32(0)), Some(false));
        assert_eq!(asks_for_dark(&Value::from("dark")), None);
    }
}
