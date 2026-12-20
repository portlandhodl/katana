//! The only module that knows how the external slicing engine is invoked.
//!
//! UNVERIFIED: the arguments in `command` and the preset keys in `slice` have not
//! yet been checked against a real OrcaSlicer. Check them against `--help` first.
use crate::profiles::{flatten, Profiles};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::Command;

pub const PRINTER: &str = "Bambu Lab X1 Carbon 0.4 nozzle";
const TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Deserialize, Debug, Clone)]
pub struct Settings {
    pub process: String,
    pub filament: String,
    pub infill: u8,
    pub supports: bool,
}

pub struct Engine {
    pub dir: PathBuf,
}

impl Engine {
    fn exe(&self) -> PathBuf {
        self.dir.join("AppRun")
    }

    pub fn profiles(&self) -> Result<Profiles, String> {
        if !self.exe().exists() {
            return Err(format!("Slicing engine not installed (expected {})", self.exe().display()));
        }
        Profiles::load(&self.dir.join("resources/profiles/BBL"))
    }

    fn command(&self, dir: &Path, model: &Path) -> Command {
        // Host rule: heavy work gets at most 6 threads.
        let mut c = Command::new("taskset");
        c.args(["-c", "0-5"]).arg(self.exe());
        c.arg("--load-settings")
            .arg(format!("{};{}", dir.join("machine.json").display(), dir.join("process.json").display()));
        c.arg("--load-filaments").arg(dir.join("filament.json"));
        c.args(["--arrange", "1", "--slice", "0", "--export-3mf", "out.gcode.3mf", "--outputdir"]).arg(dir);
        c.arg(model).current_dir(dir).env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
        c.stdin(Stdio::null()).kill_on_drop(true);
        c
    }

    /// Slices `model` and returns the G-code text; the printable file is `dir/out.gcode.3mf`.
    pub async fn slice(&self, dir: &Path, model: &Path, s: &Settings) -> Result<String, String> {
        let p = self.profiles()?;
        // Only presets offered for this printer may be used.
        if !Profiles::compatible(&p.process, PRINTER).contains(&s.process)
            || !Profiles::compatible(&p.filament, PRINTER).contains(&s.filament)
        {
            return Err("That quality or filament preset isn't available for this printer".into());
        }
        let mut process = flatten(&p.process, &s.process)?;
        process.insert("sparse_infill_density".into(), json!(format!("{}%", s.infill.min(100))));
        process.insert("enable_support".into(), json!(if s.supports { "1" } else { "0" }));
        for (file, preset) in [
            ("machine.json", flatten(&p.machine, PRINTER)?),
            ("process.json", process),
            ("filament.json", flatten(&p.filament, &s.filament)?),
        ] {
            std::fs::write(dir.join(file), Value::Object(preset).to_string()).map_err(|e| e.to_string())?;
        }

        let out = tokio::time::timeout(TIMEOUT, self.command(dir, model).output())
            .await
            .map_err(|_| "Slicing took longer than 10 minutes and was stopped".to_string())?
            .map_err(|e| format!("Could not start the engine: {e}"))?;
        let log = [out.stdout, out.stderr].concat();
        let _ = std::fs::write(dir.join("engine.log"), &log);
        if !out.status.success() {
            let log = String::from_utf8_lossy(&log);
            let tail: Vec<&str> = log.lines().rev().take(5).collect();
            let tail: Vec<&str> = tail.into_iter().rev().collect();
            return Err(format!("Engine failed ({}): {}", out.status, tail.join("\n")));
        }
        read_gcode(&dir.join("out.gcode.3mf"))
    }
}

fn read_gcode(path: &Path) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("Engine produced no output file: {e}"))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let name = zip
        .file_names()
        .find(|n| n.ends_with(".gcode"))
        .map(String::from)
        .ok_or("The sliced file contains no G-code")?;
    let mut text = String::new();
    zip.by_name(&name).map_err(|e| e.to_string())?.read_to_string(&mut text).map_err(|e| e.to_string())?;
    Ok(text)
}
