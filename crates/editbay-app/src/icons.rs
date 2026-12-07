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
pub const SCISSORS: &str = "\u{EAE0}";
pub const FILM_STRIP: &str = "\u{E792}";
pub const FOLDER_OPEN: &str = "\u{E256}";
pub const PLAY: &str = "\u{E3D0}";
pub const PAUSE: &str = "\u{E39E}";
pub const STOP: &str = "\u{E46C}";
pub const SKIP_BACK: &str = "\u{E5A4}";
pub const SKIP_FORWARD: &str = "\u{E5A6}";
pub const STEP_BACK: &str = "\u{E138}";
pub const STEP_FORWARD: &str = "\u{E13A}";
pub const KEYFRAME_PREV: &str = "\u{E132}";
pub const KEYFRAME_NEXT: &str = "\u{E130}";
pub const MARK_IN: &str = "\u{E062}";
pub const MARK_OUT: &str = "\u{E064}";
pub const SNAP_KEYFRAME: &str = "\u{E680}";
pub const ADD_CLIP: &str = "\u{E3D4}";
pub const SPLIT_CLIP: &str = "\u{E872}";
pub const DELETE: &str = "\u{E4A6}";
pub const RENAME: &str = "\u{E3B4}";
pub const EXPORT: &str = "\u{EAF0}";
pub const OPEN_EXTERNAL: &str = "\u{E5DE}";
pub const CHECK: &str = "\u{E182}";
pub const WARNING: &str = "\u{E4E0}";
pub const PROHIBIT: &str = "\u{E3DE}";
pub const LIGHTNING: &str = "\u{E2DE}";
pub const SLIDERS: &str = "\u{E432}";
pub const FLAG: &str = "\u{E244}";
pub const DIAMOND: &str = "\u{E1EC}";
pub const CIRCLE: &str = "\u{E18A}";

