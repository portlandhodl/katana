use crate::{
    camera,
    engine::{Engine, Settings, Sliced, PLATES, PRINTER},
    gcode::{self, Toolpath, KINDS},
    infill,
    live::{self, Live, Progress},
    mesh::{Mesh, Transform},
    printer::{self, Cmd, Job, Link, Printer, Shared, Status, Tray},
    profiles::{compatible, infill_pattern},
    single,
    style::*,
    view::{Camera, Renderer, Scene, BED, CENTRE, MAX_HEIGHT},
};
use eframe::{
    egui::{self, *},
    egui_glow, glow,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        mpsc::{channel, Receiver, Sender},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Prepare,
    Preview,
    /// Only used by the buttons at the top: the live view belongs to the window, not a tab.
    Live,
}

struct Model {
    path: PathBuf,
    name: String,
    mesh: Mesh,
    /// 3MF files are sliced as they are, so they can't be turned or resized here.
    fixed: bool,
}

struct Result_ {
    file: PathBuf,
    made_with: (Settings, Transform),
    path: Arc<Toolpath>,
    infill: String,
    warnings: Vec<String>,
}

enum Msg {
    Engine(Result<Engine, String>),
    Model(u64, Result<Model, String>),
    Sliced(u64, Result<Result_, String>),
    Found(Result<Printer, String>),
    /// Files to open: the first one in the tab with this number, or all in new tabs.
    Files(Option<u64>, Vec<PathBuf>),
    Nothing,
    /// The print sent before Katana was last closed.
    Recalled(Box<Live>),
    /// Katana was started again with these files.
    Launched(Vec<PathBuf>),
}

enum Dialog {
    None,
    Setup { host: String, code: String, busy: bool, error: String },
    Print { slot: Option<Tray>, override_kind: bool, level_bed: bool, checked: bool },
    Stop,
}

/// Everything belonging to one tab.
struct Doc {
    /// Changes when another model is opened, so a slice of the previous one is ignored.
    id: u64,
    /// A file waiting for the engine to load.
    waiting: Option<PathBuf>,
    name: String,
    camera: Camera,
    settings: Settings,
    transform: Transform,
    model: Option<Model>,
    /// Size of the model as placed.
    size: [f32; 3],
    loading: bool,
    slicing: bool,
    sliced: Option<Result_>,
    error: String,
    stage: Stage,
    layer: usize,
}
impl Doc {
    fn new(id: u64, settings: Settings) -> Self {
        Self {
            id,
            waiting: None,
            name: "New tab".into(),
            camera: Camera::default(),
            settings,
            transform: Transform::default(),
            model: None,
            size: [0.0; 3],
            loading: false,
            slicing: false,
            sliced: None,
            error: String::new(),
            stage: Stage::Prepare,
            layer: 0,
        }
    }
    fn empty(&self) -> bool {
        self.model.is_none() && !self.loading
    }
    /// The model where it will be printed.
    fn place(&mut self) -> Option<Mesh> {
        let placed = self.model.as_ref()?.mesh.placed(self.transform, CENTRE);
        let (lo, hi) = placed.bounds();
        self.size = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
        Some(placed)
    }
}

pub struct App {
    ctx: Context,
    renderer: Arc<Mutex<Renderer>>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    engine: Option<Result<Arc<Engine>, String>>,
    processes: Vec<String>,
    filaments: Vec<String>,
    filter: String,
    /// One per tab; never empty.
    docs: Vec<Doc>,
    active: usize,
    /// Scroll the tab strip to the current tab.
    reveal: bool,
    /// Counts models opened, so each has its own number.
    generation: u64,
    /// Held while slicing, so tabs take turns.
    turn: Arc<Mutex<()>>,
    printer: Option<Printer>,
    shared: Arc<Mutex<Shared>>,
    commands: Option<Sender<Cmd>>,
    dialog: Dialog,
    cache: PathBuf,
    /// The live view is open.
    watching: bool,
    live: Option<Live>,
    live_camera: Camera,
    updated: Instant,
    video: Option<camera::Camera>,
    picture: Option<TextureHandle>,
    #[cfg(debug_assertions)]
    shot: Shot,
}

impl App {
    pub fn new(cc: &eframe::CreationContext, open: Vec<PathBuf>, listener: Option<std::os::unix::net::UnixListener>) -> Result<Self, String> {
        apply(&cc.egui_ctx);
        let gl = cc.gl.as_ref().ok_or("OpenGL isn't available")?;
        let (tx, rx) = channel();
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let cache = std::env::var_os("XDG_CACHE_HOME").map_or(home.join(".cache"), PathBuf::from);
        let mut app = Self {
            ctx: cc.egui_ctx.clone(),
            renderer: Arc::new(Mutex::new(Renderer::new(gl)?)),
            tx,
            rx,
            engine: None,
            processes: vec![],
            filaments: vec![],
            filter: String::new(),
            docs: vec![Doc::new(0, Settings {
                process: "0.20mm Standard @BBL X1C".into(),
                filament: "Bambu PLA Basic @BBL X1C".into(),
                plate: PLATES[0].into(),
                infill: 15,
                pattern: None,
                supports: false,
            })],
            active: 0,
            reveal: false,
            generation: 0,
            turn: Default::default(),
            printer: Printer::load(),
            shared: Default::default(),
            commands: None,
            dialog: Dialog::None,
            cache: cache.join("katana").join(std::process::id().to_string()),
            watching: false,
            live: None,
            live_camera: Camera::default(),
            updated: Instant::now(),
            video: None,
            picture: None,
            #[cfg(debug_assertions)]
            shot: Shot::default(),
        };
        app.work(|| {
            let dir = std::env::var_os("ENGINE_DIR").map_or(Path::new(env!("CARGO_MANIFEST_DIR")).join("engine"), PathBuf::from);
            Msg::Engine(Engine::open(&dir))
        });
        let kept = cache.join("katana");
        app.work(move || live::recall(&kept).map_or(Msg::Nothing, |l| Msg::Recalled(l.into())));
        app.open(None, open);
        if let Some(l) = listener {
            let (tx, ctx) = (app.tx.clone(), app.ctx.clone());
            single::listen(l, move |files| {
                let ok = tx.send(Msg::Launched(files)).is_ok();
                ctx.request_repaint();
                ok
            });
        }
        // Only once set up: connecting without a saved printer and code opens the setup dialog.
        if app.printer.is_some() && printer::access_code().is_some() {
            app.connect();
        }
        Ok(app)
    }

    fn work(&self, f: impl FnOnce() -> Msg + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
    }

