//! Pulls drawable toolpaths and summary figures out of OrcaSlicer G-code.
use std::f32::consts::TAU;

/// One extruded line, laid out exactly as the graphics card reads it.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Seg {
    pub a: [f32; 2],
    pub b: [f32; 2],
    /// Top of the line.
    pub z: f32,
    pub height: f32,
    pub width: f32,
    /// Index into `KINDS`.
    pub kind: f32,
}

pub const KINDS: [(&str, [u8; 3]); 8] = [
    ("Outer wall", [242, 112, 72]),
    ("Inner wall", [240, 190, 90]),
    ("Infill", [150, 92, 190]),
    ("Solid infill", [92, 120, 214]),
    ("Top and bottom", [226, 78, 104]),
    ("Support", [86, 190, 140]),
    ("Bridge", [84, 186, 214]),
    ("Other", [160, 166, 176]),
];

fn kind(feature: &str) -> f32 {
    let f = feature.to_lowercase();
    (if f.contains("support") {
        5
    } else if f.contains("bridge") {
        6
    } else if f.contains("outer wall") || f.contains("overhang") {
        0
    } else if f.contains("inner wall") {
        1
    } else if f.contains("sparse") {
        2
    } else if f.contains("solid") || f.contains("gap") {
        3
    } else if f.contains("top") || f.contains("bottom") {
        4
    } else {
        7
    }) as f32
}

#[derive(Default, Debug)]
pub struct Toolpath {
    pub segs: Vec<Seg>,
    /// For each layer: its height above the bed, and where it ends in `segs`.
    pub layers: Vec<(f32, usize)>,
    /// For each line drawn: when it starts and ends, in seconds at the planned speeds.
    pub clock: Vec<[f32; 2]>,
    /// For each line drawn: its line number in the G-code.
    pub lines: Vec<u32>,
    /// The slicer's own estimate for the model, in seconds.
    pub print_secs: f32,
    pub time: String,
    pub weight_g: String,
    pub filament_type: String,
}

/// Splits an arc around (cx, cy) into straight moves within 0.02 mm of the true curve.
fn arc(from: [f32; 2], to: [f32; 2], [cx, cy]: [f32; 2], clockwise: bool, mut line: impl FnMut([f32; 2], [f32; 2])) {
    let r = (from[0] - cx).hypot(from[1] - cy);
    let a0 = (from[1] - cy).atan2(from[0] - cx);
    let mut sweep = ((to[1] - cy).atan2(to[0] - cx) - a0).rem_euclid(TAU);
    if clockwise {
        sweep -= TAU;
    }
    if from == to {
        sweep = if clockwise { -TAU } else { TAU };
    }
    let step = (2.0 * (1.0 - 0.02 / r.max(0.04)).acos()).min(0.35);
    let n = (sweep.abs() / step).ceil().max(1.0) as usize;
    let mut last = from;
    for i in 1..=n {
        let a = a0 + sweep * i as f32 / n as f32;
        let next = if i == n { to } else { [cx + r * a.cos(), cy + r * a.sin()] };
        line(last, next);
        last = next;
    }
}

fn seconds(time: &str) -> f32 {
    let unit = |u| match u { "d" => 86400.0, "h" => 3600.0, "m" => 60.0, _ => 1.0 };
    time.split_whitespace().filter_map(|w| Some(w.get(..w.len() - 1)?.parse::<f32>().ok()? * unit(&w[w.len() - 1..]))).sum()
}

