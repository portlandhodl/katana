//! The only module that knows how OrcaSlicer is invoked (checked against 2.5.4).
use crate::profiles::{compatible, Profiles};
use serde_json::Value;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::Command;

pub const PRINTER: &str = "Bambu Lab X1 Carbon 0.4 nozzle";
/// OrcaSlicer's names. The plate sets bed temperature and the first-layer Z offset.
pub const PLATES: [&str; 5] =
    ["Textured PEI Plate", "High Temp Plate", "Cool Plate", "Engineering Plate", "Supertack Plate"];
const TIMEOUT: Duration = Duration::from_secs(600);

pub struct Settings {
    pub process: String,
    pub filament: String,
    pub plate: String,
    pub infill: u8,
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
            return Err("Slicing engine not installed. Run scripts/get-engine.sh, then restart Katana.".into());
        }
        let profiles = Profiles::load(&dir.join("profiles-src/resources/profiles/BBL"))?;
        if !profiles.machine.contains_key(PRINTER) {
            return Err(format!("No preset found for {PRINTER}"));
        }
        Ok(Self { exe, profiles })
    }

    /// Slices the first plate of `model`; the printable file is `dir/out.gcode.3mf`.
    pub async fn slice(&self, dir: &Path, model: &Path, s: &Settings) -> Result<Sliced, String> {
        let p = &self.profiles;
        // Only offered presets may be used, so request text never becomes a file path.
        if !compatible(&p.process, PRINTER).contains(&s.process)
            || !compatible(&p.filament, PRINTER).contains(&s.filament)
            || !PLATES.contains(&s.plate.as_str())
        {
            return Err("That quality, filament or plate isn't available for this printer".into());
        }
        // At most 6 threads, so slicing doesn't take over the machine.
        let mut c = Command::new("taskset");
        c.args(["-c", "0-5"]).arg(&self.exe).arg("--datadir").arg(dir.join("cfg"));
        c.arg("--load-settings").arg(format!(
            "{};{}",
            p.machine[PRINTER].path.display(),
            p.process[&s.process].path.display()
        ));
        c.arg("--load-filaments").arg(&p.filament[&s.filament].path);
        c.arg(format!("--sparse-infill-density={}%", s.infill));
        c.arg(format!("--enable-support={}", s.supports as u8));
        c.args(["--curr-bed-type", &s.plate, "--arrange", "1", "--ensure-on-bed", "--slice", "1"]);
        c.args(["--export-3mf", "out.gcode.3mf", "--outputdir"]).arg(dir).arg(model);
        c.current_dir(dir).env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
        c.stdin(Stdio::null()).kill_on_drop(true);

        let out = tokio::time::timeout(TIMEOUT, c.output())
            .await
            .map_err(|_| "Slicing took longer than 10 minutes and was stopped".to_string())?
            .map_err(|e| format!("Could not start the engine: {e}"))?;
        let _ = std::fs::write(dir.join("engine.log"), [out.stdout, out.stderr].concat());
        let result: Value = std::fs::read(dir.join("result.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if !out.status.success() || result["return_code"] != 0 {
            let why = result["error_string"].as_str().unwrap_or("see engine.log in the job's data folder");
            return Err(format!("Slicing failed: {why}"));
        }
        let warnings = result["warnings"].as_array().into_iter().flatten();
        Ok(Sliced {
            gcode: read_gcode(&dir.join("out.gcode.3mf"))?,
            warnings: warnings.filter_map(|w| w["text"].as_str().map(String::from)).collect(),
        })
    }
}

fn read_gcode(path: &Path) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("Engine produced no output file: {e}"))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut text = String::new();
    zip.by_name("Metadata/plate_1.gcode")
        .map_err(|_| "The sliced file contains no G-code".to_string())?
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    Ok(text)
}
