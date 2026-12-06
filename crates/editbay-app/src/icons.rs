//! Accessible custom-painted Phosphor Light icon buttons and glyph constants.
//!
//! All glyphs are verified against `assets/phosphor/Phosphor-Light.ttf` via unit tests.
//! Because buttons are custom-painted without passing Private Use Area (PUA) characters to
//! `egui::Button`, screen readers and AccessKit receive clean human-readable names.

use crate::theme::Palette;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontFamily, FontId, Pos2, Response, Sense, Stroke,
    StrokeKind, Ui, WidgetInfo, WidgetType, vec2,
};

pub const CLOSE: &str = "\u{E4F6}";
pub const REFRESH: &str = "\u{E094}";
pub const SCISSORS: &str = "\u{E412}";
pub const FILM_STRIP: &str = "\u{E792}";
pub const FOLDER_OPEN: &str = "\u{E256}";
pub const PLAY: &str = "\u{E3D0}";
pub const PAUSE: &str = "\u{E39E}";
pub const STOP: &str = "\u{E46C}";
pub const SKIP_BACK: &str = "\u{E434}";
pub const SKIP_FORWARD: &str = "\u{E438}";
pub const STEP_BACK: &str = "\u{E138}";
pub const STEP_FORWARD: &str = "\u{E13A}";
pub const KEYFRAME_PREV: &str = "\u{E130}";
pub const KEYFRAME_NEXT: &str = "\u{E132}";
pub const MARK_IN: &str = "\u{E05E}";
pub const MARK_OUT: &str = "\u{E060}";
pub const SNAP_KEYFRAME: &str = "\u{E2C4}";
pub const ADD_CLIP: &str = "\u{E3D4}";
pub const SPLIT_CLIP: &str = "\u{E876}";
pub const DELETE: &str = "\u{E4A6}";
pub const RENAME: &str = "\u{E3B4}";
pub const EXPORT: &str = "\u{E216}";
pub const OPEN_EXTERNAL: &str = "\u{E084}";
pub const CHECK: &str = "\u{E182}";
pub const WARNING: &str = "\u{E4E0}";
pub const PROHIBIT: &str = "\u{E3DE}";
pub const LIGHTNING: &str = "\u{E2DE}";
pub const SLIDERS: &str = "\u{E442}";
pub const FLAG: &str = "\u{E236}";
pub const DIAMOND: &str = "\u{E1FC}";
pub const CIRCLE: &str = "\u{E19A}";

/// Complete table of every Phosphor glyph used by EditBay (verified by `all_phosphor_glyphs_exist_in_bundled_font`).
pub const ALL_GLYPHS: &[(&str, &str)] = &[
    ("close", CLOSE),
    ("refresh", REFRESH),
    ("scissors", SCISSORS),
    ("film-strip", FILM_STRIP),
    ("folder-open", FOLDER_OPEN),
    ("play", PLAY),
    ("pause", PAUSE),
    ("stop", STOP),
    ("skip-back", SKIP_BACK),
    ("skip-forward", SKIP_FORWARD),
    ("step-back", STEP_BACK),
    ("step-forward", STEP_FORWARD),
    ("keyframe-prev", KEYFRAME_PREV),
    ("keyframe-next", KEYFRAME_NEXT),
    ("mark-in", MARK_IN),
    ("mark-out", MARK_OUT),
    ("snap-keyframe", SNAP_KEYFRAME),
    ("add-clip", ADD_CLIP),
    ("split-clip", SPLIT_CLIP),
    ("delete", DELETE),
    ("rename", RENAME),
    ("export", EXPORT),
    ("open-external", OPEN_EXTERNAL),
    ("check", CHECK),
    ("warning", WARNING),
    ("prohibit", PROHIBIT),
    ("lightning", LIGHTNING),
    ("sliders", SLIDERS),
    ("flag", FLAG),
    ("diamond", DIAMOND),
    ("circle", CIRCLE),
];

