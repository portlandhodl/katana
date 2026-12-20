//! Finds which OrcaSlicer presets can be offered for a printer. OrcaSlicer itself
//! resolves a preset's `inherits` and `include` values when slicing.
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

pub struct Preset {
    pub path: PathBuf,
    json: Value,
}
pub type Presets = HashMap<String, Preset>;

pub struct Profiles {
    pub machine: Presets,
    pub process: Presets,
    pub filament: Presets,
}

fn load_dir(dir: &Path, out: &mut Presets) -> Result<(), String> {
    for path in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten().map(|e| e.path()) {
        if path.is_dir() {
            load_dir(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "json") {
            let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let json: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
            if let Some(name) = json["name"].as_str().map(String::from) {
                out.insert(name, Preset { path, json });
            }
        }
    }
    Ok(())
}

/// The nearest value of `key`, walking up through parents.
fn nearest<'a>(all: &'a Presets, name: &str, key: &str) -> Option<&'a Value> {
    let mut preset = all.get(name)?;
    for _ in 0..20 {
        if let Some(v) = preset.json.get(key) {
            return Some(v);
        }
        preset = all.get(preset.json["inherits"].as_str()?)?;
    }
    None
}

impl Profiles {
    pub fn load(root: &Path) -> Result<Self, String> {
        let read = |kind: &str| {
            let mut all = Presets::new();
            load_dir(&root.join(kind), &mut all).map(|_| all)
        };
        Ok(Self { machine: read("machine")?, process: read("process")?, filament: read("filament")? })
    }
}

/// The infill pattern a quality preset uses.
pub fn infill_pattern<'a>(all: &'a Presets, process: &str) -> &'a str {
    nearest(all, process, "sparse_infill_pattern").and_then(Value::as_str).unwrap_or("")
}

/// Selectable presets that declare themselves compatible with `printer`, sorted.
pub fn compatible(all: &Presets, printer: &str) -> Vec<String> {
    let mut names: Vec<String> = all
        .iter()
        .filter(|(name, p)| {
            p.json["instantiation"] == "true"
                && nearest(all, name, "compatible_printers")
                    .and_then(Value::as_array)
                    .is_some_and(|l| l.iter().any(|v| v == printer))
        })
        .map(|(name, _)| name.clone())
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inherits_compatibility_and_survives_bad_parents() {
        let all: Presets = [
            json!({"name":"base","instantiation":"false","compatible_printers":["X"]}),
            json!({"name":"kid","instantiation":"true","inherits":"base"}),
            json!({"name":"other","instantiation":"true","inherits":"base","compatible_printers":["Y"]}),
            json!({"name":"loop","instantiation":"true","inherits":"loop"}),
            json!({"name":"orphan","instantiation":"true","inherits":"gone"}),
        ]
        .into_iter()
        .map(|json| (json["name"].as_str().unwrap().to_string(), Preset { path: PathBuf::new(), json }))
        .collect();
        assert_eq!(compatible(&all, "X"), vec!["kid"]);
    }
}
