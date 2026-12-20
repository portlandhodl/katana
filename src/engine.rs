//! The only module that knows how OrcaSlicer is invoked (checked against 2.5.4).
use crate::{
    infill,
    mesh::Mesh,
    profiles::{compatible, Profiles},
};
use serde_json::Value;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub const PRINTER: &str = "Bambu Lab X1 Carbon 0.4 nozzle";
/// OrcaSlicer's names. The plate sets bed temperature and the first-layer Z offset.
pub const PLATES: [&str; 5] =
    ["Textured PEI Plate", "High Temp Plate", "Cool Plate", "Engineering Plate", "Supertack Plate"];
const TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Clone, PartialEq)]
pub struct Settings {
    pub process: String,
    pub filament: String,
    pub plate: String,
    pub infill: u8,
    /// A key from `infill::GROUPS`, or None for the quality preset's own pattern.
    pub pattern: Option<&'static str>,
    pub supports: bool,
}

pub struct Sliced {
    pub gcode: String,
    pub warnings: Vec<String>,
}

pub struct Engine {
    exe: PathBuf,
    pub profiles: Profiles,
}

impl Engine {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let exe = dir.join("squashfs-root/AppRun");
        if !exe.exists() {
            return Err("Slicing engine not installed. Run scripts/get-engine.sh, then reopen Katana.".into());
        }
        let profiles = Profiles::load(&dir.join("profiles-src/resources/profiles/BBL"))?;
        if !profiles.machine.contains_key(PRINTER) {
            return Err(format!("No preset found for {PRINTER}"));
        }
        Ok(Self { exe, profiles })
    }

    /// At most 6 threads, so slicing doesn't take over the machine.
    fn command(&self, dir: &Path) -> Command {
        let mut c = Command::new("taskset");
        c.args(["-c", "0-5"]).arg(&self.exe).arg("--datadir").arg(dir.join("cfg"));
        c.current_dir(dir).env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
        c
    }

    /// The shapes in a 3MF, for display only.
    pub fn read_3mf(&self, dir: &Path, model: &Path) -> Result<Mesh, String> {
        let mut c = self.command(dir);
        c.args(["--export-stl", "--outputdir"]).arg(dir).arg(model);
        run(c, &dir.join("convert.log"))?;
        let mut all = Mesh::default();
        for f in std::fs::read_dir(dir.join("stl")).map_err(|_| "That 3MF file couldn't be opened")?.flatten() {
            all.tris.extend(Mesh::load_stl(&f.path())?.tris);
        }
        if all.tris.is_empty() { Err("That 3MF file has no shapes in it".into()) } else { Ok(all) }
    }

    /// Slices the first plate of `model`; the printable file is `dir/out.gcode.3mf`.
    pub fn slice(&self, dir: &Path, model: &Path, s: &Settings) -> Result<Sliced, String> {
        let p = &self.profiles;
        // Only offered presets may be used, so request text never becomes a file path.
        if !compatible(&p.process, PRINTER).contains(&s.process)
            || !compatible(&p.filament, PRINTER).contains(&s.filament)
            || !PLATES.contains(&s.plate.as_str())
            || s.pattern.is_some_and(|p| infill::find(p).is_none())
        {
            return Err("That quality, filament, plate or infill isn't available for this printer".into());
        }
        let mut c = self.command(dir);
        c.arg("--load-settings").arg(format!(
            "{};{}",
            p.machine[PRINTER].path.display(),
            p.process[&s.process].path.display()
        ));
        c.arg("--load-filaments").arg(&p.filament[&s.filament].path);
        c.arg(format!("--sparse-infill-density={}%", s.infill));
        if let Some(p) = s.pattern {
            c.arg(format!("--sparse-infill-pattern={p}"));
        }
        // Locked zag ignores the main density and uses these two instead.
        c.arg(format!("--skin-infill-density={}%", s.infill));
        c.arg(format!("--skeleton-infill-density={}%", s.infill));
        c.arg(format!("--enable-support={}", s.supports as u8));
        c.args(["--curr-bed-type", &s.plate, "--arrange", "1", "--ensure-on-bed", "--slice", "1"]);
        c.args(["--export-3mf", "out.gcode.3mf", "--outputdir"]).arg(dir).arg(model);
        let ok = run(c, &dir.join("engine.log"))?;
        let result: Value = std::fs::read(dir.join("result.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if !ok || result["return_code"] != 0 {
            let why = result["error_string"].as_str().unwrap_or("the engine stopped without giving a reason");
            return Err(format!("Slicing failed: {why}"));
        }
        let warnings = result["warnings"].as_array().into_iter().flatten();
        Ok(Sliced {
            gcode: read_gcode(&dir.join("out.gcode.3mf"))?,
            warnings: warnings.filter_map(|w| w["text"].as_str().map(String::from)).collect(),
        })
    }
}

/// Runs to completion, returning whether it succeeded.
fn run(mut c: Command, log: &Path) -> Result<bool, String> {
    let out = std::fs::File::create(log).map_err(|e| e.to_string())?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut child = c
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()
        .map_err(|e| format!("Could not start the engine: {e}"))?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(status.success());
        }
        if start.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Slicing took longer than 10 minutes and was stopped".into());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