/// Complete table of every Phosphor glyph used by EditBay, paired with its canonical
/// Phosphor Light ligature name (verified against `cmap` + `GSUB` by `all_phosphor_glyphs_exist_in_bundled_font`).
pub const ALL_GLYPHS: &[(&str, &str)] = &[
    ("x-light", CLOSE),
    ("arrows-clockwise-light", REFRESH),
    ("scissors-light", SCISSORS),
    ("film-strip-light", FILM_STRIP),
    ("folder-open-light", FOLDER_OPEN),
    ("play-light", PLAY),
    ("pause-light", PAUSE),
    ("stop-light", STOP),
    ("skip-back-light", SKIP_BACK),
    ("skip-forward-light", SKIP_FORWARD),
    ("caret-left-light", STEP_BACK),
    ("caret-right-light", STEP_FORWARD),
    ("caret-line-left-light", KEYFRAME_PREV),
    ("caret-line-right-light", KEYFRAME_NEXT),
    ("arrow-line-left-light", MARK_IN),
    ("arrow-line-right-light", MARK_OUT),
    ("magnet-light", SNAP_KEYFRAME),
    ("plus-light", ADD_CLIP),
    ("split-horizontal-light", SPLIT_CLIP),
    ("trash-light", DELETE),
    ("pencil-simple-light", RENAME),
    ("export-light", EXPORT),
    ("arrow-square-out-light", OPEN_EXTERNAL),
    ("check-light", CHECK),
    ("warning-light", WARNING),
    ("prohibit-light", PROHIBIT),
    ("lightning-light", LIGHTNING),
    ("sliders-light", SLIDERS),
    ("flag-light", FLAG),
    ("diamond-light", DIAMOND),
    ("circle-light", CIRCLE),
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
    let mut response = ui.add_enabled(enabled, |ui: &mut Ui| {
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let is_selected = selected.unwrap_or(false);
        let is_enabled = response.enabled();

        let (fill, stroke, icon_color) = if !is_enabled {
            // Let egui's single disabled opacity dim the widget cleanly without double-dimming.
            (
                palette.widget,
                Stroke::new(1.0, palette.border),
                palette.foreground,
            )
        } else if is_selected {
            let fill = if response.is_pointer_button_down_on() {
                palette.active_fill()
            } else if response.hovered() {
                palette.hover
            } else {
                palette.selected_fill()
            };
            (fill, Stroke::new(1.5, palette.accent), palette.foreground)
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
                    rect,
                    radius,
                    Stroke::new(2.0, palette.accent),
                    StrokeKind::Inside,
                );
            }
            paint_glyph(ui, rect.center(), glyph, 16.0, icon_color);
        }

        response
    });

    let name_owned = accessible_name.to_owned();
    let is_enabled = response.enabled();
    response.widget_info(move || match selected {
        Some(sel) => WidgetInfo::selected(WidgetType::Button, is_enabled, sel, name_owned.clone()),
        None => WidgetInfo::labeled(WidgetType::Button, is_enabled, name_owned.clone()),
    });

    response = response
        .on_hover_text(tooltip)
        .on_disabled_hover_text(disabled_tooltip.unwrap_or(tooltip));

    // Show the same tooltip when focused via keyboard navigation (without mouse hover).
    if response.has_focus() && !response.hovered() && ui.is_rect_visible(response.rect) {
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

    fn read_u16(buf: &[u8], off: usize) -> u16 {
        u16::from_be_bytes([buf[off], buf[off + 1]])
    }

    fn read_u32(buf: &[u8], off: usize) -> u32 {
        u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
    }

    fn find_sfnt_table<'a>(font_bytes: &'a [u8], tag: &[u8; 4]) -> &'a [u8] {
        let num_tables = read_u16(font_bytes, 4) as usize;
        for i in 0..num_tables {
            let rec = 12 + i * 16;
            if &font_bytes[rec..rec + 4] == tag {
                let off = read_u32(font_bytes, rec + 8) as usize;
                let len = read_u32(font_bytes, rec + 12) as usize;
                return &font_bytes[off..off + len];
            }
        }
        panic!("missing SFNT table {:?}", std::str::from_utf8(tag));
    }

    fn cmap_lookup_format4(font_bytes: &[u8], codepoint: u32) -> u16 {
        let cmap = find_sfnt_table(font_bytes, b"cmap");
        let num_sub = read_u16(cmap, 2) as usize;
        for i in 0..num_sub {
            let rec = 4 + i * 8;
            let sub = read_u32(cmap, rec + 4) as usize;
            let fmt = read_u16(cmap, sub);
            if fmt != 4 || codepoint > 0xFFFF {
                continue;
            }
            let cp = codepoint as u16;
            let seg_count = (read_u16(cmap, sub + 6) / 2) as usize;
            let end_off = sub + 14;
            let start_off = end_off + 2 * seg_count + 2;
            let delta_off = start_off + 2 * seg_count;
            let range_off = delta_off + 2 * seg_count;
            for s in 0..seg_count {
                let end = read_u16(cmap, end_off + s * 2);
                let start = read_u16(cmap, start_off + s * 2);
                if start == 0xFFFF {
                    break;
                }
                if cp >= start && cp <= end {
                    let delta = read_u16(cmap, delta_off + s * 2) as i16;
                    let ro = read_u16(cmap, range_off + s * 2);
                    let gid = if ro == 0 {
                        (cp as i32 + delta as i32) as u16
                    } else {
                        let idx = range_off + s * 2 + ro as usize + (cp - start) as usize * 2;
                        let g = read_u16(cmap, idx);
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

    fn gsub_ligature_map(font_bytes: &[u8]) -> std::collections::HashMap<String, u16> {
        let mut ascii_gid_to_ch = std::collections::HashMap::new();
        for cp in 0x20u32..=0x7Eu32 {
            let gid = cmap_lookup_format4(font_bytes, cp);
            if gid != 0 {
                ascii_gid_to_ch.insert(gid, char::from_u32(cp).unwrap());
            }
        }
        let gsub = find_sfnt_table(font_bytes, b"GSUB");
        let lookup_list = read_u16(gsub, 8) as usize;
        let lookup_count = read_u16(gsub, lookup_list) as usize;
        let mut out = std::collections::HashMap::new();
        for li in 0..lookup_count {
            let loff = lookup_list + read_u16(gsub, lookup_list + 2 + li * 2) as usize;
            let ltype = read_u16(gsub, loff);
            let sub_count = read_u16(gsub, loff + 4) as usize;
            if ltype != 4 {
                continue;
            }
            for si in 0..sub_count {
                let soff = loff + read_u16(gsub, loff + 6 + si * 2) as usize;
                let cov = soff + read_u16(gsub, soff + 2) as usize;
                let cfmt = read_u16(gsub, cov);
                let mut first_gids = Vec::new();
                if cfmt == 1 {
                    let cnt = read_u16(gsub, cov + 2) as usize;
                    for k in 0..cnt {
                        first_gids.push(read_u16(gsub, cov + 4 + k * 2));
                    }
                } else if cfmt == 2 {
                    let rcnt = read_u16(gsub, cov + 2) as usize;
                    for r in 0..rcnt {
                        let sg = read_u16(gsub, cov + 4 + r * 6);
                        let eg = read_u16(gsub, cov + 6 + r * 6);
                        for g in sg..=eg {
                            first_gids.push(g);
                        }
                    }
                }
                for (idx, fg) in first_gids.into_iter().enumerate() {
                    let lsoff = soff + read_u16(gsub, soff + 6 + idx * 2) as usize;
                    let lig_cnt = read_u16(gsub, lsoff) as usize;
                    for k in 0..lig_cnt {
                        let lig_off = lsoff + read_u16(gsub, lsoff + 2 + k * 2) as usize;
                        let lgid = read_u16(gsub, lig_off);
                        let comp_cnt = read_u16(gsub, lig_off + 2) as usize;
                        let mut name = String::new();
                        if let Some(&ch) = ascii_gid_to_ch.get(&fg) {
                            name.push(ch);
                        }
                        for c in 0..comp_cnt.saturating_sub(1) {
                            let cg = read_u16(gsub, lig_off + 4 + c * 2);
                            if let Some(&ch) = ascii_gid_to_ch.get(&cg) {
                                name.push(ch);
                            }
                        }
                        out.insert(name, lgid);
                    }
                }
            }
        }
        out
    }

    #[test]
    fn all_phosphor_glyphs_exist_in_bundled_font() {
        let font = include_bytes!("../../../assets/phosphor/Phosphor-Light.ttf");
        let ligatures = gsub_ligature_map(font);
        assert!(
            !ligatures.is_empty(),
            "GSUB ligature table must resolve Phosphor Light glyph names"
        );
        for &(ligature_name, glyph) in ALL_GLYPHS {
            let mut chars = glyph.chars();
            let ch = chars.next().expect("non-empty glyph");
            assert!(
                chars.next().is_none(),
                "icon '{ligature_name}' must be a single char"
            );
            let gid = cmap_lookup_format4(font, ch as u32);
            assert_ne!(
                gid, 0,
                "Phosphor icon '{ligature_name}' (U+{:04X}) mapped to .notdef in Phosphor-Light.ttf",
                ch as u32
            );
            let expected_gid = ligatures.get(ligature_name).copied().unwrap_or_else(|| {
                panic!("Phosphor ligature '{ligature_name}' not found in GSUB table")
            });
            assert_eq!(
                gid, expected_gid,
                "Phosphor icon '{ligature_name}' (U+{:04X}) resolved to gid {gid}, expected gid {expected_gid}",
                ch as u32
            );
        }
    }
}