/// Paint a centered Phosphor glyph directly onto `ui`'s painter without emitting PUA text to AccessKit.
pub fn paint_glyph(ui: &Ui, center: Pos2, glyph: &str, size: f32, color: Color32) {
    ui.painter().text(
        center,
        Align2::CENTER_CENTER,
        glyph,
        FontId::new(size, FontFamily::Name("phosphor".into())),
        color,
    );
}

/// Custom-painted accessible icon-only button (`>= 28x28`), emitting zero PUA glyphs to AccessKit.
pub fn icon_button(
    ui: &mut Ui,
    palette: &Palette,
    glyph: &str,
    accessible_name: &str,
    tooltip: &str,
    disabled_tooltip: Option<&str>,
    enabled: bool,
) -> Response {
    paint_icon_control(
        ui,
        palette,
        glyph,
        accessible_name,
        tooltip,
        disabled_tooltip,
        enabled,
        None,
    )
}

/// Custom-painted accessible icon toggle button (`>= 28x28`) reporting `selected` state to AccessKit.
#[allow(clippy::too_many_arguments)]
pub fn icon_toggle_button(
    ui: &mut Ui,
    palette: &Palette,
    glyph: &str,
    accessible_name: &str,
    tooltip: &str,
    disabled_tooltip: Option<&str>,
    enabled: bool,
    selected: bool,
) -> Response {
    paint_icon_control(
        ui,
        palette,
        glyph,
        accessible_name,
        tooltip,
        disabled_tooltip,
        enabled,
        Some(selected),
    )
}