    fn new_dir(&self, id: u64, kind: &str) -> Result<PathBuf, String> {
        let dir = self.cache.join(format!("{id}-{kind}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(dir)
    }

    /// Opens files in tabs: the first in tab `into` if given, or in the current one if it's empty.
    fn open(&mut self, into: Option<u64>, files: Vec<PathBuf>) {
        let mut first = None;
        for (n, path) in files.into_iter().enumerate() {
            let here = Some(self.active).filter(|i| self.docs[*i].empty());
            let wanted = into.filter(|_| n == 0).and_then(|id| self.docs.iter().position(|d| d.id == id && !d.slicing && !d.loading));
            let i = wanted.or(here).unwrap_or_else(|| {
                self.docs.push(Doc::new(0, self.docs[self.active].settings.clone()));
                self.docs.len() - 1
            });
            self.generation += 1;
            let d = &mut self.docs[i];
            d.id = self.generation;
            d.name = path.file_stem().unwrap_or_default().to_string_lossy().trim_end_matches(".gcode").into();
            d.waiting = Some(path);
            d.loading = true;
            d.error.clear();
            first.get_or_insert(i);
        }
        // An open dialog is about the current tab, so stay on it.
        if let (Some(i), Dialog::None) = (first, &self.dialog) {
            self.activate(i);
        }
        self.load();
    }

    /// Starts loading the files that were waiting for the engine.
    fn load(&mut self) {
        let Some(engine) = self.engine.clone() else { return };
        for i in 0..self.docs.len() {
            let Some(path) = self.docs[i].waiting.take() else { continue };
            let (id, name) = (self.docs[i].id, self.docs[i].name.clone());
            let engine = match &engine {
                Ok(e) => e.clone(),
                Err(_) => {
                    // The settings card says what's wrong with the engine.
                    self.docs[i].loading = false;
                    continue;
                }
            };
            let dir = self.new_dir(id, "open");
            self.work(move || {
                let load = || -> Result<Model, String> {
                    let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
                    let mesh = match ext.as_str() {
                        "stl" => Mesh::load_stl(&path)?,
                        "3mf" => engine.read_3mf(&dir?, &path)?,
                        _ => return Err("Katana opens STL and 3MF files".into()),
                    };
                    Ok(Model { path, name, mesh, fixed: ext == "3mf" })
                };
                Msg::Model(id, load())
            });
        }
    }

    fn pick(&self, into: Option<u64>) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new().add_filter("3D models", &["stl", "3mf", "STL", "3MF"]);
            let files = if into.is_some() { dialog.pick_file().map(|f| vec![f]) } else { dialog.pick_files() };
            if let Some(f) = files {
                let _ = tx.send(Msg::Files(into, f));
                ctx.request_repaint();
            }
        });
    }

    fn activate(&mut self, i: usize) {
        self.active = i;
        self.reveal = true;
        self.filter.clear();
        self.place();
        self.watch(false);
    }

    /// Opens or closes the live view. The camera runs only while it's open.
    fn watch(&mut self, on: bool) {
        self.watching = on;
        let path = if on { self.live.as_ref().map(|l| &l.path) } else { self.docs[self.active].sliced.as_ref().map(|s| &s.path) };
        if let Some(p) = path {
            self.renderer.lock().unwrap().set_paths(p.segs.clone());
        }
        (self.video, self.picture) = (None, None);
    }
    fn start_video(&mut self) {
        if let (Some(p), Some(code)) = (self.printer.clone(), printer::access_code()) {
            let ctx = self.ctx.clone();
            self.video = Some(camera::Camera::start(p, code, move || ctx.request_repaint()));
        }
    }

    fn close(&mut self, i: usize) {
        let old = self.docs.remove(i);
        if self.docs.is_empty() {
            self.docs.push(Doc::new(0, old.settings));
        }
        let next = if i < self.active { self.active - 1 } else { self.active };
        self.activate(next.min(self.docs.len() - 1));
    }

    /// Draws the current tab's model where it is now.
    fn place(&mut self) {
        if let Some(placed) = self.docs[self.active].place() {
            self.renderer.lock().unwrap().set_model(&placed);
        }
    }

    fn fits(&self) -> bool {
        self.docs[self.active].size[0] <= BED && self.docs[self.active].size[1] <= BED && self.docs[self.active].size[2] <= MAX_HEIGHT
    }

    fn slice(&mut self) {
        let (Some(m), Some(Ok(engine))) = (&self.docs[self.active].model, self.engine.clone()) else { return };
        let placed = (!m.fixed).then(|| m.mesh.placed(self.docs[self.active].transform, CENTRE));
        let original = m.path.clone();
        let (settings, transform, id) = (self.docs[self.active].settings.clone(), self.docs[self.active].transform, self.docs[self.active].id);
        let (dir, turn) = (self.new_dir(id, "slice"), self.turn.clone());
        self.docs[self.active].slicing = true;
        self.docs[self.active].sliced = None;
        self.docs[self.active].error.clear();
        self.docs[self.active].stage = Stage::Prepare;
        self.work(move || {
            let run = || -> Result<Result_, String> {
                let dir = dir?;
                let input = match placed {
                    Some(mesh) => {
                        let p = dir.join("model.stl");
                        mesh.save_stl(&p)?;
                        p
                    }
                    None => original,
                };
                let Sliced { gcode, warnings } = {
                    let _turn = turn.lock().unwrap_or_else(|e| e.into_inner());
                    engine.slice(&dir, &input, &settings)?
                };
                let path = gcode::parse(&gcode);
                if path.segs.is_empty() {
                    return Err("The sliced file has nothing to print".into());
                }
                let used = settings.pattern.unwrap_or_else(|| infill_pattern(&engine.profiles.process, &settings.process));
                let infill = match settings.infill {
                    0 => "None".into(),
                    100 => "Solid".into(),
                    n => format!("{} {n}%", infill::find(used).map_or(used, |p| p.name)),
                };
                Ok(Result_ { infill, file: dir.join("out.gcode.3mf"), made_with: (settings, transform), path: path.into(), warnings })
            };
            Msg::Sliced(id, run())
        });
    }

    /// The slice, if it still matches what's on screen.
    fn current(&self) -> Option<&Result_> {
        self.docs[self.active].sliced.as_ref().filter(|s| s.made_with == (self.docs[self.active].settings.clone(), self.docs[self.active].transform))
    }

    fn receive(&mut self) {
        let waiting: Vec<Msg> = self.rx.try_iter().collect();
        for msg in waiting {
            match msg {
                Msg::Engine(Ok(e)) => {
                    self.processes = compatible(&e.profiles.process, PRINTER);
                    self.filaments = compatible(&e.profiles.filament, PRINTER);
                    self.engine = Some(Ok(Arc::new(e)));
                }
                Msg::Engine(Err(e)) => self.engine = Some(Err(e)),
                Msg::Nothing => {}
                Msg::Recalled(l) => {
                    self.live.get_or_insert(*l);
                }
                Msg::Files(into, files) => self.open(into, files),
                Msg::Launched(files) => {
                    self.open(None, files);
                    for c in [ViewportCommand::Minimized(false), ViewportCommand::Focus] {
                        self.ctx.send_viewport_cmd(c);
                    }
                }
                Msg::Model(id, r) => {
                    let Some(i) = self.docs.iter().position(|d| d.id == id) else { continue };
                    let d = &mut self.docs[i];
                    d.loading = false;
                    match r {
                        Ok(m) => {
                            d.model = Some(m);
                            d.transform = Transform::default();
                            d.sliced = None;
                            d.stage = Stage::Prepare;
                            d.place();
                            let biggest = d.size.iter().fold(0f32, |a, b| a.max(*b));
                            d.camera = Camera { dist: (biggest * 2.6).clamp(160.0, 560.0), target: [CENTRE.0, CENTRE.1, d.size[2] * 0.4], ..Default::default() };
                            if i == self.active {
                                self.place();
                            }
                        }
                        Err(e) => {
                            d.error = e;
                            // The model that was open before is still there.
                            if let Some(m) = &d.model {
                                d.name = m.name.clone();
                            }
                        }
                    }
                }
                Msg::Sliced(id, r) => {
                    let Some(i) = self.docs.iter().position(|d| d.id == id) else { continue };
                    let d = &mut self.docs[i];
                    d.slicing = false;
                    match r {
                        Ok(s) => {
                            if i == self.active && !self.watching {
                                self.renderer.lock().unwrap().set_paths(s.path.segs.clone());
                            }
                            d.layer = s.path.layers.len() - 1;
                            d.sliced = Some(s);
                            d.stage = Stage::Preview;
                        }
                        Err(e) => d.error = e,
                    }
                }
                Msg::Found(r) => {
                    if let Dialog::Setup { code, busy, error, .. } = &mut self.dialog {
                        *busy = false;
                        let saved = r.and_then(|p| {
                            if !code.trim().is_empty() {
                                printer::save_access_code(code)?;
                            }
                            p.save()?;
                            Ok(p)
                        });
                        match saved {
                            Ok(p) => {
                                self.printer = Some(p);
                                self.dialog = Dialog::None;
                                self.connect();
                            }
                            Err(e) => *error = e,
                        }
                    }
                }
            }
        }
        self.load();
    }

    fn connect(&mut self) {
        let Some(p) = self.printer.clone() else { return self.setup() };
        let Some(code) = printer::access_code() else { return self.setup() };
        self.send(Cmd::Disconnect);
        // A fresh slot, so an old connection winding down can't overwrite the new one.
        self.shared = Default::default();
        let ctx = self.ctx.clone();
        self.commands = Some(printer::start(p, code, self.shared.clone(), move || ctx.request_repaint()));
    }
    fn setup(&mut self) {
        let host = self.printer.as_ref().map(|p| p.host.clone()).unwrap_or_default();
        self.dialog = Dialog::Setup { host, code: String::new(), busy: false, error: String::new() };
    }
    fn send(&self, c: Cmd) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(c);
        }
    }

    // ---- What's on screen ----

    fn top_bar(&mut self, ui: &mut Ui, shared: &Shared) {
        ui.horizontal_centered(|ui| {
            logo(ui, 30.0);
            ui.label(bold("KATANA", 17.0).extra_letter_spacing(3.0).color(Color32::WHITE));
            ui.add_space(22.0);
            let ready = self.docs[self.active].sliced.is_some();
            let was = if self.watching { Stage::Live } else { self.docs[self.active].stage };
            let mut now = was;
            tabs(ui, &mut now, &[(Stage::Prepare, "Prepare", true), (Stage::Preview, "Preview", ready), (Stage::Live, "Live", self.printer.is_some())]);
            if now != was {
                if now != Stage::Live {
                    self.docs[self.active].stage = now;
                }
                self.watch(now == Stage::Live);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (color, text) = match &shared.link {
                    Link::Off => (DIM, "Printer not connected".to_string()),
                    Link::Connecting => (AMBER, "Connecting…".into()),
                    Link::Lost(_) => (RED, "Printer disconnected".into()),
                    Link::On => (GREEN, shared.status.as_ref().map_or("Connected".into(), |s| state_name(s).into())),
                };
                ui.label(RichText::new(text).color(TEXT).size(13.0));
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.5, color);
            });
        });
    }

    fn shortcuts(&mut self, ui: &mut Ui) {
        if !matches!(self.dialog, Dialog::None) {
            return;
        }
        let key = |m, k| ui.input_mut(|i| i.consume_key(m, k));
        let n = self.docs.len();
        if key(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab) {
            self.activate((self.active + n - 1) % n);
        } else if key(Modifiers::CTRL, Key::Tab) {
            self.activate((self.active + 1) % n);
        } else if key(Modifiers::CTRL, Key::W) {
            self.close(self.active);
        } else if key(Modifiers::CTRL, Key::O) {
            self.pick(None);
        }
    }

    /// One tab per open model.
    fn tab_strip(&mut self, ui: &mut Ui) {
        let (mut go, mut shut, mut add) = (None, None, false);
        ScrollArea::horizontal().auto_shrink(false).scroll_bar_visibility(scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (i, d) in self.docs.iter().enumerate() {
                    let on = i == self.active && !self.watching;
                    let color = if on { Color32::WHITE } else { DIM };
                    let name = ui.painter().layout_no_wrap(d.name.clone(), FontId::proportional(13.5), color);
                    let width = name.size().x.min(190.0);
                    let (rect, r) = ui.allocate_exact_size(vec2(width + 66.0, 36.0), Sense::click());
                    let r = r.on_hover_text(d.model.as_ref().map_or(d.name.clone(), |m| m.path.display().to_string()));
                    r.widget_info(|| WidgetInfo::selected(Role::Button, true, on, &d.name));
                    let fill = if on { PANEL } else if r.hovered() { CARD } else { Color32::TRANSPARENT };
                    ui.painter().rect_filled(rect, CornerRadius { nw: 9, ne: 9, sw: 0, se: 0 }, fill);
                    if on {
                        ui.painter().rect_filled(Rect::from_min_size(rect.left_top() + vec2(9.0, 0.0), vec2(rect.width() - 18.0, 2.0)), 1.0, RED);
                    }
                    let dot = pos2(rect.left() + 17.0, rect.center().y);
                    if d.loading || d.slicing {
                        Spinner::new().paint_at(ui, Rect::from_center_size(dot, Vec2::splat(12.0)));
                    } else {
                        let c = if !d.error.is_empty() { RED_HOT } else if d.sliced.is_some() { GREEN } else { EDGE };
                        ui.painter().circle_filled(dot, 4.0, c);
                    }
                    let text = Rect::from_min_size(pos2(rect.left() + 30.0, rect.center().y - name.size().y / 2.0), vec2(width, name.size().y));
                    // Long names fade out at the end.
                    ui.painter().with_clip_rect(text.intersect(ui.clip_rect())).galley(text.min, name.clone(), color);
                    if name.size().x > width {
                        let back = if fill == Color32::TRANSPARENT { INK } else { fill };
                        for k in 0..18 {
                            let x = text.right() - 18.0 + k as f32;
                            ui.painter().vline(x + 0.5, text.y_range(), Stroke::new(1.0, back.gamma_multiply(k as f32 / 17.0)));
                        }
                    }
                    let cross = Rect::from_center_size(pos2(rect.right() - 18.0, rect.center().y), Vec2::splat(20.0));
                    let x = ui.interact(cross, r.id.with("close"), Sense::click()).on_hover_text("Close (Ctrl+W)");
                    x.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Close {}", d.name)));
                    if x.hovered() {
                        ui.painter().rect_filled(cross, 6.0, HOVER);
                    }
                    let c = cross.center();
                    for s in [1.0, -1.0] {
                        ui.painter().line_segment([c + vec2(-3.5, -3.5 * s), c + vec2(3.5, 3.5 * s)], Stroke::new(1.4, if x.hovered() { TEXT } else { DIM }));
                    }
                    if x.clicked() || r.middle_clicked() {
                        shut = Some(i);
                    } else if r.clicked() {
                        go = Some(i);
                    }
                    if on && std::mem::replace(&mut self.reveal, false) {
                        ui.scroll_to_rect(rect, None);
                    }
                }
                add = ui.add(Button::new(RichText::new("+").size(18.0).color(DIM)).frame(false).min_size(vec2(32.0, 32.0))).on_hover_text("Open models in new tabs (Ctrl+O)").clicked();
            });
        });
        if let Some(i) = shut {
            self.close(i);
        } else if let Some(i) = go {
            self.activate(i);
        }
        if add {
            self.pick(None);
        }
    }

    fn side(&mut self, ui: &mut Ui, shared: &Shared) {
        if self.watching {
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                self.printer_card(ui, shared);
                self.live_card(ui, shared);
            });
            return;
        }
        let bottom = 58.0;
        let height = ui.available_height() - bottom;
        ScrollArea::vertical().max_height(height).auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            match self.docs[self.active].stage {
                Stage::Prepare => {
                    self.model_card(ui);
                    self.settings_card(ui);
                }
                _ => self.result_card(ui),
            }
            if !self.docs[self.active].error.is_empty() {
                card(ui, "", |ui| ui.label(RichText::new(&self.docs[self.active].error).color(RED_HOT)));
            }
            self.printer_card(ui, shared);
        });
        ui.add_space(6.0);
        self.main_button(ui, shared);
    }

    fn main_button(&mut self, ui: &mut Ui, shared: &Shared) {
        if self.docs[self.active].slicing {
            primary(ui, false, "Slicing…");
            return;
        }
        if self.docs[self.active].stage == Stage::Preview && self.current().is_some() {
            let ready = matches!(shared.link, Link::On) && shared.status.as_ref().is_some_and(Status::ready) && shared.upload.is_none();
            let label = match (&shared.link, shared.status.as_ref()) {
                (Link::On, _) if shared.upload.is_some() => "Sending…",
                (Link::On, Some(s)) if s.busy() => "Printer is busy",
                (Link::Connecting, _) | (Link::On, None) => "Connecting…",
                (Link::On, _) => "Print…",
                _ => "Connect printer",
            };
            let offline = matches!(shared.link, Link::Off | Link::Lost(_));
            if primary(ui, ready || offline, label).clicked() {
                if offline {
                    self.connect();
                } else {
                    self.dialog = Dialog::Print { slot: None, override_kind: false, level_bed: true, checked: false };
                }
            }
            return;
        }
        let ok = self.docs[self.active].model.is_some() && self.fits() && !self.docs[self.active].loading && matches!(self.engine, Some(Ok(_)));
        let label = if self.docs[self.active].sliced.is_some() { "Slice again" } else { "Slice" };
        if primary(ui, ok, label).clicked() {
            self.slice();
        }
    }

    fn model_card(&mut self, ui: &mut Ui) {
        let before = self.docs[self.active].transform;
        let (mut browse, fits) = (false, self.fits());
        card(ui, "Model", |ui| {
            let Some(m) = &self.docs[self.active].model else {
                ui.label(dim("Drop an STL or 3MF file onto the window, or choose one."));
                browse = ui.add_enabled(!self.docs[self.active].loading, Button::new(if self.docs[self.active].loading { "Opening…" } else { "Choose file" })).clicked();
                return;
            };
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    browse = ui.add_enabled(!self.docs[self.active].slicing && !self.docs[self.active].loading, Button::new("Change")).clicked();
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(Label::new(&m.name).truncate()));
                });
            });
            let [x, y, z] = self.docs[self.active].size;
            ui.label(dim(format!("{x:.1} × {y:.1} × {z:.1} mm")));
            if !fits {
                ui.label(RichText::new("Too big for the printer (256 × 256 × 250 mm)").color(RED_HOT).size(13.0));
            }
            if m.fixed {
                ui.label(dim("3MF files are printed at the size and angle saved in them. Only the first plate is used."));
                return;
            }
            ui.add_enabled_ui(!self.docs[self.active].slicing, |ui| {
                ui.horizontal(|ui| {
                    ui.label(dim("Rotate"));
                    for (i, axis) in ["X", "Y", "Z"].iter().enumerate() {
                        ui.add(DragValue::new(&mut self.docs[self.active].transform.rot[i]).speed(1.0).range(-360.0..=360.0).prefix(format!("{axis} ")).suffix("°"));
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(dim("Scale"));
                    let mut pct = self.docs[self.active].transform.scale * 100.0;
                    if ui.add(DragValue::new(&mut pct).speed(0.5).range(1.0..=10000.0).max_decimals(1).suffix(" %")).changed() {
                        self.docs[self.active].transform.scale = pct / 100.0;
                    }
                    if self.docs[self.active].transform != Transform::default() && ui.button("Reset").clicked() {
                        self.docs[self.active].transform = Transform::default();
                    }
                });
            });
        });
        if browse {
            self.pick(Some(self.docs[self.active].id));
        }
        if self.docs[self.active].transform != before {
            self.place();
        }
    }

    fn settings_card(&mut self, ui: &mut Ui) {
        let short = |s: &str| s.split(" @").next().unwrap_or(s).to_string();
        card(ui, "Print settings", |ui| {
            match &self.engine {
                None => return drop(ui.label(dim("Loading presets…"))),
                Some(Err(e)) => return drop(ui.label(RichText::new(e).color(RED_HOT))),
                _ => {}
            }
            let Some(Ok(engine)) = &self.engine else { return };
            let locked = self.docs[self.active].slicing;
            ui.add_enabled_ui(!locked, |ui| {
                let w = ui.available_width();
                ui.label(dim("Filament"));
                let picked = short(&self.docs[self.active].settings.filament);
                // Clicks on the search box and scroll bar must leave the list open.
                let list = ComboBox::from_id_salt("filament").width(w).height(340.0).close_behavior(PopupCloseBehavior::CloseOnClickOutside);
                let _list = list.selected_text(picked).show_ui(ui, |ui| {
                    let search = ui.add(TextEdit::singleline(&mut self.filter).hint_text("Search, such as PLA+").desired_width(f32::INFINITY));
                    #[cfg(debug_assertions)]
                    ui.data_mut(|d| d.insert_temp(Id::unique("search box"), search.rect.center()));
                    if ui.memory(|m| m.focused().is_none()) {
                        search.request_focus();
                    }
                    let mut none = true;
                    for f in self.filaments.iter().filter(|f| found(&short(f), &self.filter)) {
                        none = false;
                        if ui.selectable_value(&mut self.docs[self.active].settings.filament, f.clone(), short(f)).clicked() {
                            ui.close();
                        }
                    }
                    if none {
                        ui.label(dim("Nothing matches. Try a Generic preset."));
                    }
                });
                if _list.inner.is_none() {
                    self.filter.clear();
                }
                #[cfg(debug_assertions)]
                ui.data_mut(|d| d.insert_temp(Id::unique("filament list"), _list.response.rect.center()));
                ui.label(dim("Build plate in the printer"));
                ComboBox::from_id_salt("plate").width(w).selected_text(&self.docs[self.active].settings.plate).show_ui(ui, |ui| {
                    for p in PLATES {
                        ui.selectable_value(&mut self.docs[self.active].settings.plate, p.to_string(), p);
                    }
                });
                ui.label(dim("Quality"));
                ComboBox::from_id_salt("process").width(w).height(340.0).selected_text(short(&self.docs[self.active].settings.process)).show_ui(ui, |ui| {
                    for p in &self.processes {
                        ui.selectable_value(&mut self.docs[self.active].settings.process, p.clone(), short(p));
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(dim("Infill"));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(format!("{}%", self.docs[self.active].settings.infill)));
                });
                ui.spacing_mut().slider_width = w;
                ui.add(Slider::new(&mut self.docs[self.active].settings.infill, 0..=100).step_by(5.0).show_value(false));
                match self.docs[self.active].settings.infill {
                    0 => drop(ui.label(dim("Hollow, so the pattern isn't used."))),
                    100 => drop(ui.label(dim("Solid, so the pattern isn't used."))),
                    _ => {
                        let s = &mut self.docs[self.active].settings;
                        infill::picker(ui, &mut s.pattern, infill_pattern(&engine.profiles.process, &s.process))
                    },
                }
                ui.checkbox(&mut self.docs[self.active].settings.supports, "Supports");
            });
        });
    }

    fn result_card(&mut self, ui: &mut Ui) {
        let stale = self.current().is_none();
        let Some(s) = &self.docs[self.active].sliced else { return };
        card(ui, "Sliced", |ui| {
            let row = |ui: &mut Ui, k: &str, v: String| {
                ui.spacing_mut().interact_size.y = 20.0;
                ui.horizontal(|ui| {
                    ui.label(dim(k));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.add(Label::new(v).truncate()));
                });
            };
            ui.label(bold(&s.path.time, 24.0));
            row(ui, "Filament", format!("{} g", s.path.weight_g));
            row(ui, "Layers", s.path.layers.len().to_string());
            row(ui, "Material", s.made_with.0.filament.split(" @").next().unwrap_or("").into());
            row(ui, "Infill", s.infill.clone());
            row(ui, "Plate", s.made_with.0.plate.clone());
            if stale {
                ui.label(RichText::new("Settings have changed since this was sliced.").color(AMBER).size(13.0));
            }
            for w in &s.warnings {
                ui.label(RichText::new(format!("⚠ {w}")).color(AMBER).size(13.0));
            }
            if ui.button("Save sliced file…").clicked() {
                let (from, name) = (s.file.clone(), self.docs[self.active].model.as_ref().map_or("model".into(), |m| m.name.clone()));
                std::thread::spawn(move || {
                    if let Some(to) = rfd::FileDialog::new().set_file_name(format!("{name}.gcode.3mf")).save_file() {
                        if let Err(e) = std::fs::copy(from, &to) {
                            rfd::MessageDialog::new().set_title("Couldn't save the file").set_description(e.to_string()).show();
                        }
                    }
                });
            }
        });
        card(ui, "Colours", |ui| {
            let mut used = [false; 8];
            s.path.segs.iter().for_each(|g| used[g.kind as usize] = true);
            let shown = used.iter().zip(KINDS).filter(|(u, _)| **u);
            Grid::new("colours").num_columns(4).min_col_width(10.0).spacing(vec2(8.0, 4.0)).min_row_height(18.0).show(ui, |ui| {
                for (i, (_, (name, c))) in shown.enumerate() {
                    let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                    ui.painter().rect_filled(r, 3.0, Color32::from_rgb(c[0], c[1], c[2]));
                    ui.label(dim(name));
                    if i % 2 == 1 {
                        ui.end_row();
                    }
                }
            });
        });
    }

    fn printer_card(&mut self, ui: &mut Ui, shared: &Shared) {
        let mut act: Option<fn(&mut Self)> = None;
        card(ui, "Printer", |ui| {
            if let Some(p) = &self.printer {
                ui.label(dim(format!("X1 Carbon  ·  {}", p.host)));
            }
            if let Some(f) = shared.upload {
                ui.add(ProgressBar::new(f).fill(RED).text(format!("Sending {:.0}%", f * 100.0)));
            }
            match &shared.note {
                Some(Ok(n)) => drop(ui.label(RichText::new(n).color(GREEN).size(13.0))),
                Some(Err(n)) => drop(ui.label(RichText::new(n).color(RED_HOT).size(13.0))),
                None => {}
            }
            match (&shared.link, &shared.status) {
                (Link::On, Some(s)) => {
                    ui.label(bold(state_name(s), 16.0));
                    if s.busy() {
                        ui.add(Label::new(dim(&s.job)).truncate());
                        ui.add(ProgressBar::new(s.percent as f32 / 100.0).fill(RED).text(format!("{}%", s.percent)));
                        ui.label(dim(format!("{}h {:02}m left  ·  layer {} of {}", s.minutes_left / 60, s.minutes_left % 60, s.layer.0, s.layer.1)));
                    }
                    if let Some(stage) = s.stage().filter(|_| s.busy()) {
                        ui.label(RichText::new(stage).color(AMBER).size(13.0));
                    }
                    ui.label(dim(format!("Nozzle {:.0} / {:.0} °C    Bed {:.0} / {:.0} °C", s.nozzle.0, s.nozzle.1, s.bed.0, s.bed.1)));
                    if self.watching && s.chamber > 0.0 {
                        ui.label(dim(format!("Chamber {:.0} °C", s.chamber)));
                    }
                    if s.error != 0 {
                        ui.label(RichText::new(format!("Printer error {:04X}-{:04X}. See its screen.", s.error >> 16, s.error & 0xFFFF)).color(RED_HOT).size(13.0));
                    }
                    let card = match s.card {
                        printer::Card::Missing => "No microSD card in the printer. It needs one to receive prints.",
                        printer::Card::Faulty => "The printer reports a problem with its microSD card.",
                        printer::Card::ReadOnly => "The printer's microSD card is read-only, so it can't receive prints.",
                        _ => "",
                    };
                    if !card.is_empty() {
                        ui.label(RichText::new(card).color(AMBER).size(13.0));
                    }
                    if !s.trays.is_empty() {
                        ui.horizontal_wrapped(|ui| s.trays.iter().for_each(|t| drop(tray_chip(ui, t, false))));
                    }
                    ui.horizontal(|ui| {
                        if s.busy() {
                            if s.state == "PAUSE" {
                                if ui.button("Resume").clicked() {
                                    act = Some(|a| a.send(Cmd::Resume));
                                }
                            } else if ui.button("Pause").clicked() {
                                act = Some(|a| a.send(Cmd::Pause));
                            }
                            if ui.button(RichText::new("Stop").color(RED_HOT)).clicked() {
                                act = Some(|a| a.dialog = Dialog::Stop);
                            }
                        }
                        if shared.upload.is_none() && ui.button("Disconnect").clicked() {
                            act = Some(|a| a.send(Cmd::Disconnect));
                        }
                    });
                }
                (Link::On | Link::Connecting, _) => drop(ui.add(Spinner::new())),
                (link, _) => {
                    if let Link::Lost(e) = link {
                        ui.label(RichText::new(e).color(RED_HOT).size(13.0));
                    }
                    ui.horizontal(|ui| {
                        if self.printer.is_some() && ui.button("Connect").clicked() {
                            act = Some(Self::connect);
                        }
                        if ui.button(if self.printer.is_some() { "Change" } else { "Set up printer" }).clicked() {
                            act = Some(Self::setup);
                        }
                    });
                }
            }
        });
        if let Some(f) = act {
            f(self);
        }
    }

    fn live_card(&mut self, ui: &mut Ui, shared: &Shared) {
        let Some(s) = shared.status.as_ref().filter(|s| s.busy()) else { return };
        card(ui, "Nozzle position", |ui| {
            let text = match &self.live {
                Some(l) if l.job == s.job && l.exact => "Following the G-code line the printer reports.",
                Some(l) if l.job == s.job => "Estimated from the layer and the planned speeds, so it can be a little ahead or behind within a layer.",
                _ => "This print wasn't sent from this Katana, so its path isn't known. The layer and progress above are still right.",
            };
            ui.label(dim(text));
        });
    }

    /// The print building up, and the camera.
    fn live_view(&mut self, ui: &mut Ui, shared: &Shared) {
        let all = ui.max_rect();
        let wide = all.width() > all.height() * 1.7;
        let (model, video) = if wide { all.split_left_right_at_fraction(0.5) } else { all.split_top_bottom_at_fraction(0.5) };

        let mut camera = self.live_camera;
        let r = ui.interact(model, Id::unique("live model"), Sense::click_and_drag());
        backdrop(ui, model);
        steer(ui, &r, &mut camera);
        self.live_camera = camera;
        let p = match (&self.live, &shared.status) {
            (Some(l), Some(s)) => l.progress(s),
            _ => Progress { done: 0, layer_start: 0, head: None },
        };
        let empty = p.done == 0 && p.head.is_none();
        let scene = Scene { camera, aspect: model.width() / model.height(), model: false, model_color: [0.0; 3], paths: Some((p.done, p.layer_start)), head: p.head };
        let renderer = self.renderer.clone();
        ui.painter().add(PaintCallback {
            rect: model,
            callback: Arc::new(egui_glow::CallbackFn::new(move |_, p| renderer.lock().unwrap().draw(p.gl(), &scene))),
        });
        let painter = ui.painter().with_clip_rect(model);
        if let Some(s) = shared.status.as_ref().filter(|s| s.busy()) {
            let text = format!("Layer {} of {}  ·  {}%", s.layer.0, s.layer.1, s.percent);
            painter.text(model.left_top() + vec2(16.0, 14.0), Align2::LEFT_TOP, text, FontId::new(15.0, FontFamily::Name("bold".into())), TEXT);
        }
        if empty {
            let text = match &shared.status {
                Some(s) if s.busy() && self.live.as_ref().is_none_or(|l| l.job != s.job) => "This print wasn't sent from this Katana,\nso there's no model to show",
                Some(s) if s.busy() => "Getting ready…",
                Some(_) => "Nothing is printing",
                None => "Not connected to the printer",
            };
            let g = painter.layout(text.into(), FontId::proportional(15.0), TEXT, model.width() - 40.0);
            let at = Align2::CENTER_CENTER.anchor_size(pos2(model.center().x, model.top() + 60.0), g.size());
            painter.galley(at.min, g, TEXT);
        }

        ui.painter().rect_filled(video, 0.0, Color32::BLACK);
        let connected = matches!(shared.link, Link::On);
        if connected && self.video.is_none() {
            self.start_video();
        }
        let mut error = None;
        if let Some(v) = &self.video {
            let mut f = v.feed.lock().unwrap();
            if let Some(i) = f.frame.take() {
                match &mut self.picture {
                    Some(t) => t.set(i, TextureOptions::LINEAR),
                    None => self.picture = Some(self.ctx.load_texture("camera", i, TextureOptions::LINEAR)),
                }
            }
            error = f.error.clone();
        }
        if let Some(t) = self.picture.as_ref().filter(|_| error.is_none()) {
            let size = t.resolution_vec2();
            let size = size * (video.width() / size.x).min(video.height() / size.y);
            let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            ui.painter().image(t.id(), Rect::from_center_size(video.center(), size), full, Color32::WHITE);
            return;
        }
        let area = Rect::from_center_size(video.center(), vec2((video.width() - 40.0).min(380.0), 130.0));
        let mut again = false;
        ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
            ui.vertical_centered(|ui| match (&error, connected) {
                (Some(e), _) => {
                    ui.label(bold("No camera picture", 16.0));
                    ui.label(dim(e));
                    again = ui.button("Try again").clicked();
                }
                (None, true) => {
                    ui.add(Spinner::new());
                    ui.label(dim("Starting the camera…"));
                }
                (None, false) => drop(ui.label(dim("The camera starts once the printer is connected."))),
            });
        });
        if again {
            self.start_video();
        }
    }

    /// Marks the width and depth of the bed along the two edges nearest the camera.
    fn plate_size(&self, painter: &Painter, rect: Rect) {
        let [right, back] = self.docs[self.active].camera.far_side();
        let out = |far: bool, gap: f32| if far { BED + gap } else { -gap };
        let edge = |axis: usize, along: f32, gap: f32| {
            let p = if axis == 0 { [along, out(back, gap), 0.0] } else { [out(right, gap), along, 0.0] };
            self.docs[self.active].camera.project(p, rect.width() / rect.height()).map(|[x, y]| rect.lerp_inside(vec2(x, y)))
        };
        let stroke = Stroke::new(1.0, DIM);
        for axis in 0..2 {
            let (Some(a), Some(b), Some(text)) = (edge(axis, 0.0, 16.0), edge(axis, BED, 16.0), edge(axis, BED / 2.0, 16.0)) else { continue };
            // Seen end on, there's no room for it.
            if a.distance(b) < 90.0 {
                continue;
            }
            painter.line_segment([a, b], stroke);
            for along in [0.0, BED] {
                if let (Some(p), Some(q)) = (edge(axis, along, 12.0), edge(axis, along, 20.0)) {
                    painter.line_segment([p, q], stroke);
                }
            }
            let size = format!("{BED:.0} mm  ({:.1} in)", BED / 25.4);
            let label = painter.layout_no_wrap(size, FontId::proportional(13.0), TEXT);
            let r = Align2::CENTER_CENTER.anchor_size(text, label.size());
            painter.rect(r.expand2(vec2(8.0, 3.0)), 8.0, PANEL, Stroke::new(1.0, EDGE), StrokeKind::Inside);
            painter.galley(r.min, label, TEXT);
        }
        let all = format!("Build plate {BED:.0} × {BED:.0} mm  ·  {MAX_HEIGHT:.0} mm tall");
        painter.text(rect.left_top() + vec2(16.0, 58.0), Align2::LEFT_TOP, all, FontId::proportional(12.5), DIM);
    }

    fn viewport(&mut self, ui: &mut Ui) {
        let (rect, r) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        backdrop(ui, rect);
        steer(ui, &r, &mut self.docs[self.active].camera);

        let preview = self.docs[self.active].stage == Stage::Preview;
        let paths = self.docs[self.active].sliced.as_ref().filter(|_| preview).map(|s| {
            let l = &s.path.layers;
            (l[self.docs[self.active].layer].1, if self.docs[self.active].layer + 1 == l.len() { 0 } else { l[self.docs[self.active].layer.max(1) - 1].1 })
        });
        let scene = Scene {
            camera: self.docs[self.active].camera,
            aspect: rect.width() / rect.height(),
            model: self.docs[self.active].model.is_some() && paths.is_none(),
            model_color: if self.fits() { [0.93, 0.42, 0.32] } else { [0.62, 0.12, 0.12] },
            paths,
            head: None,
        };
        let renderer = self.renderer.clone();
        ui.painter().add(PaintCallback {
            rect,
            callback: Arc::new(egui_glow::CallbackFn::new(move |_, p| renderer.lock().unwrap().draw(p.gl(), &scene))),
        });

        self.plate_size(&ui.painter().with_clip_rect(rect), rect);
        if self.docs[self.active].model.is_none() {
            let c = rect.center();
            ui.painter().text(c - vec2(0.0, 12.0), Align2::CENTER_CENTER, "Drop a model here", FontId::new(26.0, FontFamily::Name("bold".into())), TEXT);
            ui.painter().text(c + vec2(0.0, 18.0), Align2::CENTER_CENTER, "STL or 3MF", FontId::proportional(14.0), DIM);
        }
        if ui.input(|i| !i.raw.hovered_files.is_empty()) {
            ui.painter().rect_stroke(rect.shrink(8.0), 12.0, Stroke::new(2.0, RED), StrokeKind::Inside);
        }
        let hint = "Drag to turn  ·  right-drag to move  ·  scroll to zoom";
        ui.painter().text(rect.left_bottom() + vec2(16.0, -14.0), Align2::LEFT_BOTTOM, hint, FontId::proportional(12.0), DIM);

        let buttons = Rect::from_min_size(rect.left_top() + vec2(14.0, 14.0), vec2(260.0, 34.0));
        ui.scope_builder(UiBuilder::new().max_rect(buttons), |ui| {
            ui.horizontal(|ui| {
                for (name, yaw, pitch) in [("3D", -65.0, 38.0), ("Top", -90.0, 89.5), ("Front", -90.0, 3.0)] {
                    if ui.button(name).clicked() {
                        (self.docs[self.active].camera.yaw, self.docs[self.active].camera.pitch) = (yaw, pitch);
                    }
                }
            });
        });

        let d = &mut self.docs[self.active];
        if let (true, Some(s)) = (preview, &d.sliced) {
            let n = s.path.layers.len();
            let area = Rect::from_min_max(rect.right_top() + vec2(-78.0, 20.0), rect.right_bottom() + vec2(-14.0, -20.0));
            ui.painter().rect_filled(area, 12.0, Color32::from_rgba_unmultiplied(20, 23, 29, 225));
            ui.scope_builder(UiBuilder::new().max_rect(area.shrink(10.0)), |ui| {
                ui.vertical_centered(|ui| {
                    ui.label(bold((d.layer + 1).to_string(), 16.0));
                    ui.label(dim(format!("{:.2}", s.path.layers[d.layer].0)));
                    ui.spacing_mut().slider_width = ui.available_height() - 26.0;
                    ui.add(Slider::new(&mut d.layer, 0..=n - 1).vertical().show_value(false));
                    ui.label(dim("layer"));
                });
            });
        }
    }

    fn dialogs(&mut self, shared: &Shared) {
        let ctx = self.ctx.clone();
        let mut dialog = std::mem::replace(&mut self.dialog, Dialog::None);
        let mut close = false;
        let frame = |w: f32, add: &mut dyn FnMut(&mut Ui)| {
            let f = Frame::new().fill(CARD).stroke(Stroke::new(1.0, EDGE)).corner_radius(16).inner_margin(22);
            Modal::new(Id::unique("katana dialog")).frame(f).show(&ctx, |ui| {
                ui.set_width(w);
                add(ui);
            }).should_close()
        };
        match &mut dialog {
            Dialog::None => {}
            Dialog::Setup { host, code, busy, error } => {
                let have_code = printer::access_code().is_some();
                let mut go = false;
                close = frame(400.0, &mut |ui| {
                    ui.heading("Connect your X1 Carbon");
                    ui.label(dim("Both are on the printer's screen, in its network settings."));
                    ui.add_space(6.0);
                    ui.label(dim("IP address"));
                    ui.add(TextEdit::singleline(host).hint_text("192.168.…").desired_width(f32::INFINITY).margin(vec2(10.0, 8.0)));
                    ui.label(dim("Access code"));
                    let hint = if have_code { "Saved. Leave empty to keep it" } else { "" };
                    ui.add(TextEdit::singleline(code).password(true).hint_text(hint).desired_width(f32::INFINITY).margin(vec2(10.0, 8.0)));
                    ui.label(dim("The code is saved on this computer, readable only by you, and sent only to this printer."));
                    if !error.is_empty() {
                        ui.label(RichText::new(error.as_str()).color(RED_HOT));
                    }
                    ui.add_space(6.0);
                    let ok = !*busy && !host.trim().is_empty() && (have_code || !code.trim().is_empty());
                    go |= primary(ui, ok, if *busy { "Looking for the printer…" } else { "Connect" }).clicked();
                }) && !*busy;
                if go {
                    (*busy, *error) = (true, String::new());
                    let host = host.clone();
                    self.work(move || Msg::Found(Printer::identify(&host)));
                }
            }
            Dialog::Stop => {
                let mut stop = false;
                let dismissed = frame(340.0, &mut |ui| {
                    ui.heading("Stop this print?");
                    ui.label("It can't be continued afterwards.");
                    ui.add_space(6.0);
                    stop |= primary(ui, true, "Stop the print").clicked();
                });
                if stop {
                    self.send(Cmd::Stop);
                }
                close = stop || dismissed;
            }
            Dialog::Print { slot, override_kind, level_bed, checked } => {
                let mut job = None;
                let status = shared.status.as_ref().filter(|s| s.ready());
                let (Some(s), Some(status)) = (self.current(), status) else { return };
                let name = self.docs[self.active].model.as_ref().map_or(String::new(), |m| m.name.clone());
                close = frame(440.0, &mut |ui| {
                    ui.heading(format!("Print {name}"));
                    ui.label(dim(format!("{}  ·  {} g  ·  {}", s.path.time, s.path.weight_g, s.made_with.0.filament.split(" @").next().unwrap_or(""))));
                    ui.add_space(8.0);
                    ui.label(format!("Which {} should it use?", s.path.filament_type));
                    let want = &s.path.filament_type;
                    ui.horizontal_wrapped(|ui| {
                        for t in &status.trays {
                            if tray_chip(ui, t, slot.as_ref() == Some(t)).clicked() {
                                (*slot, *override_kind) = (Some(t.clone()), false);
                            }
                        }
                    });
                    // Slots can be swapped while this is open.
                    if slot.as_ref().is_some_and(|t| !status.trays.contains(t)) {
                        (*slot, *override_kind) = (None, false);
                    }
                    if status.trays.is_empty() {
                        ui.label(RichText::new("The printer reports no filament loaded.").color(RED_HOT));
                    }
                    let wrong = slot.as_ref().filter(|t| t.kind != *want);
                    if let Some(t) = wrong {
                        let place = tray_place(t);
                        ui.label(RichText::new(format!("The printer says {place} holds {}, but this is sliced for {want}. The wrong material can fail or clog the nozzle.", t.kind)).color(AMBER));
                        ui.checkbox(override_kind, format!("I've checked: {place} really holds {want}"));
                    }
                    let slot_ok = slot.is_some() && (wrong.is_none() || *override_kind);
                    let nozzle = status.nozzle_size.parse::<f32>().is_ok_and(|n| (n - 0.4).abs() < 0.01);
                    if !nozzle {
                        ui.label(RichText::new(format!("This is sliced for a 0.4 mm nozzle, but the printer reports \"{}\".", status.nozzle_size)).color(RED_HOT));
                    }
                    ui.add_space(4.0);
                    ui.checkbox(level_bed, "Level the bed first");
                    ui.checkbox(checked, format!("The {} is in the printer, and it's empty", s.made_with.0.plate));
                    ui.add_space(8.0);
                    if primary(ui, *checked && nozzle && slot_ok, "Start printing").clicked() {
                        job = Some(Job { file: s.file.clone(), name: name.clone(), slot: slot.as_ref().and_then(|t| t.slot), level_bed: *level_bed });
                    }
                });
                if let Some(j) = job {
                    let (job, path, file) = (printer::job_name(&j.name), s.path.clone(), j.file.clone());
                    let kept = self.cache.parent().unwrap_or(&self.cache).to_path_buf();
                    let name = job.clone();
                    std::thread::spawn(move || live::remember(&kept, &name, &file));
                    self.live_camera = self.docs[self.active].camera;
                    self.live = Some(Live::new(job, path));
                    self.send(Cmd::Print(j));
                    self.watch(true);
                    close = true;
                }
            }
        }
        if !close {
            self.dialog = dialog;
        }
    }
}

