//! Triangle meshes: reading and writing STL, and simple transforms.
use std::{fs, path::Path};

pub type V3 = [f32; 3];

#[derive(Clone, Default)]
pub struct Mesh {
    pub tris: Vec<[V3; 3]>,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Transform {
    /// Degrees about X, Y, Z, applied in that order.
    pub rot: V3,
    pub scale: f32,
}
impl Default for Transform {
    fn default() -> Self {
        Self { rot: [0.0; 3], scale: 1.0 }
    }
}

pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
pub fn norm(a: V3) -> V3 {
    let l = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt().max(1e-12);
    a.map(|v| v / l)
}

impl Mesh {
    pub fn load_stl(path: &Path) -> Result<Self, String> {
        Self::parse_stl(&fs::read(path).map_err(|e| e.to_string())?)
    }

    fn parse_stl(data: &[u8]) -> Result<Self, String> {
        // The size formula identifies binary files reliably; some start with "solid" too.
        let count = data.get(80..84).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
        let tris: Vec<[V3; 3]> = if count.is_some_and(|n| n.checked_mul(50).map(|v| v + 84) == Some(data.len())) {
            let f = |b: &[u8]| f32::from_le_bytes(b.try_into().unwrap());
            data[84..]
                .chunks_exact(50)
                .map(|t| [12, 24, 36].map(|o| [f(&t[o..o + 4]), f(&t[o + 4..o + 8]), f(&t[o + 8..o + 12])]))
                .collect()
        } else {
            let text = std::str::from_utf8(data).map_err(|_| "This isn't a valid STL file")?;
            let mut v: Vec<V3> = vec![];
            for line in text.lines() {
                if let Some(rest) = line.trim_start().strip_prefix("vertex") {
                    let n: Vec<f32> = rest.split_whitespace().filter_map(|s| s.parse().ok()).collect();
                    v.push(n.try_into().map_err(|_| "This STL file has a damaged vertex")?);
                }
            }
            v.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect()
        };
        if tris.is_empty() || tris.iter().flatten().flatten().any(|v| !v.is_finite()) {
            return Err("This STL file has no usable shape in it".into());
        }
        Ok(Self { tris })
    }

    pub fn save_stl(&self, path: &Path) -> Result<(), String> {
        let mut out = vec![0u8; 80];
        out.extend((self.tris.len() as u32).to_le_bytes());
        for t in &self.tris {
            let n = norm(cross(sub(t[1], t[0]), sub(t[2], t[0])));
            for v in n.iter().chain(t.iter().flatten()) {
                out.extend(v.to_le_bytes());
            }
            out.extend([0, 0]);
        }
        fs::write(path, out).map_err(|e| e.to_string())
    }

    pub fn bounds(&self) -> (V3, V3) {
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for v in self.tris.iter().flatten() {
            for i in 0..3 {
                lo[i] = lo[i].min(v[i]);
                hi[i] = hi[i].max(v[i]);
            }
        }
        (lo, hi)
    }

    /// Rotated and scaled, then centred on `(cx, cy)` and resting on z = 0.
    pub fn placed(&self, t: Transform, (cx, cy): (f32, f32)) -> Self {
        let [(sx, kx), (sy, ky), (sz, kz)] = t.rot.map(|d| d.to_radians().sin_cos());
        let turn = |[x, y, z]: V3| {
            let (y, z) = (y * kx - z * sx, y * sx + z * kx);
            let (x, z) = (x * ky + z * sy, -x * sy + z * ky);
            [(x * kz - y * sz) * t.scale, (x * sz + y * kz) * t.scale, z * t.scale]
        };
        let mut m = Self { tris: self.tris.iter().map(|tri| tri.map(turn)).collect() };
        let (lo, hi) = m.bounds();
        let d = [cx - (lo[0] + hi[0]) / 2.0, cy - (lo[1] + hi[1]) / 2.0, -lo[2]];
        for v in m.tris.iter_mut().flatten() {
            for i in 0..3 {
                v[i] += d[i];
            }
        }
        m
    }

    #[cfg(test)]
    pub fn cuboid(a: V3, b: V3) -> Self {
        let v: Vec<V3> = (0..8)
            .map(|i| [if i & 4 == 0 { a[0] } else { b[0] }, if i & 2 == 0 { a[1] } else { b[1] }, if i & 1 == 0 { a[2] } else { b[2] }])
            .collect();
        let quads = [[0, 1, 3, 2], [4, 6, 7, 5], [0, 4, 5, 1], [2, 3, 7, 6], [0, 2, 6, 4], [1, 5, 7, 3]];
        Self { tris: quads.iter().flat_map(|q| [[v[q[0]], v[q[1]], v[q[2]]], [v[q[0]], v[q[2]], v[q[3]]]]).collect() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_transform() {
        let p = std::env::temp_dir().join(format!("katana-mesh-{}.stl", std::process::id()));
        Mesh::cuboid([0.0; 3], [10.0, 20.0, 30.0]).save_stl(&p).unwrap();
        let m = Mesh::load_stl(&p).unwrap();
        fs::remove_file(p).unwrap();
        let (lo, hi) = m.placed(Transform { rot: [90.0, 0.0, 0.0], scale: 2.0 }, (100.0, 100.0)).bounds();
        for (got, want) in lo.iter().chain(&hi).zip([90.0, 70.0, 0.0, 110.0, 130.0, 40.0]) {
            assert!((got - want).abs() < 1e-3, "{lo:?} {hi:?}");
        }
        let ascii = b"solid x\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1e0 0\nendloop\nendfacet\nendsolid";
        assert_eq!(Mesh::parse_stl(ascii).unwrap().tris.len(), 1);
        assert!(Mesh::parse_stl(b"hello").is_err());
    }
}
