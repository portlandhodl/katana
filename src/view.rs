//! The 3D view: an orbiting camera over the print bed, drawn with OpenGL.
use crate::{
    gcode::{Seg, KINDS},
    mesh::{cross, norm, sub, Mesh, V3},
};
use eframe::glow::{self, HasContext};

pub const BED: f32 = 256.0;
pub const MAX_HEIGHT: f32 = 250.0;
/// Where OrcaSlicer centres a model on this printer.
pub const CENTRE: (f32, f32) = (128.0, 126.0);

type M4 = [f32; 16];

#[derive(Clone, Copy)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub dist: f32,
    pub target: V3,
}
impl Default for Camera {
    fn default() -> Self {
        Self { yaw: -65.0, pitch: 38.0, dist: 520.0, target: [128.0, 122.0, 10.0] }
    }
}
impl Camera {
    fn eye(&self) -> V3 {
        let (sy, cy) = self.yaw.to_radians().sin_cos();
        let (sp, cp) = self.pitch.to_radians().sin_cos();
        let d = self.dist;
        [self.target[0] + d * cp * cy, self.target[1] + d * cp * sy, self.target[2] + d * sp]
    }
    /// Right, up and backward directions.
    fn axes(&self) -> [V3; 3] {
        let back = norm(sub(self.eye(), self.target));
        let right = norm(cross([0.0, 0.0, 1.0], back));
        [right, cross(back, right), back]
    }
    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.yaw -= dx * 0.35;
        self.pitch = (self.pitch + dy * 0.35).clamp(-20.0, 89.5);
    }
    /// Moves so the scene follows the pointer.
    pub fn pan(&mut self, dx: f32, dy: f32, view_height: f32) {
        let k = 2.0 * self.dist * (FOV / 2.0).tan() / view_height;
        let [r, u, _] = self.axes();
        for i in 0..3 {
            self.target[i] += (-dx * r[i] + dy * u[i]) * k;
        }
    }
    pub fn zoom(&mut self, amount: f32) {
        self.dist = (self.dist * (-amount * 0.0025).exp()).clamp(15.0, 1500.0);
    }
    /// Where a point lands on screen, from 0 to 1 across and down. None if it's behind the camera.
    pub fn project(&self, p: V3, aspect: f32) -> Option<[f32; 2]> {
        let m = self.matrix(aspect);
        let at = |r: usize| m[r] * p[0] + m[r + 4] * p[1] + m[r + 8] * p[2] + m[r + 12];
        let w = at(3);
        (w > 1.0).then(|| [0.5 + at(0) / w * 0.5, 0.5 - at(1) / w * 0.5])
    }
    /// Whether the camera is nearer the far side of the bed, in X and in Y.
    pub fn far_side(&self) -> [bool; 2] {
        [self.eye()[0] > BED / 2.0, self.eye()[1] > BED / 2.0]
    }
    fn matrix(&self, aspect: f32) -> M4 {
        let ([r, u, b], e) = (self.axes(), self.eye());
        let dot = |a: V3| -(a[0] * e[0] + a[1] * e[1] + a[2] * e[2]);
        let (near, far) = (self.dist * 0.02, self.dist * 4.0 + 1000.0);
        let f = 1.0 / (FOV / 2.0).tan();
        let (a, c) = ((far + near) / (near - far), 2.0 * far * near / (near - far));
        let mut m = [0.0; 16];
        for i in 0..3 {
            m[i * 4] = f / aspect * r[i];
            m[i * 4 + 1] = f * u[i];
            m[i * 4 + 2] = a * b[i];
            m[i * 4 + 3] = -b[i];
        }
        (m[12], m[13], m[14], m[15]) = (f / aspect * dot(r), f * dot(u), a * dot(b) + c, -dot(b));
        m
    }
}
const FOV: f32 = 0.6;