/// Whether a name has every word searched for, in any order.
fn found(name: &str, search: &str) -> bool {
    let name = name.to_lowercase();
    search.to_lowercase().replace("plus", "+").split_whitespace().all(|w| name.contains(w))
}

fn backdrop(ui: &Ui, rect: Rect) {
        let mut bg = egui::Mesh::default();
        for (p, c) in [
            (rect.left_top(), Color32::from_rgb(40, 46, 58)),
            (rect.right_top(), Color32::from_rgb(40, 46, 58)),
            (rect.right_bottom(), INK),
            (rect.left_bottom(), INK),
        ] {
            bg.colored_vertex(p, c);
        }
        bg.add_triangle(0, 1, 2);
        bg.add_triangle(0, 2, 3);
        ui.painter().add(bg);
}

/// Lets the pointer move the camera.
fn steer(ui: &Ui, r: &Response, camera: &mut Camera) {
    let (d, shift) = (r.drag_delta(), ui.input(|i| i.modifiers.shift));
    if r.dragged_by(PointerButton::Primary) && !shift {
        camera.orbit(d.x, d.y);
    } else if r.dragged() {
        camera.pan(d.x, d.y, r.rect.height());
    }
    if r.contains_pointer() {
        camera.zoom(ui.input(|i| i.smooth_scroll_delta().y));
    }
    if r.double_clicked() {
        *camera = Camera { dist: camera.dist, ..Default::default() };
    }
}

