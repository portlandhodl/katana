//! The infill patterns on offer. OrcaSlicer generates them; the pictures are its real
//! toolpaths for a 40 mm block at 15%, saved by the `draw_previews` test in `engine.rs`.
use crate::style::*;
use eframe::egui::*;
use std::{collections::HashMap, sync::LazyLock};

pub struct Pattern {
    /// OrcaSlicer's name for it.
    pub key: &'static str,
    pub name: &'static str,
    pub note: &'static str,
}
const fn p(key: &'static str, name: &'static str, note: &'static str) -> Pattern {
    Pattern { key, name, note }
}

/// "zigzag" is left out: at these settings it prints the same lines as "rectilinear".
pub const GROUPS: [(&str, &[Pattern]); 4] = [
    ("Strong in every direction", &[
        p("cubic", "Cubic", "Tilted cubes stacked on their corners. Strong and quick, a good first choice."),
        p("gyroid", "Gyroid", "Smooth waves, about equally strong every way. Slow to print."),
        p("quartercubic", "Quarter cubic", "Interlocking pyramids. Similar to Cubic."),
        p("3dhoneycomb", "3D honeycomb", "Cells that change shape as they rise. Slow to print."),
        p("crosshatch", "Cross hatch", "Straight lines that gradually swap direction. A little slower than Cubic."),
        p("tpmsd", "TPMS-D", "A curved, diamond-like surface. Slow to print."),
        p("tpmsfk", "TPMS-FK", "A curved, wavy lattice. Slow to print."),
    ]),
    ("Stiff and simple", &[
        p("grid", "Grid", "Two sets of straight lines. The nozzle crosses its own lines on each layer."),
        p("triangles", "Triangles", "Three sets of lines. Stiff against sideways loads."),
        p("tri-hexagon", "Tri-hexagon", "Triangles around hexagons. Stiff against sideways loads."),
        p("honeycomb", "Honeycomb", "Classic hexagons. The slowest, and uses the most filament."),
        p("rectilinear", "Rectilinear", "Parallel lines, turned on every layer."),
        p("alignedrectilinear", "Aligned lines", "Parallel lines that all run one way. Stiff along the lines, weak across them."),
        p("line", "Line", "Like Rectilinear, with slightly slanted lines."),
        p("crosszag", "Cross zag", "Zigzags that shift a little from layer to layer."),
        p("lockedzag", "Locked zag", "Separate zigzags near the surface and in the core, locked together."),
    ]),
    ("Saves filament", &[
        p("adaptivecubic", "Adaptive cubic", "Cubic that opens up away from the walls. Saves most on big parts."),
        p("supportcubic", "Support cubic", "Cubic that gets denser towards the top, mainly to hold it up."),
        p("lightning", "Lightning", "Only props up the top surface. Very light, but weak: not for parts that carry load."),
    ]),
    ("Flexible and decorative", &[
        p("concentric", "Concentric", "Follows the outline inwards. Good for flexible parts."),
        p("lateral-lattice", "Lateral lattice", "Leaning lines that make a lattice seen from the side."),
        p("lateral-honeycomb", "Lateral honeycomb", "Honeycomb seen from the side. Allows some twist."),
        p("hilbertcurve", "Hilbert curve", "One winding, maze-like line. Slow to print."),
        p("archimedeanchords", "Spiral", "Round spirals from the middle (Archimedean chords)."),
        p("octagramspiral", "Star spiral", "Eight-pointed stars growing from the middle."),
    ]),
];

pub fn find(key: &str) -> Option<&'static Pattern> {
    GROUPS.iter().flat_map(|g| g.1).find(|p| p.key == key)
}

/// Lines as x1, y1, x2, y2 out of 1000, for the layer below and then the layer itself.
type Picture = [Vec<[u16; 4]>; 2];
static PICTURES: LazyLock<HashMap<String, Picture>> =
    LazyLock::new(|| serde_json::from_str(include_str!("../assets/infill.json")).unwrap_or_default());

fn draw(painter: &Painter, r: Rect, key: &str) {
    painter.rect_filled(r, 6.0, INK);
    let Some(layers) = PICTURES.get(key) else { return };
    let at = |x: u16, y: u16| r.shrink(3.0).lerp_inside(vec2(x as f32, 1000.0 - y as f32) / 1000.0);
    let w = (r.width() / 45.0).max(1.0);
    for (lines, c) in layers.iter().zip([Color32::from_rgb(88, 60, 112), Color32::from_rgb(196, 140, 236)]) {
        painter.extend(lines.iter().map(|l| Shape::line_segment([at(l[0], l[1]), at(l[2], l[3])], Stroke::new(w, c))));
    }
}

fn tile(ui: &mut Ui, pattern: &Pattern, on: bool, w: f32) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(w, w + 20.0), Sense::click());
    if ui.is_rect_visible(r) {
        let edge = if on { Stroke::new(2.0, RED) } else if resp.hovered() { Stroke::new(1.0, DIM) } else { Stroke::new(1.0, EDGE) };
        let pic = Rect::from_min_size(r.min, vec2(w, w));
        draw(ui.painter(), pic, pattern.key);
        ui.painter().rect_stroke(pic, 6.0, edge, StrokeKind::Inside);
        let color = if on || resp.hovered() { Color32::WHITE } else { TEXT };
        ui.painter().text(r.center_bottom() - vec2(0.0, 2.0), Align2::CENTER_BOTTOM, pattern.name, FontId::proportional(11.0), color);
    }
    resp.on_hover_text(pattern.note).clicked()
}

/// `chosen` is None to use `preset`, the pattern that comes with the quality preset.
pub fn picker(ui: &mut Ui, chosen: &mut Option<&'static str>, preset: &str) {
    let name = |key: &str| find(key).map_or(key.to_string(), |p| p.name.to_string());
    let auto = format!("Automatic ({})", name(preset));
    let w = ui.available_width();
    let text = chosen.map_or(auto.clone(), name);
    let _list = ComboBox::from_id_salt("pattern").width(w).height(430.0).selected_text(text).show_ui(ui, |ui| {
        ui.selectable_value(chosen, None, auto);
        for (title, patterns) in &GROUPS {
            ui.add_space(4.0);
            ui.label(bold(*title, 12.5));
            let size = ((ui.available_width() - 22.0) / 3.0).clamp(70.0, 92.0);
            for row in patterns.chunks(3) {
                ui.horizontal(|ui| {
                    for p in row {
                        if tile(ui, p, *chosen == Some(p.key), size) {
                            *chosen = Some(p.key);
                            ui.close();
                        }
                    }
                });
            }
        }
    });
    #[cfg(debug_assertions)]
    ui.data_mut(|d| d.insert_temp(Id::unique("infill list"), _list.response.rect.center()));
    if let Some(p) = find(chosen.unwrap_or(preset)) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(72.0, 72.0), Sense::hover());
            draw(ui.painter(), r, p.key);
            ui.add(Label::new(dim(p.note)).wrap());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pattern_has_its_own_picture() {
        let all: Vec<_> = GROUPS.iter().flat_map(|g| g.1).collect();
        let keys: std::collections::HashSet<_> = all.iter().map(|p| p.key).collect();
        let pics: std::collections::HashSet<_> = all.iter().map(|p| &PICTURES[p.key]).collect();
        // Adaptive and support cubic look the same on the layer shown.
        assert_eq!((keys.len(), pics.len(), PICTURES.len()), (25, 24, 25));
        assert!(pics.iter().all(|p| !p[1].is_empty()));
    }
}