const LIGHT: &str = "
float light(vec3 n) {
    n = normalize(n);
    float key = max(dot(n, normalize(vec3(-0.35, -0.6, 0.9))), 0.0);
    float fill = max(dot(n, normalize(vec3(0.8, 0.4, 0.35))), 0.0);
    return 0.36 + 0.56 * key + 0.20 * fill;
}";
const SOLID_VS: &str = "
layout(location=0) in vec3 pos; layout(location=1) in vec3 nor;
uniform mat4 m; out vec3 n; out vec3 p;
void main() { n = nor; p = pos; gl_Position = m * vec4(pos, 1.0); }";
const SOLID_FS: &str = "
in vec3 n; in vec3 p; uniform vec3 col; uniform vec3 eye; out vec4 o;
void main() {
    vec3 nn = normalize(n); vec3 v = normalize(eye - p);
    if (dot(nn, v) < 0.0) nn = -nn;
    float rim = pow(1.0 - max(dot(nn, v), 0.0), 3.0);
    o = vec4(col * light(nn) + rim * 0.10, 1.0);
}";
const FLAT_VS: &str = "
layout(location=0) in vec3 pos; layout(location=1) in vec4 c;
uniform mat4 m; out vec4 vc;
void main() { vc = c; gl_Position = m * vec4(pos, 1.0); }";
const FLAT_FS: &str = "in vec4 vc; out vec4 o; void main() { o = vec4(vc.rgb * vc.a, vc.a); }";
/// Each extruded line is one instance of a box, narrowed at the top to look rounded.
const PATH_VS: &str = "
layout(location=0) in vec3 box; layout(location=1) in vec3 nor;
layout(location=2) in vec4 ab; layout(location=3) in vec4 zhwk;
uniform mat4 m; uniform vec3 cols[8]; uniform int top; out vec3 n; flat out vec3 c;
void main() {
    vec2 d = ab.zw - ab.xy; float l = length(d); d = l > 0.0001 ? d / l : vec2(1.0, 0.0);
    vec2 s = vec2(-d.y, d.x);
    float w = zhwk.z * 0.5 * mix(1.0, 0.62, box.z);
    vec2 q = mix(ab.xy, ab.zw, box.x) + d * (box.x * 2.0 - 1.0) * zhwk.z * 0.25 + s * box.y * w;
    n = vec3(d * nor.x + s * nor.y, nor.z);
    c = cols[int(zhwk.w + 0.5)] * (gl_InstanceID >= top ? 1.12 : 0.86);
    gl_Position = m * vec4(q, zhwk.x - zhwk.y * (1.0 - box.z), 1.0);
}";
const PATH_FS: &str = "in vec3 n; flat in vec3 c; out vec4 o; void main() { o = vec4(c * light(n), 1.0); }";

struct Buf {
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    count: i32,
}

pub struct Renderer {
    solid: glow::Program,
    flat: glow::Program,
    path: glow::Program,
    model: Buf,
    plate: Buf,
    grid: Buf,
    segs: Buf,
    /// A nozzle with its tip at the origin.
    head: Buf,
    box_vbo: glow::Buffer,
    new_model: Option<Vec<f32>>,
    new_segs: Option<Vec<Seg>>,
}

pub struct Scene {
    pub camera: Camera,
    /// Width over height.
    pub aspect: f32,
    pub model: bool,
    pub model_color: [f32; 3],
    /// Segments to draw, and the first one of the top layer shown.
    pub paths: Option<(usize, usize)>,
    /// Where the nozzle's tip is.
    pub head: Option<V3>,
}

fn bytes<T: Copy>(v: &[T]) -> &[u8] {
    // SAFETY: only used with f32 and Seg, which are plain f32s with no padding.
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), std::mem::size_of_val(v)) }
}

fn plate() -> (Vec<f32>, Vec<f32>) {
    let (mut quads, mut lines) = (vec![], vec![]);
    let mut quad = |x0: f32, y0: f32, x1: f32, y1: f32, z: f32, c: [f32; 4]| {
        for [x, y] in [[x0, y0], [x1, y0], [x1, y1], [x0, y0], [x1, y1], [x0, y1]] {
            quads.extend([x, y, z]);
            quads.extend(c);
        }
    };
    quad(-4.0, -10.0, BED + 4.0, BED + 4.0, -0.6, [0.16, 0.175, 0.20, 1.0]);
    quad(0.0, 0.0, BED, BED, -0.3, [0.115, 0.125, 0.145, 1.0]);
    // The corner this printer can't use.
    quad(0.0, 0.0, 18.0, 28.0, -0.2, [0.90, 0.30, 0.26, 0.22]);
    let mut line = |a: [f32; 2], b: [f32; 2], c: [f32; 4]| {
        for p in [a, b] {
            lines.extend([p[0], p[1], -0.1]);
            lines.extend(c);
        }
    };
    for i in 0..=25 {
        let (v, major) = (3.0 + i as f32 * 10.0, i % 5 == 0);
        let c = [0.62, 0.68, 0.78, if major { 0.26 } else { 0.10 }];
        line([v, 0.0], [v, BED], c);
        line([0.0, v], [BED, v], c);
    }
    let edge = [0.62, 0.68, 0.78, 0.45];
    line([0.0, 0.0], [BED, 0.0], [0.95, 0.36, 0.28, 1.0]);
    line([BED, 0.0], [BED, BED], edge);
    line([BED, BED], [0.0, BED], edge);
    line([0.0, BED], [0.0, 0.0], edge);
    (quads, lines)
}

