//! Follows a print: how much of the sliced model is done, and roughly where the nozzle is.
//!
//! The printer doesn't report its position, only the layer and sometimes a G-code line. In
//! between, the nozzle is moved along the sliced path at the planned speed, corrected by how
//! long earlier layers really took.
use crate::{gcode::Toolpath, mesh::V3, printer::Status};
use std::{path::Path, sync::Arc};

pub struct Live {
    /// The name the printer shows for this print.
    pub job: String,
    pub path: Arc<Toolpath>,
    layer: usize,
    /// Whether this layer was watched from its start.
    whole: bool,
    /// Seconds spent printing this layer.
    spent: f32,
    /// Place in the sliced path, in planned seconds.
    pos: f32,
    /// Real seconds per planned second.
    scale: f32,
    line: u64,
    /// The printer is reporting useful line numbers.
    pub exact: bool,
}

/// What to draw: lines done, the first of the current layer, and the nozzle.
#[derive(Debug, PartialEq)]
pub struct Progress {
    pub done: usize,
    pub layer_start: usize,
    pub head: Option<V3>,
}

impl Live {
    pub fn new(job: String, path: Arc<Toolpath>) -> Self {
        let planned = path.clock.last().map_or(0.0, |c| c[1]);
        let scale = if planned > 0.0 && path.print_secs > 0.0 { (path.print_secs / planned).clamp(0.5, 4.0) } else { 1.0 };
        Self { job, path, layer: 0, whole: false, spent: 0.0, pos: 0.0, scale, line: 0, exact: false }
    }

    /// The lines of a layer, counted from 1 as the printer does.
    fn lines(&self, layer: usize) -> std::ops::Range<usize> {
        let end = |n: usize| if n == 0 { 0 } else { self.path.layers[n - 1].1 };
        end(layer - 1)..end(layer)
    }
    fn planned(&self, layer: usize) -> [f32; 2] {
        let l = self.lines(layer);
        if l.is_empty() { [self.pos; 2] } else { [self.path.clock[l.start][0], self.path.clock[l.end - 1][1]] }
    }

    /// `dt` is the time since the last call, in seconds.
    pub fn update(&mut self, s: &Status, dt: f32) {
        let layer = (s.layer.0 as usize).min(self.path.layers.len());
        if s.job != self.job || layer == 0 || !s.busy() {
            return;
        }
        if layer != self.layer {
            if self.whole && layer == self.layer + 1 && !self.exact {
                let [a, b] = self.planned(self.layer);
                // Very short layers say little, since reports are about a second apart.
                if b - a > 5.0 {
                    self.scale = (self.scale * 0.6 + self.spent / (b - a) * 0.4).clamp(0.3, 6.0);
                }
            }
            self.whole = self.layer > 0 && layer == self.layer + 1;
            self.layer = layer;
            self.spent = 0.0;
            self.pos = self.planned(layer)[0];
        }
        if s.state == "RUNNING" && s.stage().is_none() {
            self.spent += dt;
            self.pos += dt / self.scale;
        }
        if s.line != self.line {
            self.line = s.line;
            let (l, n) = (self.lines(layer), s.line as u32);
            // Believed only if it falls in the layer the printer says it's on.
            let before = if l.start == 0 { 0 } else { self.path.lines[l.start - 1] };
            self.exact = !l.is_empty() && n > before && n <= self.path.lines[l.end - 1];
            if self.exact {
                let i = l.start + self.path.lines[l.clone()].partition_point(|x| *x < n);
                self.pos = self.path.clock[i.min(l.end - 1)][0];
            }
        }
        let [a, b] = self.planned(layer);
        self.pos = self.pos.clamp(a, b);
    }