#[allow(clippy::too_many_arguments)]
fn paint_icon_control(
    ui: &mut Ui,
    palette: &Palette,
    glyph: &str,
    accessible_name: &str,
    tooltip: &str,
    disabled_tooltip: Option<&str>,
    enabled: bool,
    selected: Option<bool>,
) -> Response {
    let size = vec2(28.0, 28.0);
    let mut response = ui
        .add_enabled_ui(enabled, |ui| {
            let (rect, response) = ui.allocate_exact_size(size, Sense::click());
            let is_selected = selected.unwrap_or(false);
            let is_enabled = response.enabled();

            let (fill, stroke, icon_color) = if !is_enabled {
                (
                    palette.panel,
                    Stroke::new(1.0, palette.border),
                    palette.muted,
                )
            } else if is_selected {
                (
                    palette.selected_fill(),
                    Stroke::new(1.5, palette.accent),
                    palette.foreground,
                )
            } else if response.is_pointer_button_down_on() {
                (
                    palette.active_fill(),
                    Stroke::new(1.5, palette.accent),
                    palette.foreground,
                )
            } else if response.hovered() {
                (
                    palette.hover,
                    Stroke::new(1.0, palette.border),
                    palette.foreground,
                )
            } else {
                (
                    palette.widget,
                    Stroke::new(1.0, palette.border),
                    palette.foreground,
                )
            };

            if ui.is_rect_visible(rect) {
                let radius = CornerRadius::same(6);
                ui.painter()
                    .rect(rect, radius, fill, stroke, StrokeKind::Inside);
                if response.has_focus() {
                    ui.painter().rect_stroke(
                        rect.expand(1.5),
                        CornerRadius::same(7),
                        Stroke::new(2.0, palette.accent),
                        StrokeKind::Outside,
                    );
                }
                paint_glyph(ui, rect.center(), glyph, 16.0, icon_color);
            }

            response
        })
        .inner;

    let name_owned = accessible_name.to_owned();
    let is_enabled = response.enabled();
    response.widget_info(move || match selected {
        Some(sel) => WidgetInfo::selected(WidgetType::Button, is_enabled, sel, name_owned.clone()),
        None => WidgetInfo::labeled(WidgetType::Button, is_enabled, name_owned.clone()),
    });

    response = response.on_hover_text(tooltip);
    if let Some(disabled_tip) = disabled_tooltip {
        response = response.on_disabled_hover_text(disabled_tip);
    }

    // Show the same tooltip when focused via keyboard navigation (without mouse hover).
    if response.has_focus() && !response.hovered() {
        let tip_text = if response.enabled() {
            tooltip
        } else {
            disabled_tooltip.unwrap_or(tooltip)
        };
        let tip_id = response.id.with("focus-tooltip");
        egui::Area::new(tip_id)
            .order(egui::Order::Tooltip)
            .interactable(false)
            .fixed_pos(Pos2::new(
                response.rect.left(),
                response.rect.bottom() + 4.0,
            ))
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(tip_text);
                });
            });
    }

    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmap_lookup_format4(font_bytes: &[u8], codepoint: u32) -> u16 {
        let num_tables = u16::from_be_bytes([font_bytes[4], font_bytes[5]]) as usize;
        let mut cmap_off = None;
        for i in 0..num_tables {
            let rec = 12 + i * 16;
            if &font_bytes[rec..rec + 4] == b"cmap" {
                let off =
                    u32::from_be_bytes(font_bytes[rec + 8..rec + 12].try_into().unwrap()) as usize;
                cmap_off = Some(off);
                break;
            }
        }
        let cmap = &font_bytes[cmap_off.expect("cmap table")..];
        let num_sub = u16::from_be_bytes([cmap[2], cmap[3]]) as usize;
        for i in 0..num_sub {
            let rec = 4 + i * 8;
            let sub = u32::from_be_bytes(cmap[rec + 4..rec + 8].try_into().unwrap()) as usize;
            let fmt = u16::from_be_bytes([cmap[sub], cmap[sub + 1]]);
            if fmt != 4 || codepoint > 0xFFFF {
                continue;
            }
            let cp = codepoint as u16;
            let seg_count = (u16::from_be_bytes([cmap[sub + 6], cmap[sub + 7]]) / 2) as usize;
            let end_off = sub + 14;
            let start_off = end_off + 2 * seg_count + 2;
            let delta_off = start_off + 2 * seg_count;
            let range_off = delta_off + 2 * seg_count;
            for s in 0..seg_count {
                let end = u16::from_be_bytes([cmap[end_off + s * 2], cmap[end_off + s * 2 + 1]]);
                let start =
                    u16::from_be_bytes([cmap[start_off + s * 2], cmap[start_off + s * 2 + 1]]);
                if start == 0xFFFF {
                    break;
                }
                if cp >= start && cp <= end {
                    let delta =
                        i16::from_be_bytes([cmap[delta_off + s * 2], cmap[delta_off + s * 2 + 1]]);
                    let ro =
                        u16::from_be_bytes([cmap[range_off + s * 2], cmap[range_off + s * 2 + 1]]);
                    let gid = if ro == 0 {
                        (cp as i32 + delta as i32) as u16
                    } else {
                        let idx = range_off + s * 2 + ro as usize + (cp - start) as usize * 2;
                        let g = u16::from_be_bytes([cmap[idx], cmap[idx + 1]]);
                        if g == 0 {
                            0
                        } else {
                            (g as i32 + delta as i32) as u16
                        }
                    };
                    if gid != 0 {
                        return gid;
                    }
                }
            }
        }
        0
    }

    #[test]
    fn all_phosphor_glyphs_exist_in_bundled_font() {
        let font = include_bytes!("../../../assets/phosphor/Phosphor-Light.ttf");
        for &(name, glyph) in ALL_GLYPHS {
            let mut chars = glyph.chars();
            let ch = chars.next().expect("non-empty glyph");
            assert!(
                chars.next().is_none(),
                "icon '{name}' must be a single char"
            );
            let gid = cmap_lookup_format4(font, ch as u32);
            assert_ne!(
                gid, 0,
                "Phosphor icon '{name}' (U+{:04X}) mapped to .notdef in Phosphor-Light.ttf",
                ch as u32
            );
        }
    }
}