/// Assumes relative extrusion (M83), which the X1C presets use. Moves before the first
/// layer marker and after the last layer are the printer's own purge and shutdown.
pub fn parse(text: &str) -> Toolpath {
    let mut t = Toolpath::default();
    let mut p = [0f32; 2];
    let (mut z, mut height, mut width, mut k) = (0f32, 0.2f32, 0.42f32, 7f32);
    let mut printing = false;
    // f64: small steps are lost in f32 late in a long print.
    let (mut now, mut speed) = (0f64, 50f32);
    for (number, line) in text.lines().enumerate() {
        if let Some(c) = line.strip_prefix("; ") {
            if c == "CHANGE_LAYER" {
                printing = true;
                t.layers.push((z, t.segs.len()));
            } else if c.starts_with("filament end gcode") {
                printing = false;
            } else if let Some((key, v)) = c.split_once(": ") {
                match key {
                    "Z_HEIGHT" => {
                        z = v.parse().unwrap_or(z);
                        if let Some(l) = t.layers.last_mut() {
                            l.0 = z;
                        }
                    }
                    "LAYER_HEIGHT" => height = v.parse().unwrap_or(height),
                    "LINE_WIDTH" => width = v.parse().unwrap_or(width),
                    "FEATURE" => k = kind(v),
                    "model printing time" => {
                        t.time = c.rsplit(": ").next().unwrap_or("").into();
                        t.print_secs = seconds(v.split(';').next().unwrap_or(""));
                    }
                    _ => {}
                }
            } else if let Some(v) = c.strip_prefix("filament used [g] = ") {
                t.weight_g = v.trim().into();
            } else if let Some(v) = c.strip_prefix("filament_type = ") {
                t.filament_type = v.trim().into();
            }
            continue;
        }
        let mut words = line.split(';').next().unwrap_or("").split_whitespace();
        let cmd = words.next().unwrap_or("");
        if !matches!(cmd, "G0" | "G1" | "G2" | "G3") {
            continue;
        }
        let (mut n, mut e, mut ij) = (p, 0f32, [0f32; 2]);
        for w in words {
            let (Some(axis), Some(Ok(v))) = (w.get(..1), w.get(1..).map(str::parse::<f32>)) else { continue };
            match axis {
                "X" => n[0] = v,
                "Y" => n[1] = v,
                "E" => e = v,
                "F" => speed = (v / 60.0).max(0.1),
                "I" => ij[0] = v,
                "J" => ij[1] = v,
                _ => {}
            }
        }
        if printing && e > 0.0 {
            let segs = &mut t.segs;
            let (clock, lines) = (&mut t.clock, &mut t.lines);
            let mut add = |a: [f32; 2], b: [f32; 2]| {
                let from = now;
                now += ((b[0] - a[0]).hypot(b[1] - a[1]) / speed) as f64;
                clock.push([from as f32, now as f32]);
                lines.push(number as u32 + 1);
                segs.push(Seg { a, b, z, height, width, kind: k });
            };
            if cmd == "G2" || cmd == "G3" {
                arc(p, n, [p[0] + ij[0], p[1] + ij[1]], cmd == "G2", add);
            } else if n != p {
                add(p, n);
            }
            if let Some(l) = t.layers.last_mut() {
                l.1 = t.segs.len();
            }
        } else if printing {
            now += ((n[0] - p[0]).hypot(n[1] - p[1]) / speed) as f64;
        }
        p = n;
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_and_summary() {
        let t = parse("; model printing time: 1m; total estimated time: 7m 3s\n; filament_type = PLA\nG1 X5 E9\n; CHANGE_LAYER\n; Z_HEIGHT: 0.2\n; LAYER_HEIGHT: 0.2\n; FEATURE: Outer wall\n; LINE_WIDTH: 0.5\nG1 X10 Y0 E1\nG1 X20 Y0\nG1 X20 Y10 E.5\nG1 E-0.8\n; CHANGE_LAYER\n; Z_HEIGHT: 0.4\n; FEATURE: Sparse infill\nG1 X0 Y0 E1\n; filament end gcode \nG1 X9 E1\n; filament used [g] = 1.25\n");
        assert_eq!((&*t.time, &*t.weight_g, &*t.filament_type), ("7m 3s", "1.25", "PLA"));
        assert_eq!(t.layers, vec![(0.2, 2), (0.4, 3)]);
        assert_eq!((t.print_secs, t.clock.len(), &*t.lines), (60.0, 3, &[9, 11, 16][..]));
        assert_eq!((t.segs[0].width, t.segs[0].kind, t.segs[2].kind), (0.5, 0.0, 2.0));
    }

    #[test]
    fn arcs_go_the_right_way_round() {
        // From (10,0) to (0,10) around the origin: a quarter turn G3, three quarters G2.
        for (cmd, upper) in [("G3", true), ("G2", false)] {
            let t = parse(&format!("; CHANGE_LAYER\nG1 X10 Y0\n{cmd} X0 Y10 I-10 J0 E1\n"));
            assert!(t.segs.iter().all(|s| (s.b[0].hypot(s.b[1]) - 10.0).abs() < 0.01));
            assert_eq!(t.segs.iter().all(|s| s.b[1] >= 0.0), upper);
        }
    }
}