fn state_name(s: &Status) -> &'static str {
    match s.state.as_str() {
        "IDLE" => "Ready",
        "FINISH" => "Finished",
        "FAILED" => "Stopped",
        "PREPARE" | "SLICING" => "Preparing",
        "RUNNING" => "Printing",
        "PAUSE" => "Paused",
        _ => "Connected",
    }
}

fn tray_place(t: &Tray) -> String {
    t.slot.map_or("Spool".to_string(), |n| format!("{}{}", (b'A' + n / 4) as char, n % 4 + 1))
}

fn tray_chip(ui: &mut Ui, t: &Tray, selected: bool) -> Response {
    let place = tray_place(t);
    let text = format!("      {place}  {}", t.kind);
    let b = Button::new(RichText::new(text).size(13.0)).stroke(if selected { Stroke::new(2.0, RED) } else { Stroke::new(1.0, EDGE) });
    let r = ui.add(b);
    let c = pos2(r.rect.left() + 18.0, r.rect.center().y);
    ui.painter().circle(c, 7.0, Color32::from_rgb(t.color[0], t.color[1], t.color[2]), Stroke::new(1.0, DIM));
    r
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.receive();
        let dropped: Vec<PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() {
            self.open(None, dropped);
        }
        self.shortcuts(ui);
        let shared = self.shared.lock().unwrap().clone();
        let dt = std::mem::replace(&mut self.updated, Instant::now()).elapsed().as_secs_f32();
        if let Some(s) = &shared.status {
            if let Some(l) = &mut self.live {
                l.update(s, dt);
            }
            if self.watching && s.state == "RUNNING" {
                self.ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
        let bar = Frame::new().fill(PANEL).inner_margin(Margin::symmetric(18, 0));
        Panel::top("bar").exact_size(56.0).frame(bar).show(ui, |ui| self.top_bar(ui, &shared));
        let strip = Frame::new().fill(INK).inner_margin(Margin { left: 10, right: 10, top: 6, bottom: 0 });
        Panel::top("tabs").exact_size(42.0).frame(strip).show(ui, |ui| self.tab_strip(ui));
        let side = Frame::new().fill(PANEL).inner_margin(14);
        Panel::right("side").exact_size(350.0).resizable(false).frame(side).show(ui, |ui| self.side(ui, &shared));
        CentralPanel::default().frame(Frame::new()).show(ui, |ui| if self.watching { self.live_view(ui, &shared) } else { self.viewport(ui) });
        self.dialogs(&shared);
        #[cfg(debug_assertions)]
        self.take_shot();
    }

    /// Opens the infill and filament lists for the last pictures.
    #[cfg(debug_assertions)]
    fn raw_input_hook(&mut self, _: &Context, input: &mut RawInput) {
        if std::env::var_os("KATANA_SHOT").is_none() {
            return;
        }
        // Which widget to click, and when.
        let (name, frame) = match (self.shot.step, self.shot.frames) {
            (6, f @ 2..=3) => ("infill list", f - 2),
            (8, f @ 2..=3) => ("filament list", f - 2),
            (8, f @ 8..=9) => ("search box", f - 8),
            (8, 14) => return input.events.push(Event::Text("pla plus".into())),
            _ => return,
        };
        let Some(pos) = self.ctx.data(|d| d.get_temp(Id::unique(name))) else { return };
        input.events.push(Event::PointerMoved(pos));
        input.events.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed: frame == 0, modifiers: Modifiers::NONE });
    }

    fn on_exit(&mut self, gl: Option<&glow::Context>) {
        self.send(Cmd::Disconnect);
        if let Some(gl) = gl {
            self.renderer.lock().unwrap().destroy(gl);
        }
        let _ = std::fs::remove_dir_all(&self.cache);
    }
}

