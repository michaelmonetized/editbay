use eframe::egui::{
    self, Color32, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle,
};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub background: Color32,
    pub panel: Color32,
    pub widget: Color32,
    pub hover: Color32,
    pub canvas: Color32,
    pub foreground: Color32,
    pub muted: Color32,
    pub border: Color32,
    pub accent: Color32,
    pub error: Color32,
    pub warning: Color32,
    pub success: Color32,
    pub progress_fill: Color32,
    pub active_fill: Color32,
    pub selected_fill: Color32,
    pub dark: bool,
}

impl Default for Palette {
    fn default() -> Self {
        Self::parse("background='#1e1e2e'\nforeground='#cdd6f4'\naccent='#89b4fa'").unwrap()
    }
}

/// WCAG 2.1 relative luminance in `0.0..=1.0`.
pub fn relative_luminance(c: Color32) -> f32 {
    let lin = |channel: u8| {
        let s = f32::from(channel) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

/// WCAG 2.1 contrast ratio in `1.0..=21.0`.
pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Ensure a derived UI surface stays on the legible side of the WCAG 2.1
/// crossover so `ensure_contrast` can always meet `>= 4.5:1` across all surfaces.
fn keep_surface_legible(surface: Color32, dark: bool) -> Color32 {
    let text_extreme = if dark { Color32::WHITE } else { Color32::BLACK };
    if contrast_ratio(text_extreme, surface) >= 4.55 {
        return surface;
    }
    let surface_extreme = if dark { Color32::BLACK } else { Color32::WHITE };
    for step in 1..=64 {
        let candidate = mix(surface, surface_extreme, step as f32 / 64.0);
        if contrast_ratio(text_extreme, candidate) >= 4.55 {
            return candidate;
        }
    }
    surface_extreme
}

/// Adjust `fg` toward white (on dark surfaces) or black (on light surfaces) until
/// it meets at least `min_ratio` against every surface in `surfaces`.
fn ensure_contrast(fg: Color32, surfaces: &[Color32], min_ratio: f32, dark: bool) -> Color32 {
    let meets = |c: Color32| {
        surfaces
            .iter()
            .all(|&bg| contrast_ratio(c, bg) >= min_ratio)
    };
    if meets(fg) {
        return fg;
    }
    let primary_target = if dark { Color32::WHITE } else { Color32::BLACK };
    let secondary_target = if dark { Color32::BLACK } else { Color32::WHITE };
    for target in [primary_target, secondary_target] {
        for step in 1..=64 {
            let t = step as f32 / 64.0;
            let candidate = mix(fg, target, t);
            if meets(candidate) {
                return candidate;
            }
        }
    }
    // Pick whichever extreme maximizes worst-case contrast.
    let min_white = surfaces
        .iter()
        .map(|&bg| contrast_ratio(Color32::WHITE, bg))
        .fold(f32::INFINITY, f32::min);
    let min_black = surfaces
        .iter()
        .map(|&bg| contrast_ratio(Color32::BLACK, bg))
        .fold(f32::INFINITY, f32::min);
    if min_white >= min_black {
        Color32::WHITE
    } else {
        Color32::BLACK
    }
}

impl Palette {
    /// Derive quiet, WCAG-legible application surfaces from an Omarchy color file.
    /// `text` contains desktop key/value colors. Returns no palette when its
    /// required background or foreground is invalid, retaining the last good theme.
    pub fn parse(text: &str) -> Option<Self> {
        let colors: HashMap<_, _> = text
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split_once('=')?;
                let value = value.trim().trim_matches(['\'', '"']);
                let value = value.strip_prefix('#')?;
                let rgb = u32::from_str_radix(value.get(..6)?, 16).ok()?;
                Some((
                    key.trim(),
                    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8),
                ))
            })
            .collect();
        let get = |keys: &[&str]| keys.iter().find_map(|key| colors.get(key).copied());
        let background = get(&["background", "base", "bg"])?;
        let raw_foreground = get(&["foreground", "text", "fg"])?;
        let dark = contrast_ratio(Color32::WHITE, background)
            >= contrast_ratio(Color32::BLACK, background);
        let toward = if dark { Color32::WHITE } else { Color32::BLACK };
        let panel = keep_surface_legible(
            mix(
                background,
                get(&["dark_background", "mantle", "surface0"])
                    .unwrap_or(mix(background, toward, 0.04)),
                0.45,
            ),
            dark,
        );
        let widget = keep_surface_legible(
            mix(
                background,
                get(&["lighter_background", "surface1"]).unwrap_or(mix(
                    background,
                    toward,
                    if dark { 0.10 } else { 0.08 },
                )),
                0.55,
            ),
            dark,
        );
        let hover = keep_surface_legible(mix(widget, toward, 0.08), dark);
        let extreme = get(&["darker_background", "crust"]).unwrap_or(mix(
            background,
            if dark { Color32::BLACK } else { Color32::WHITE },
            if dark { 0.25 } else { 0.12 },
        ));
        let canvas = keep_surface_legible(mix(background, extreme, 0.6), dark);

        let base_surfaces = [background, panel, widget, hover, canvas];
        let raw_accent = get(&["accent", "blue", "color4"]).unwrap_or(raw_foreground);
        let accent_seed = ensure_contrast(raw_accent, &base_surfaces, 4.5, dark);
        let active_fill = keep_surface_legible(mix(widget, accent_seed, 0.16), dark);
        let selected_fill = keep_surface_legible(mix(widget, accent_seed, 0.20), dark);

        let text_surfaces = [
            background,
            panel,
            widget,
            hover,
            canvas,
            active_fill,
            selected_fill,
        ];
        let foreground = ensure_contrast(raw_foreground, &text_surfaces, 4.5, dark);
        let muted = ensure_contrast(mix(foreground, background, 0.34), &text_surfaces, 4.5, dark);
        let border = ensure_contrast(
            mix(panel, foreground, 0.32),
            &[panel, widget, canvas],
            3.0,
            dark,
        );

        let accent = ensure_contrast(raw_accent, &text_surfaces, 4.5, dark);

        let raw_error = get(&["red", "color1"]).unwrap_or(if dark {
            Color32::from_rgb(243, 139, 168)
        } else {
            Color32::from_rgb(194, 24, 58)
        });
        let error = ensure_contrast(raw_error, &text_surfaces, 4.5, dark);

        let raw_warning = get(&["yellow", "orange", "color3"]).unwrap_or(if dark {
            Color32::from_rgb(249, 226, 175)
        } else {
            Color32::from_rgb(138, 83, 0)
        });
        let warning = ensure_contrast(raw_warning, &text_surfaces, 4.5, dark);

        let raw_success = get(&["green", "color2"]).unwrap_or(if dark {
            Color32::from_rgb(166, 227, 161)
        } else {
            Color32::from_rgb(27, 110, 53)
        });
        let success = ensure_contrast(raw_success, &text_surfaces, 4.5, dark);

        let progress_fill = ensure_contrast(raw_accent, &[canvas, panel, widget], 3.0, dark);

        Some(Self {
            background,
            panel,
            widget,
            hover,
            canvas,
            foreground,
            muted,
            border,
            accent,
            error,
            warning,
            success,
            progress_fill,
            active_fill,
            selected_fill,
            dark,
        })
    }

    pub fn active_fill(self) -> Color32 {
        self.active_fill
    }

    pub fn selected_fill(self) -> Color32 {
        self.selected_fill
    }

    /// Apply the native hierarchy shared with Omadesign.
    /// `ctx` receives palette, compact spacing and typography. Returns no value;
    /// font bytes are installed separately after their background lookup completes.
    pub fn apply(self, ctx: &egui::Context) {
        let mut visuals = if self.dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.override_text_color = Some(self.foreground);
        visuals.weak_text_color = Some(self.muted);
        visuals.window_fill = self.background;
        visuals.panel_fill = self.panel;
        visuals.extreme_bg_color = self.canvas;
        visuals.text_edit_bg_color = Some(self.canvas);
        visuals.faint_bg_color = self.widget;
        visuals.window_stroke = Stroke::new(1., self.border);
        visuals.window_corner_radius = egui::CornerRadius::same(10);
        visuals.selection.bg_fill = self.selected_fill();
        visuals.selection.stroke = Stroke::new(1.5, self.accent);
        visuals.hyperlink_color = self.accent;
        visuals.warn_fg_color = self.warning;
        visuals.error_fg_color = self.error;
        for widget in [
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.open,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
            &mut visuals.widgets.noninteractive,
        ] {
            widget.bg_fill = self.widget;
            widget.weak_bg_fill = self.widget;
            widget.bg_stroke = Stroke::NONE;
            widget.fg_stroke = Stroke::new(1., self.foreground);
            widget.corner_radius = egui::CornerRadius::same(6);
        }
        visuals.widgets.hovered.bg_fill = self.hover;
        visuals.widgets.hovered.weak_bg_fill = self.hover;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, self.border);
        visuals.widgets.active.bg_fill = self.active_fill();
        visuals.widgets.active.weak_bg_fill = self.active_fill();
        visuals.widgets.active.bg_stroke = Stroke::new(1.5, self.accent);
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1., self.border);
        ctx.set_theme(if self.dark {
            egui::ThemePreference::Dark
        } else {
            egui::ThemePreference::Light
        });
        ctx.set_visuals(visuals);
        ctx.style_mut_of(
            if self.dark {
                egui::Theme::Dark
            } else {
                egui::Theme::Light
            },
            |style| {
                style.animation_time = 0.10;
                style.spacing.item_spacing = egui::vec2(6., 6.);
                style.spacing.button_padding = egui::vec2(9., 5.);
                style.spacing.interact_size = egui::vec2(28., 28.);
                style.spacing.icon_width = 14.;
                style.spacing.indent = 12.;
                style.spacing.scroll = egui::style::ScrollStyle::thin();
                for (kind, size, family) in [
                    (TextStyle::Heading, 16., FontFamily::Proportional),
                    (TextStyle::Body, 13., FontFamily::Proportional),
                    (TextStyle::Button, 12.5, FontFamily::Proportional),
                    (TextStyle::Small, 11., FontFamily::Proportional),
                    (TextStyle::Monospace, 12., FontFamily::Monospace),
                ] {
                    style.text_styles.insert(kind, FontId::new(size, family));
                }
            },
        );
        ctx.options_mut(|options| options.zoom_with_keyboard = false);
    }
}

