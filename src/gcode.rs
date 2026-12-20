//! Pulls layers and summary figures out of sliced G-code.
use serde::Serialize;

#[derive(Serialize, Default, Debug, Clone)]
pub struct Layer {
    pub z: f32,
    /// Extruding moves as [x1, y1, x2, y2]. Arcs are drawn as straight chords.
    pub lines: Vec<[f32; 4]>,
}

#[derive(Serialize, Default, Debug, Clone)]
pub struct Summary {
    pub time: Option<String>,
    pub weight_g: Option<String>,
    pub layers: usize,
}

/// Value after `key` in a comment, up to `;`, with leading ` :=` removed.
fn comment_value(line: &str, key: &str) -> Option<String> {
    let rest = &line[line.find(key)? + key.len()..];
    let v = rest.trim_start_matches([' ', ':', '=']).split(';').next()?.trim();
    (!v.is_empty()).then(|| v.to_string())
}

pub fn parse(text: &str) -> (Summary, Vec<Layer>) {
    let mut sum = Summary::default();
    let mut layers: Vec<Layer> = vec![];
    let (mut x, mut y, mut z, mut e) = (0f32, 0f32, 0f32, 0f32);
    let mut relative_e = false;
    for line in text.lines() {
        if line.starts_with(';') {
            if sum.time.is_none() {
                sum.time = comment_value(line, "total estimated time");
            }
            if sum.weight_g.is_none() {
                sum.weight_g = comment_value(line, "total filament weight [g]");
            }
            continue;
        }
        let mut words = line.split(';').next().unwrap_or("").split_whitespace();
        let cmd = words.next().unwrap_or("");
        match cmd {
            "M83" => relative_e = true,
            "M82" => relative_e = false,
            "G0" | "G1" | "G2" | "G3" | "G92" => {
                let (mut nx, mut ny, mut extruded) = (x, y, 0f32);
                for w in words {
                    let (Some(axis), Some(Ok(v))) = (w.get(..1), w.get(1..).map(str::parse::<f32>)) else { continue };
                    match axis {
                        "X" => nx = v,
                        "Y" => ny = v,
                        "Z" => z = v,
                        "E" if relative_e && cmd != "G92" => extruded = v,
                        "E" => {
                            extruded = v - e;
                            e = v;
                        }
                        _ => {}
                    }
                }
                if cmd != "G92" && extruded > 0.0 && (nx, ny) != (x, y) {
                    if layers.last().is_none_or(|l| (l.z - z).abs() > 1e-4) {
                        layers.push(Layer { z, lines: vec![] });
                    }
                    layers.last_mut().unwrap().lines.push([x, y, nx, ny]);
                }
                (x, y) = (nx, ny);
            }
            _ => {}
        }
    }
    sum.layers = layers.len();
    (sum, layers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_and_summary() {
        let (s, l) = parse("; model printing time: 1m; total estimated time: 7m 3s\n; total filament weight [g] : 1.25\nM83\nG1 Z0.2\nG1 X10 Y0 E1\nG1 X20 Y0\nG1 X20 Y10 E.5\nG1 E-0.8\nG1 Z0.4\nG1 X0 Y0 E1\n");
        assert_eq!(s.time.as_deref(), Some("7m 3s"));
        assert_eq!(s.weight_g.as_deref(), Some("1.25"));
        assert_eq!((l.len(), l[0].lines.len(), l[1].z), (2, 2, 0.4));
    }

    #[test]
    fn absolute_extrusion_ignores_retraction() {
        let (_, l) = parse("M82\nG92 E0\nG1 X1 E5\nG1 X2 E4\nG1 X3 E5\n");
        assert_eq!(l[0].lines.len(), 2);
    }
}
