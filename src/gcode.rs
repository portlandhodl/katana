//! Pulls layers and summary figures out of OrcaSlicer G-code.
use serde::Serialize;
use std::f32::consts::TAU;

#[derive(Serialize, Debug)]
pub struct Layer {
    pub z: f32,
    /// Extruding moves as [x1, y1, x2, y2].
    pub lines: Vec<[f32; 4]>,
}

#[derive(Serialize, Default, Debug, Clone)]
pub struct Summary {
    pub time: Option<String>,
    pub weight_g: Option<String>,
    pub layers: usize,
    pub warnings: Vec<String>,
}

fn after(line: &str, key: &str) -> Option<String> {
    line.split_once(key).map(|(_, v)| v.trim().to_string())
}

/// Splits an arc around (cx, cy) into short straight moves.
fn arc(from: (f32, f32), to: (f32, f32), (cx, cy): (f32, f32), clockwise: bool, out: &mut Vec<[f32; 4]>) {
    let r = (from.0 - cx).hypot(from.1 - cy);
    let a0 = (from.1 - cy).atan2(from.0 - cx);
    let mut sweep = ((to.1 - cy).atan2(to.0 - cx) - a0).rem_euclid(TAU);
    if clockwise {
        sweep -= TAU;
    }
    if from == to {
        sweep = if clockwise { -TAU } else { TAU };
    }
    // Keep the drawn chord within 0.02 mm of the true arc, however large the radius.
    let step = (2.0 * (1.0 - 0.02 / r.max(0.04)).acos()).min(0.2);
    let n = (sweep.abs() / step).ceil().max(1.0) as usize;
    let mut last = from;
    for i in 1..=n {
        let a = a0 + sweep * i as f32 / n as f32;
        let next = if i == n { to } else { (cx + r * a.cos(), cy + r * a.sin()) };
        out.push([last.0, last.1, next.0, next.1]);
        last = next;
    }
}

/// Assumes relative extrusion (M83), which the X1C presets use. Moves before the first
/// layer marker and after the last layer are the printer's own purge and shutdown.
pub fn parse(text: &str) -> (Summary, Vec<Layer>) {
    let mut sum = Summary::default();
    let mut layers: Vec<Layer> = vec![];
    let (mut x, mut y) = (0f32, 0f32);
    let mut printing = false;
    for line in text.lines() {
        if line.starts_with(';') {
            if line == "; CHANGE_LAYER" {
                printing = true;
                layers.push(Layer { z: 0.0, lines: vec![] });
            } else if line.starts_with("; filament end gcode") {
                printing = false;
            } else if let (Some(z), Some(l)) = (after(line, "; Z_HEIGHT: "), layers.last_mut()) {
                l.z = z.parse().unwrap_or(0.0);
            } else if line.starts_with("; model printing time") {
                sum.time = after(line, "total estimated time: ");
            } else if line.starts_with("; filament used [g] = ") {
                sum.weight_g = after(line, " = ");
            }
            continue;
        }
        let mut words = line.split(';').next().unwrap_or("").split_whitespace();
        let cmd = words.next().unwrap_or("");
        if !matches!(cmd, "G0" | "G1" | "G2" | "G3") {
            continue;
        }
        let (mut nx, mut ny, mut e, mut i, mut j) = (x, y, 0f32, 0f32, 0f32);
        for w in words {
            let (Some(axis), Some(Ok(v))) = (w.get(..1), w.get(1..).map(str::parse::<f32>)) else { continue };
            match axis {
                "X" => nx = v,
                "Y" => ny = v,
                "E" => e = v,
                "I" => i = v,
                "J" => j = v,
                _ => {}
            }
        }
        if let (true, true, Some(l)) = (printing, e > 0.0, layers.last_mut()) {
            if cmd == "G2" || cmd == "G3" {
                arc((x, y), (nx, ny), (x + i, y + j), cmd == "G2", &mut l.lines);
            } else if (nx, ny) != (x, y) {
                l.lines.push([x, y, nx, ny]);
            }
        }
        (x, y) = (nx, ny);
    }
    sum.layers = layers.len();
    (sum, layers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_and_summary() {
        let (s, l) = parse("; model printing time: 1m; total estimated time: 7m 3s\nG1 X5 E9\n; CHANGE_LAYER\n; Z_HEIGHT: 0.2\nG1 X10 Y0 E1\nG1 X20 Y0\nG1 X20 Y10 E.5\nG1 E-0.8\n; CHANGE_LAYER\n; Z_HEIGHT: 0.4\nG1 X0 Y0 E1\n; filament end gcode \nG1 X9 E1\n; filament used [g] = 1.25\n");
        assert_eq!((s.time.as_deref(), s.weight_g.as_deref()), (Some("7m 3s"), Some("1.25")));
        assert_eq!((l.len(), l[0].lines.len(), l[1].lines.len(), l[1].z), (2, 2, 1, 0.4));
    }

    #[test]
    fn arcs_go_the_right_way_round() {
        // From (10,0) to (0,10) around the origin: a quarter turn G3, three quarters G2.
        for (cmd, upper) in [("G3", true), ("G2", false)] {
            let (_, l) = parse(&format!("; CHANGE_LAYER\nG1 X10 Y0\n{cmd} X0 Y10 I-10 J0 E1\n"));
            let pts = &l[0].lines;
            assert!(pts.iter().all(|p| (p[2].hypot(p[3]) - 10.0).abs() < 0.01));
            assert_eq!(pts.iter().all(|p| p[3] >= 0.0), upper);
        }
    }
}
