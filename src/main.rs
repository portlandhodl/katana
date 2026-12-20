mod app;
mod camera;
mod engine;
mod gcode;
mod infill;
mod live;
mod mesh;
mod printer;
mod profiles;
mod single;
mod style;
mod view;

use eframe::egui;

fn main() -> eframe::Result {
    let open: Vec<std::path::PathBuf> = std::env::args_os().skip(1).map(|p| std::path::absolute(&p).unwrap_or(p.into())).collect();
    let pictures = cfg!(debug_assertions) && std::env::var_os("KATANA_SHOT").is_some();
    let listener = match single::socket().filter(|_| !pictures).map(|s| single::launch(&s, &open)) {
        Some(single::Launch::HandedOver) => return Ok(()),
        Some(single::Launch::Run(l)) => l,
        None => None,
    };
    let icon = style::icon(128);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Katana")
            .with_app_id("katana")
            .with_icon(icon)
            .with_inner_size([1320.0, 840.0])
            .with_min_inner_size([940.0, 620.0]),
        depth_buffer: 24,
        multisampling: 4,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native("katana", options, Box::new(|cc| Ok(Box::new(app::App::new(cc, open, listener)?))))
}