fn nozzle() -> Vec<f32> {
    // Radius and height, from the tip up: the cone, the hexagon and the heater block.
    let rings = [(0.5, 0.0), (3.2, 4.0), (5.0, 4.0), (5.0, 8.0), (9.0, 8.0), (9.0, 20.0), (0.0, 20.0)];
    let mut v = vec![];
    const N: usize = 32;
    for w in rings.windows(2) {
        let ((r0, z0), (r1, z1)) = (w[0], w[1]);
        let n = norm([z1 - z0, 0.0, r0 - r1]);
        for i in 0..N {
            let at = |k: usize| (k as f32 / N as f32 * std::f32::consts::TAU).sin_cos();
            for (k, r, z) in [(i, r0, z0), (i + 1, r0, z0), (i + 1, r1, z1), (i, r0, z0), (i + 1, r1, z1), (i, r1, z1)] {
                let (s, c) = at(k);
                v.extend([r * c, r * s, z, n[0] * c, n[0] * s, n[2]]);
            }
        }
    }
    v
}

impl Renderer {
    pub fn new(gl: &glow::Context) -> Result<Self, String> {
        // SAFETY: called on the thread that owns the graphics context, as are all methods.
        unsafe {
            let head = if gl.version().is_embedded { "#version 300 es\nprecision highp float;precision highp int;" } else { "#version 330 core\n" };
            let program = |vs: &str, fs: &str| -> Result<glow::Program, String> {
                let p = gl.create_program()?;
                for (kind, src) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
                    let s = gl.create_shader(kind)?;
                    gl.shader_source(s, &format!("{head}{LIGHT}{src}"));
                    gl.compile_shader(s);
                    if !gl.get_shader_compile_status(s) {
                        return Err(gl.get_shader_info_log(s));
                    }
                    gl.attach_shader(p, s);
                    gl.delete_shader(s);
                }
                gl.link_program(p);
                if gl.get_program_link_status(p) { Ok(p) } else { Err(gl.get_program_info_log(p)) }
            };
            // Vertices with the given attribute sizes, tightly packed from location 0.
            let buf = |sizes: &[i32], data: &[f32]| -> Result<Buf, String> {
                let (vao, vbo) = (gl.create_vertex_array()?, gl.create_buffer()?);
                gl.bind_vertex_array(Some(vao));
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes(data), glow::STATIC_DRAW);
                let stride: i32 = sizes.iter().sum();
                let mut at = 0;
                for (i, n) in sizes.iter().enumerate() {
                    gl.enable_vertex_attrib_array(i as u32);
                    gl.vertex_attrib_pointer_f32(i as u32, *n, glow::FLOAT, false, stride * 4, at * 4);
                    at += n;
                }
                Ok(Buf { vao, vbo, count: data.len() as i32 / stride })
            };
            let mut cube: Vec<f32> = vec![];
            let mut face = |v: [V3; 4], n: V3| {
                for i in [0, 1, 2, 0, 2, 3] {
                    cube.extend(v[i]);
                    cube.extend(n);
                }
            };
            face([[0., -1., 1.], [1., -1., 1.], [1., 1., 1.], [0., 1., 1.]], [0., 0., 1.]);
            face([[0., 1., 0.], [1., 1., 0.], [1., 1., 1.], [0., 1., 1.]], [0., 1., 0.4]);
            face([[0., -1., 0.], [1., -1., 0.], [1., -1., 1.], [0., -1., 1.]], [0., -1., 0.4]);
            face([[1., -1., 0.], [1., 1., 0.], [1., 1., 1.], [1., -1., 1.]], [1., 0., 0.]);
            face([[0., -1., 0.], [0., 1., 0.], [0., 1., 1.], [0., -1., 1.]], [-1., 0., 0.]);
            let mut segs = buf(&[3, 3], &cube)?;
            let box_vbo = segs.vbo;
            segs.vbo = gl.create_buffer()?;
            segs.count = 0;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(segs.vbo));
            for (loc, at) in [(2, 0), (3, 16)] {
                gl.enable_vertex_attrib_array(loc);
                gl.vertex_attrib_pointer_f32(loc, 4, glow::FLOAT, false, 32, at);
                gl.vertex_attrib_divisor(loc, 1);
            }
            let (quads, lines) = plate();
            let r = Self {
                solid: program(SOLID_VS, SOLID_FS)?,
                flat: program(FLAT_VS, FLAT_FS)?,
                path: program(PATH_VS, PATH_FS)?,
                model: buf(&[3, 3], &[])?,
                plate: buf(&[3, 4], &quads)?,
                grid: buf(&[3, 4], &lines)?,
                segs,
                head: buf(&[3, 3], &nozzle())?,
                box_vbo,
                new_model: None,
                new_segs: None,
            };
            gl.bind_vertex_array(None);
            Ok(r)
        }
    }

    pub fn set_model(&mut self, m: &Mesh) {
        let mut v = Vec::with_capacity(m.tris.len() * 18);
        for t in &m.tris {
            let n = norm(cross(sub(t[1], t[0]), sub(t[2], t[0])));
            for p in t {
                v.extend(p);
                v.extend(n);
            }
        }
        self.new_model = Some(v);
    }
    pub fn set_paths(&mut self, segs: Vec<Seg>) {
        self.new_segs = Some(segs);
    }

    pub fn draw(&mut self, gl: &glow::Context, s: &Scene) {
        // SAFETY: as in `new`.
        unsafe {
            if let Some(v) = self.new_model.take() {
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.model.vbo));
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes(&v), glow::STATIC_DRAW);
                self.model.count = v.len() as i32 / 6;
            }
            if let Some(v) = self.new_segs.take() {
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.segs.vbo));
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes(&v), glow::STATIC_DRAW);
                self.segs.count = v.len() as i32;
            }
            let m = s.camera.matrix(s.aspect);
            let at = |p, name| gl.get_uniform_location(p, name);
            gl.disable(glow::CULL_FACE);
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LEQUAL);
            gl.depth_mask(true);
            gl.clear_depth_f32(1.0);
            gl.clear(glow::DEPTH_BUFFER_BIT);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);

            gl.use_program(Some(self.flat));
            gl.uniform_matrix_4_f32_slice(at(self.flat, "m").as_ref(), false, &m);
            for (b, mode) in [(&self.plate, glow::TRIANGLES), (&self.grid, glow::LINES)] {
                gl.bind_vertex_array(Some(b.vao));
                gl.draw_arrays(mode, 0, b.count);
            }
            gl.disable(glow::BLEND);
            if s.model && self.model.count > 0 {
                gl.use_program(Some(self.solid));
                gl.uniform_matrix_4_f32_slice(at(self.solid, "m").as_ref(), false, &m);
                gl.uniform_3_f32_slice(at(self.solid, "col").as_ref(), &s.model_color);
                gl.uniform_3_f32_slice(at(self.solid, "eye").as_ref(), &s.camera.eye());
                gl.bind_vertex_array(Some(self.model.vao));
                gl.draw_arrays(glow::TRIANGLES, 0, self.model.count);
            }
            if let Some((count, top)) = s.paths {
                gl.use_program(Some(self.path));
                gl.uniform_matrix_4_f32_slice(at(self.path, "m").as_ref(), false, &m);
                let cols: Vec<f32> = KINDS.iter().flat_map(|(_, c)| c.map(|v| v as f32 / 255.0)).collect();
                gl.uniform_3_f32_slice(at(self.path, "cols").as_ref(), &cols);
                gl.uniform_1_i32(at(self.path, "top").as_ref(), top as i32);
                gl.bind_vertex_array(Some(self.segs.vao));
                gl.draw_arrays_instanced(glow::TRIANGLES, 0, 30, (count as i32).min(self.segs.count));
            }
            if let Some(h) = s.head {
                // Moved by shifting the camera's matrix.
                let mut moved = m;
                for r in 0..4 {
                    moved[12 + r] += m[r] * h[0] + m[4 + r] * h[1] + m[8 + r] * h[2];
                }
                gl.use_program(Some(self.solid));
                gl.uniform_matrix_4_f32_slice(at(self.solid, "m").as_ref(), false, &moved);
                gl.uniform_3_f32_slice(at(self.solid, "col").as_ref(), &[0.86, 0.72, 0.42]);
                gl.uniform_3_f32_slice(at(self.solid, "eye").as_ref(), &sub(s.camera.eye(), h));
                gl.bind_vertex_array(Some(self.head.vao));
                gl.draw_arrays(glow::TRIANGLES, 0, self.head.count);
            }
            gl.bind_vertex_array(None);
            gl.disable(glow::DEPTH_TEST);
            gl.enable(glow::BLEND);
        }
    }

    pub fn destroy(&self, gl: &glow::Context) {
        // SAFETY: as in `new`.
        unsafe {
            for p in [self.solid, self.flat, self.path] {
                gl.delete_program(p);
            }
            for b in [&self.model, &self.plate, &self.grid, &self.segs, &self.head] {
                gl.delete_vertex_array(b.vao);
                gl.delete_buffer(b.vbo);
            }
            gl.delete_buffer(self.box_vbo);
        }
    }
}
