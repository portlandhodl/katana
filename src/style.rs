//! Colours, fonts and small drawn pieces that give Katana its look.
use eframe::egui::*;

pub const INK: Color32 = Color32::from_rgb(13, 15, 19);
pub const PANEL: Color32 = Color32::from_rgb(20, 23, 29);
pub const CARD: Color32 = Color32::from_rgb(28, 32, 40);
pub const FIELD: Color32 = Color32::from_rgb(38, 43, 53);
pub const HOVER: Color32 = Color32::from_rgb(49, 55, 67);
pub const EDGE: Color32 = Color32::from_rgb(45, 51, 62);
pub const TEXT: Color32 = Color32::from_rgb(232, 235, 240);
pub const DIM: Color32 = Color32::from_rgb(154, 163, 177);
pub const RED: Color32 = Color32::from_rgb(232, 72, 56);
pub const RED_HOT: Color32 = Color32::from_rgb(246, 94, 76);
pub const GREEN: Color32 = Color32::from_rgb(84, 200, 140);
pub const AMBER: Color32 = Color32::from_rgb(240, 180, 80);

pub fn apply(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    for (name, file, family) in [
        ("body", "NotoSans-Regular.ttf", FontFamily::Proportional),
        ("bold", "NotoSans-SemiBold.ttf", FontFamily::Name("bold".into())),
    ] {
        let mut list = fonts.families[&FontFamily::Proportional].clone();
        if let Ok(b) = std::fs::read(format!("/usr/share/fonts/truetype/noto/{file}")) {
            fonts.font_data.insert(name.into(), std::sync::Arc::new(FontData::from_owned(b)));
            list.insert(0, name.into());
        }
        fonts.families.insert(family, list);
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(12.0)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Heading, FontId::new(17.0, FontFamily::Name("bold".into()))),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 7.0);
        s.spacing.interact_size.y = 32.0;
        s.spacing.slider_rail_height = 5.0;
        s.spacing.scroll = style::ScrollStyle::thin();
        let v = &mut s.visuals;
        *v = Visuals::dark();
        v.panel_fill = PANEL;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1.0, EDGE);
        v.window_corner_radius = CornerRadius::same(14);
        v.menu_corner_radius = CornerRadius::same(10);
        v.extreme_bg_color = FIELD;
        v.selection.bg_fill = RED;
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        v.slider_trailing_fill = true;
        v.hyperlink_color = RED_HOT;
        let w = &mut v.widgets;
        for (st, fill, text) in [
            (&mut w.noninteractive, CARD, TEXT),
            (&mut w.inactive, FIELD, TEXT),
            (&mut w.hovered, HOVER, Color32::WHITE),
            (&mut w.active, HOVER, Color32::WHITE),
            (&mut w.open, HOVER, Color32::WHITE),
        ] {
            st.bg_fill = fill;
            st.weak_bg_fill = fill;
            st.fg_stroke = Stroke::new(1.0, text);
            st.bg_stroke = Stroke::NONE;
            st.corner_radius = CornerRadius::same(8);
            st.expansion = 0.0;
        }
        w.noninteractive.bg_stroke = Stroke::new(1.0, EDGE);
        w.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(64, 71, 86));
        w.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(104, 114, 134));
        w.active.bg_stroke = w.hovered.bg_stroke;
    });
}

pub fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, FontFamily::Name("bold".into())))
}
pub fn dim(text: impl Into<String>) -> RichText {
    RichText::new(text).color(DIM).size(12.5)
}

pub fn card<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, EDGE))
        .corner_radius(12)
        .inner_margin(14)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !title.is_empty() {
                ui.label(bold(title, 14.5));
                ui.add_space(2.0);
            }
            add(ui)
        })
        .inner
}

pub fn primary(ui: &mut Ui, enabled: bool, text: &str) -> Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        (w.inactive.weak_bg_fill, w.hovered.weak_bg_fill, w.active.weak_bg_fill) = (RED, RED_HOT, RED);
        (w.inactive.bg_stroke, w.hovered.bg_stroke, w.active.bg_stroke) = (Stroke::NONE, Stroke::NONE, Stroke::NONE);
        let size = vec2(ui.available_width(), 42.0);
        ui.add_enabled_ui(enabled, |ui| ui.add_sized(size, Button::new(bold(text, 15.0).color(Color32::WHITE)))).inner
    })
    .inner
}

/// A row of mutually exclusive choices.
pub fn tabs<T: Copy + PartialEq>(ui: &mut Ui, current: &mut T, items: &[(T, &str, bool)]) {
    Frame::new().fill(INK).corner_radius(10).inner_margin(3).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            for (value, label, enabled) in items {
                let on = *current == *value;
                let b = Button::new(RichText::new(*label).color(if on { Color32::WHITE } else { DIM }))
                    .fill(if on { HOVER } else { Color32::TRANSPARENT })
                    .stroke(Stroke::NONE)
                    .min_size(vec2(96.0, 28.0));
                if ui.add_enabled(*enabled, b).clicked() {
                    *current = *value;
                }
            }
        });
    });
}

/// The mark: a blade crossing a layered block.
fn mark(p: [f32; 2]) -> Option<[u8; 3]> {
    let [x, y] = p;
    // Distance along and across a blade running corner to corner, slightly curved.
    let (along, across) = ((x - y) * 0.7071, (x + y - 1.0) * 0.7071);
    let curve = across + 0.22 * (along * along) - 0.02;
    if along.abs() < 0.56 && curve.abs() < 0.036 * (1.0 - (along / 0.56).max(0.0).powi(6)) {
        return Some(if along < -0.30 { [60, 66, 78] } else { [240, 243, 247] });
    }
    if curve.abs() < 0.075 {
        return None;
    }
    let inside = (0.2..0.8).contains(&x) && (0.2..0.8).contains(&y);
    (inside && ((y - 0.2) / 0.12).fract() < 0.72).then_some(if curve > 0.0 { [232, 72, 56] } else { [186, 50, 42] })
}

pub fn logo(ui: &mut Ui, size: f32) {
    let id = Id::unique("katana logo");
    let tex = ui.data(|d| d.get_temp::<TextureHandle>(id)).unwrap_or_else(|| {
        let i = icon(96);
        let img = ColorImage::from_rgba_unmultiplied([96, 96], &i.rgba);
        let t = ui.ctx().load_texture("logo", img, TextureOptions::LINEAR);
        ui.data_mut(|d| d.insert_temp(id, t.clone()));
        t
    });
    ui.image((tex.id(), vec2(size, size)));
}

pub fn icon(n: u32) -> IconData {
    let mut rgba = vec![];
    for py in 0..n {
        for px in 0..n {
            let (mut c, mut hits) = ([0u32; 3], 0);
            for s in 0..16 {
                let at = |v: u32, o: u32| (v as f32 + (o as f32 + 0.5) / 4.0) / n as f32;
                if let Some(m) = mark([at(px, s % 4), at(py, s / 4)]) {
                    hits += 1;
                    (0..3).for_each(|i| c[i] += m[i] as u32);
                }
            }
            rgba.extend(c.map(|v| (v / hits.max(1)) as u8));
            rgba.push((hits * 255 / 16) as u8);
        }
    }
    IconData { rgba, width: n, height: n }
}