    pub fn progress(&self, s: &Status) -> Progress {
        let all = self.path.segs.len();
        if s.job == self.job && s.state == "FINISH" {
            return Progress { done: all, layer_start: 0, head: None };
        }
        if s.job != self.job || self.layer == 0 {
            return Progress { done: 0, layer_start: 0, head: None };
        }
        let l = self.lines(self.layer);
        if l.is_empty() {
            return Progress { done: l.end, layer_start: l.start, head: None };
        }
        let i = (l.start + self.path.clock[l.clone()].partition_point(|c| c[1] <= self.pos)).min(l.end - 1);
        let (g, [from, to]) = (&self.path.segs[i], self.path.clock[i]);
        let mix = |a: [f32; 2], b: [f32; 2], k: f32| [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k];
        let before = if i == 0 { 0.0 } else { self.path.clock[i - 1][1] };
        let p = if self.pos < from && i > l.start {
            // Travelling to the next line.
            mix(self.path.segs[i - 1].b, g.a, ((self.pos - before) / (from - before).max(1e-6)).clamp(0.0, 1.0))
        } else {
            mix(g.a, g.b, ((self.pos - from) / (to - from).max(1e-6)).clamp(0.0, 1.0))
        };
        let done = i + (self.pos >= to) as usize;
        Progress { done, layer_start: l.start, head: s.busy().then_some([p[0], p[1], g.z]) }
    }
}

/// The last print sent is kept, so it can still be followed after a restart.
pub fn remember(dir: &Path, job: &str, file: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::remove_file(dir.join("last-print.txt"));
    if std::fs::copy(file, dir.join("last-print.gcode.3mf")).is_ok() {
        let _ = std::fs::write(dir.join("last-print.txt"), job);
    }
}
pub fn recall(dir: &Path) -> Option<Live> {
    let job = std::fs::read_to_string(dir.join("last-print.txt")).ok()?;
    let path = crate::gcode::parse(&crate::engine::read_gcode(&dir.join("last-print.gcode.3mf")).ok()?);
    (!path.segs.is_empty()).then(|| Live::new(job, Arc::new(path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two layers, each a 60 mm line at 10 mm/s.
    fn live() -> Live {
        let g = "; CHANGE_LAYER\n; Z_HEIGHT: 0.2\nG1 X0 Y0 F60000\nG1 X60 E1 F600\n; CHANGE_LAYER\n; Z_HEIGHT: 0.4\nG1 X0 F60000\nG1 X60 E1 F600\n";
        Live::new("a".into(), Arc::new(crate::gcode::parse(g)))
    }
    fn status(layer: u64, line: u64) -> Status {
        Status { job: "a".into(), state: "RUNNING".into(), layer: (layer, 2), line, ..Default::default() }
    }
    fn x(l: &Live, s: &Status) -> f32 {
        l.progress(s).head.unwrap()[0]
    }

    #[test]
    fn moves_with_time_and_learns_the_speed() {
        let mut l = live();
        let s = status(1, 0);
        l.update(&s, 0.0);
        l.update(&s, 3.0);
        assert!((x(&l, &s) - 30.0).abs() < 0.5, "{}", x(&l, &s));
        // Paused, or busy with something else: stays put.
        l.update(&Status { state: "PAUSE".into(), ..s.clone() }, 2.0);
        l.update(&Status { stage: 4, ..s.clone() }, 2.0);
        assert!((x(&l, &s) - 30.0).abs() < 0.5);
        // Never runs past the layer the printer is on.
        l.update(&s, 100.0);
        assert_eq!((x(&l, &s), l.progress(&s).done), (60.0, 1));
        let s = status(2, 0);
        l.update(&s, 0.0);
        assert_eq!(l.progress(&s).head.unwrap()[2], 0.4);
        // Someone else's print isn't drawn as this one.
        let other = Status { job: "b".into(), ..s.clone() };
        assert_eq!(l.progress(&other), Progress { done: 0, layer_start: 0, head: None });
        assert_eq!(l.progress(&Status { state: "FINISH".into(), ..s }).done, 2);
    }

    #[test]
    fn slow_layers_slow_the_next() {
        let mut l = live();
        (l.layer, l.whole) = (1, true);
        l.spent = 12.0;
        l.update(&status(2, 0), 0.0);
        assert!((l.scale - 1.4).abs() < 0.01, "{}", l.scale);
    }

    #[test]
    fn line_numbers_are_used_only_if_they_make_sense() {
        let mut l = live();
        l.update(&status(1, 0), 1.0);
        l.update(&status(1, 8), 0.0);
        assert!(!l.exact, "line 8 is in layer 2");
        // The move to the start of the layer.
        l.update(&status(2, 7), 0.0);
        assert!(l.exact);
    }
}