/// Debug builds only: KATANA_SHOT=DIR saves pictures of the main screens, then quits.
/// The printer shown in them is made up; nothing is connected.
#[cfg(debug_assertions)]
#[derive(Default)]
struct Shot {
    step: usize,
    frames: u32,
    got: Arc<Mutex<Option<Arc<ColorImage>>>>,
}
#[cfg(debug_assertions)]
impl App {
    fn take_shot(&mut self) {
        let Some(dir) = std::env::var_os("KATANA_SHOT").map(PathBuf::from) else { return };
        self.ctx.request_repaint();
        self.shot.frames += 1;
        let image = self.shot.got.lock().unwrap().take();
        if let Some(image) = image {
            let mut out = format!("P6 {} {} 255\n", image.width(), image.height()).into_bytes();
            image.pixels().iter().for_each(|p| out.extend([p.r(), p.g(), p.b()]));
            std::fs::write(dir.join(format!("{}.ppm", self.shot.step)), out).unwrap();
            self.shot.step += 1;
            self.shot.frames = 0;
            match self.shot.step {
                1 => self.slice(),
                2 => self.docs[self.active].layer = self.docs[self.active].layer * 2 / 3,
                3 => {
                    let t = |slot, kind: &str, color| Tray { slot, kind: kind.into(), color };
                    *self.shared.lock().unwrap() = Shared {
                        link: Link::On,
                        status: Some(Status {
                            state: "IDLE".into(), nozzle: (26.0, 0.0), bed: (24.0, 0.0), nozzle_size: "0.4".into(),
                            trays: vec![t(Some(0), "PLA", [240, 240, 240]), t(Some(1), "PLA", [230, 90, 40]), t(Some(2), "PLA-S", [240, 240, 240])],
                            ..Default::default()
                        }),
                        ..Default::default()
                    };
                    let slot = std::env::var_os("KATANA_SLOT").map(|_| t(Some(2), "PLA-S", [240, 240, 240]));
                    self.dialog = Dialog::Print { slot, override_kind: false, level_bed: true, checked: true };
                }
                4 => self.setup(),
                5 => {
                    (self.dialog, self.docs[self.active].stage) = (Dialog::None, Stage::Prepare);
                    self.docs[self.active].settings.pattern = Some("gyroid");
                    (self.docs[self.active].camera.yaw, self.docs[self.active].camera.pitch) = (-90.0, 89.5);
                }
                6 => {}
                7 => self.activate(self.docs.len() - 1),
                8 => Popup::close_all(&self.ctx),
                9 => {
                    Popup::close_all(&self.ctx);
                    let path = self.docs[0].sliced.as_ref().unwrap().path.clone();
                    let layer = (path.layers.len() * 2 / 3) as u64;
                    let mut live = Live::new("shot".into(), path);
                    let mut shared = self.shared.lock().unwrap();
                    let s = shared.status.as_mut().unwrap();
                    (s.state, s.job, s.percent, s.minutes_left) = ("RUNNING".into(), "shot".into(), 64, 71);
                    (s.layer, s.nozzle, s.bed, s.chamber) = ((layer, live.path.layers.len() as u64), (220.0, 220.0), (55.0, 55.0), 34.0);
                    live.update(s, 0.0);
                    live.update(s, 9.0);
                    drop(shared);
                    self.live_camera = Camera { dist: 430.0, ..Default::default() };
                    (self.live, self.printer) = (Some(live), None);
                    self.watch(true);
                    self.picture = std::env::var_os("KATANA_PICTURE").map(|f| {
                        let b = std::fs::read(f).unwrap();
                        self.ctx.load_texture("camera", ColorImage::from_rgb([960, 540], &b), TextureOptions::LINEAR)
                    });
                }
                _ => self.ctx.send_viewport_cmd(ViewportCommand::Close),
            }
        }
        if self.shot.frames == 25 {
            if self.docs[self.active].model.is_none() || self.docs.iter().any(|d| d.slicing || d.loading) {
                self.shot.frames = 0;
            } else {
                let got = self.shot.got.clone();
                self.ctx.send_viewport_cmd(ViewportCommand::Screenshot(ScreenshotCallback::new(move |i| *got.lock().unwrap() = Some(i))));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::found;

    #[test]
    fn finds_filaments() {
        for search in ["", "pla+", "PLA +", "pla plus", "pla+ esun"] {
            assert!(found("eSUN PLA+", search), "{search}");
        }
        assert!(!found("Generic PLA", "pla+"));
    }
}