fn mix(a: Color32, b: Color32, amount: f32) -> Color32 {
    let component = |a: u8, b: u8| {
        (f32::from(a) * (1. - amount) + f32::from(b) * amount)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(
        component(a.r(), b.r()),
        component(a.g(), b.g()),
        component(a.b(), b.b()),
    )
}

struct PreparedTheme {
    palette: Option<Palette>,
    font: Option<(PathBuf, Vec<u8>)>,
}

pub struct LiveTheme {
    pub palette: Palette,
    pub font_path: Option<PathBuf>,
    home: PathBuf,
    colors: PathBuf,
    next_poll: Instant,
    pending: Option<Receiver<PreparedTheme>>,
}

impl LiveTheme {
    /// Watch the desktop without reading files or running commands in a UI frame.
    /// `home` selects Omarchy settings; `ctx` receives the initial fallback and
    /// background wakeups. Returns an independently owned theme watcher.
    pub fn new(home: PathBuf, ctx: &egui::Context) -> Self {
        let palette = Palette::default();
        palette.apply(ctx);
        install_fonts(ctx, None);
        let colors = std::env::var_os("EDITBAY_QA_THEME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state/omarchy/current/theme/colors.toml"));
        Self {
            palette,
            font_path: None,
            home,
            colors,
            next_poll: Instant::now(),
            pending: None,
        }
    }

    /// Accept ready theme data and schedule the next background lookup.
    /// `ctx` is the current native context. Returns immediately; invalid color
    /// files keep the previous palette and unchanged fonts are not reinstalled.
    pub fn poll(&mut self, ctx: &egui::Context) {
        if let Some(receiver) = &self.pending {
            match receiver.try_recv() {
                Ok(update) => {
                    self.pending = None;
                    if let Some(palette) = update.palette
                        && palette != self.palette
                    {
                        self.palette = palette;
                        palette.apply(ctx);
                    }
                    if let Some((path, bytes)) = update.font
                        && self.font_path.as_ref() != Some(&path)
                    {
                        self.font_path = Some(path);
                        install_fonts(ctx, Some(bytes));
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let now = Instant::now();
        if now >= self.next_poll && self.pending.is_none() {
            self.next_poll = now + Duration::from_secs(2);
            let (sender, receiver) = mpsc::channel();
            let colors = self.colors.clone();
            let home = self.home.clone();
            let wake = ctx.clone();
            match std::thread::Builder::new()
                .name("editbay-theme".into())
                .spawn(move || {
                    let palette = fs::read_to_string(colors)
                        .ok()
                        .and_then(|text| Palette::parse(&text));
                    let font = font_file(&home)
                        .and_then(|path| fs::read(&path).ok().map(|bytes| (path, bytes)));
                    let _ = sender.send(PreparedTheme { palette, font });
                    wake.request_repaint();
                }) {
                Ok(_) => self.pending = Some(receiver),
                Err(error) => eprintln!("editbay: theme worker: {error}"),
            }
        }
        ctx.request_repaint_after(self.next_poll.saturating_duration_since(now));
    }
}

fn font_file(home: &Path) -> Option<PathBuf> {
    let output = Command::new("omarchy")
        .args(["font", "current"])
        .env("HOME", home)
        .output()
        .ok();
    let named = output
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "sans-serif".into());
    let output = Command::new("fc-match")
        .args(["-f", "%{file}", &named])
        .output()
        .ok()?;
    let path = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
    (output.status.success()
        && fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 32 * 1024 * 1024))
    .then_some(path)
}

fn install_fonts(ctx: &egui::Context, bytes: Option<Vec<u8>>) {
    let mut fonts = FontDefinitions::default();
    if let Some(bytes) = bytes {
        fonts
            .font_data
            .insert("desktop".into(), Arc::new(FontData::from_owned(bytes)));
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .insert(0, "desktop".into());
        }
    }
    fonts.font_data.insert(
        "phosphor".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../../assets/phosphor/Phosphor-Light.ttf"
        ))),
    );
    fonts
        .families
        .insert(FontFamily::Name("phosphor".into()), vec!["phosphor".into()]);
    ctx.set_fonts(fonts);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_wcag(name: &str, p: Palette) {
        for (surf_name, bg) in [
            ("background", p.background),
            ("panel", p.panel),
            ("widget", p.widget),
            ("hover", p.hover),
            ("canvas", p.canvas),
            ("active_fill", p.active_fill()),
            ("selected_fill", p.selected_fill()),
        ] {
            for (fg_name, fg) in [
                ("foreground", p.foreground),
                ("muted", p.muted),
                ("accent", p.accent),
                ("error", p.error),
                ("warning", p.warning),
                ("success", p.success),
            ] {
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= 4.5,
                    "{name}: {fg_name} on {surf_name} failed WCAG AA ({ratio:.2} < 4.5)"
                );
            }
        }
        assert!(
            contrast_ratio(p.border, p.panel) >= 3.0,
            "{name}: border on panel contrast < 3.0"
        );
        assert!(
            contrast_ratio(p.progress_fill, p.canvas) >= 3.0,
            "{name}: progress_fill on canvas contrast < 3.0"
        );
    }

    #[test]
    fn wcag_contrast_holds_for_dark_light_and_adversarial_omarchy_themes() {
        assert_wcag("default_dark", Palette::default());
        let light = Palette::parse(
            "background='#f8f9fa'\nforeground='#212529'\naccent='#f9e2af'\nred='#f38ba8'\nyellow='#f9e2af'\ngreen='#a6e3a1'",
        )
        .unwrap();
        assert!(!light.dark);
        assert_wcag("light_pastel", light);

        let dark_low = Palette::parse(
            "background='#14161a'\nforeground='#404552'\naccent='#2a2f3a'\nred='#662222'\nyellow='#554400'\ngreen='#114422'",
        )
        .unwrap();
        assert!(dark_low.dark);
        assert_wcag("dark_low_contrast", dark_low);

        // Mid-luminance theme near WCAG crossover (L ~ 0.20) must choose light polarity
        let mid_light =
            Palette::parse("background='#7c7c7c'\nforeground='#111111'\naccent='#204080'").unwrap();
        assert!(!mid_light.dark);
        assert_wcag("mid_light", mid_light);
    }
}