pub fn read_gcode(path: &Path) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("Engine produced no output file: {e}"))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut text = String::new();
    zip.by_name("Metadata/plate_1.gcode")
        .map_err(|_| "The sliced file contains no G-code".to_string())?
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gcode;

    /// Slices real models, so it needs scripts/get-engine.sh to have been run.
    #[test]
    fn slices_real_models() {
        let engine = match Engine::open(&Path::new(env!("CARGO_MANIFEST_DIR")).join("engine")) {
            Ok(e) => e,
            Err(e) => return eprintln!("SKIPPED: {e}"),
        };
        let dir = std::env::temp_dir().join(format!("katana-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = Settings {
            process: "0.20mm Standard @BBL X1C".into(),
            filament: "Bambu PLA Basic @BBL X1C".into(),
            plate: "Textured PEI Plate".into(),
            infill: 25,
            pattern: None,
            supports: false,
        };
        let model = |m: Mesh| {
            let p = dir.join("model.stl");
            m.save_stl(&p).unwrap();
            p
        };
        let cube = model(Mesh::cuboid([0.0; 3], [20.0; 3]));
        let s = engine.slice(&dir, &cube, &good).unwrap();
        for want in [
            "; sparse_infill_density = 25%", "; enable_support = 0", "; printer_model = Bambu Lab X1 Carbon\n",
            "\nM190 S55", "\nM109 S220", "G29.1 Z-0.04", ";===== machine: X1-0.4",
        ] {
            assert!(s.gcode.contains(want), "missing {want}");
        }
        let t = gcode::parse(&s.gcode);
        assert_eq!((t.layers.len(), &*t.filament_type), (100, "PLA"));
        assert!((t.layers[99].0 - 20.0).abs() < 0.01 && !t.weight_g.is_empty() && !t.time.is_empty());
        let x = |f: fn(f32, f32) -> f32, i| t.segs[t.layers[5].1..].iter().map(|s| s.b[0]).fold(i, f);
        let wide = x(f32::max, f32::MIN) - x(f32::min, f32::MAX);
        assert!((19.0..20.1).contains(&wide), "{wide}");

        // The preset's own pattern is used, and named correctly, unless one is chosen.
        let own = crate::profiles::infill_pattern(&engine.profiles.process, &good.process);
        assert!(s.gcode.contains(&format!("\n; sparse_infill_pattern = {own}\n")), "{own}");
        let infill = |pattern, infill| {
            let s = engine.slice(&dir, &cube, &Settings { pattern: Some(pattern), infill, ..good.clone() }).unwrap();
            assert!(s.gcode.contains(&format!("\n; sparse_infill_pattern = {pattern}\n")), "{pattern}");
            gcode::parse(&s.gcode).weight_g.parse::<f32>().unwrap()
        };
        for p in infill::GROUPS.iter().flat_map(|g| g.1) {
            let (light, heavy) = (infill(p.key, 10), infill(p.key, 40));
            assert!(heavy > light * 1.05, "{}: {light} g, {heavy} g", p.key);
        }
        assert!(engine.slice(&dir, &cube, &Settings { pattern: Some("--help"), ..good.clone() }).is_err());

        let err = |s: Settings, m: &Path| engine.slice(&dir, m, &s).err().unwrap();
        assert!(err(Settings { plate: "Engineering Plate".into(), ..good.clone() }, &cube).contains("not compatible"));
        assert!(err(Settings { process: "../x".into(), ..good.clone() }, &cube).contains("isn't available"));

        // Our settings win over those saved in a 3MF.
        let three = dir.join("in.3mf");
        std::fs::copy(dir.join("out.gcode.3mf"), &three).unwrap();
        let petg = Settings { filament: "Bambu PETG HF @BBL X1C".into(), ..good.clone() };
        assert!(engine.slice(&dir, &three, &petg).unwrap().gcode.contains("\nM190 S70"));
        std::fs::remove_file(&cube).unwrap();
        let (lo, hi) = engine.read_3mf(&dir, &three).unwrap().bounds();
        assert!((hi[0] - lo[0] - 20.0).abs() < 0.01);

        let mut over = Mesh::cuboid([0.0; 3], [10.0, 10.0, 20.0]);
        over.tris.extend(Mesh::cuboid([0.0, 0.0, 20.0], [40.0, 10.0, 25.0]).tris);
        assert!(engine.slice(&dir, &model(over), &good).unwrap().warnings[0].contains("cantilever"));
        assert!(err(good, &model(Mesh::cuboid([0.0; 3], [400.0, 20.0, 20.0]))).contains("print volume"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Run by hand to redraw assets/infill.json: cargo test draw_previews -- --ignored
    #[test]
    #[ignore]
    fn draw_previews() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let engine = Engine::open(&root.join("engine")).unwrap();
        let dir = std::env::temp_dir().join(format!("katana-draw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let block = dir.join("model.stl");
        Mesh::cuboid([0.0; 3], [40.0, 40.0, 12.0]).save_stl(&block).unwrap();
        let mut out = serde_json::Map::new();
        for p in infill::GROUPS.iter().flat_map(|g| g.1) {
            let s = engine.slice(&dir, &block, &Settings {
                process: "0.20mm Standard @BBL X1C".into(),
                filament: "Bambu PLA Basic @BBL X1C".into(),
                plate: PLATES[0].into(),
                infill: 15,
                pattern: Some(p.key),
                supports: false,
            });
            let t = gcode::parse(&s.unwrap().gcode);
            // Lightning only grows branches near the top.
            let layer = if p.key == "lightning" { 52 } else { 30 };
            // The block sits in the middle of the plate; draw the inner 36 mm.
            let at = |v: f32| ((v - 110.0) / 36.0 * 1000.0).round().clamp(0.0, 1000.0) as u16;
            let lines = |l: usize| -> Vec<[u16; 4]> {
                let segs = &t.segs[t.layers[l - 1].1..t.layers[l].1];
                segs.iter().filter(|s| s.kind == 2.0).map(|s| [at(s.a[0]), at(s.a[1]), at(s.b[0]), at(s.b[1])]).collect()
            };
            out.insert(p.key.into(), serde_json::json!([lines(layer - 1), lines(layer)]));
        }
        std::fs::write(root.join("assets/infill.json"), serde_json::to_string(&out).unwrap()).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
