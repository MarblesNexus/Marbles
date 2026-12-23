//! Die Blockchain als Kette von Kästchen: Mit jedem neuen Block fällt eine Glasmurmel ins freie
//! Kästchen, mit einem eigenen eine goldene. Beim Minen dreht sich die nächste schon darüber. Die
//! Bewegung rechnet die CPU, das Bild die Grafikkarte: Jeder Bildpunkt verfolgt einen Lichtstrahl.

use eframe::egui::{Color32, Pos2, Rect, Shape, Stroke, Ui, epaint::PaintCallback, pos2};
use eframe::egui_glow::CallbackFn;
use eframe::glow::{self, HasContext};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

type Vec3 = [f32; 3];
type Mat3 = [Vec3; 3];

/// So viele Murmeln kennt der Shader höchstens, siehe die Felder dort.
const MAX: usize = 16;
const GOLD: usize = 3;
/// Farben des Glases oben links und unten rechts, dann die beiden äußeren Blätter.
const PAINTS: [[u32; 4]; GOLD + 1] = [
    [0x1F6BFF, 0xA020E0, 0x5FBCFF, 0xDCA4FF],
    [0x0E9DB0, 0x1F5FD0, 0x9AF0E4, 0x8FC4FF],
    [0x6D3DF0, 0xB82BAE, 0xB9A2FF, 0xFFB4E2],
    [0xF2B83A, 0xC77A12, 0xFFE9A8, 0xFFD27A],
];
const EYE: Vec3 = [0.0, 8.6, 12.4];
const TARGET: Vec3 = [0.0, 1.0, 0.0];
/// Halbe Bildhöhe im Abstand 1.
const LENS: f32 = 0.1228;
const STEP: f32 = 1.0 / 240.0;
const RADIUS: f32 = 0.5;
/// Abstand der Kästchen, halbe Breite und Rundung.
const PITCH: f32 = 1.75;
const BOX: f32 = 0.62;
const CORNER: f32 = 0.15;
const GRAVITY: f32 = 16.0;
/// Hier wartet die nächste Murmel beim Minen, sonst fällt sie von über dem Bild.
const HOVER: f32 = 1.55;
const ABOVE: f32 = 5.0;
/// Kommen viele Blöcke auf einmal, etwa beim ersten Abgleich, fallen nur so viele.
const MOST: usize = 3;

fn add(a: Vec3, b: Vec3, k: f32) -> Vec3 {
    [a[0] + b[0] * k, a[1] + b[1] * k, a[2] + b[2] * k]
}
fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn unit(a: Vec3) -> Vec3 {
    add([0.0; 3], a, 1.0 / dot(a, a).sqrt().max(1e-9))
}

struct Marble {
    paint: usize,
    /// So weit ist sie schon golden, 0 bis 1.
    gold: f32,
    /// Ihr Kästchen, von Anfang an gezählt.
    slot: usize,
    high: f32,
    speed: f32,
    /// Drehachse mal Drehgeschwindigkeit.
    spin: Vec3,
    /// Achsen der Murmel im Raum.
    axes: Mat3,
}

impl Marble {
    fn new(slot: usize, high: f32) -> Self {
        // Jede liegt etwas anders, das Muster schaut aber immer nach vorn.
        let mut m = Marble { paint: slot % GOLD, gold: 0.0, slot, high, speed: 0.0, spin: [0.0; 3], axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] };
        let lean = slot as f32 * 2.4;
        m.spin = [-0.5, 0.5 * lean.sin(), 1.6 * lean.cos()];
        m.turn(1.0);
        m.spin = [0.0; 3];
        m
    }

    fn colors(&self) -> [Vec3; 4] {
        let light = |color: u32| [16, 8, 0].map(|s| ((color >> s & 255) as f32 / 255.0).powf(2.2));
        std::array::from_fn(|i| {
            let (own, gold) = (light(PAINTS[self.paint][i]), light(PAINTS[GOLD][i]));
            add(add([0.0; 3], own, 1.0 - self.gold), gold, self.gold)
        })
    }

    fn turn(&mut self, time: f32) {
        let rate = dot(self.spin, self.spin).sqrt();
        if rate * time < 1e-6 {
            return;
        }
        let (axis, (sin, cos)) = (unit(self.spin), (rate * time).sin_cos());
        for a in &mut self.axes {
            let along = dot(axis, *a) * (1.0 - cos);
            *a = add(add(add([0.0; 3], *a, cos), cross(axis, *a), sin), axis, along);
        }
        // Rundungsfehler nicht wachsen lassen.
        let x = unit(self.axes[0]);
        let y = unit(add(self.axes[1], x, -dot(self.axes[1], x)));
        self.axes = [x, y, cross(x, y)];
    }
}

pub struct Marbles {
    /// Die Kette, die neueste zuletzt.
    chain: VecDeque<Marble>,
    /// Die nächste: schwebt über dem freien Kästchen oder fällt gerade.
    next: Option<Marble>,
    /// Blöcke, für die noch keine fiel. `true` für eigene.
    due: VecDeque<bool>,
    /// Das freie Kästchen, und wo das Bild gerade steht.
    free: usize,
    shown: f32,
    is_falling: bool,
    is_gold: bool,
    /// So lange liegt die neueste schon.
    settled: f32,
    time: f32,
    rest: f32,
    gl: Arc<Mutex<Option<Renderer>>>,
}

impl Marbles {
    pub fn new() -> Self {
        let free = MAX;
        let chain = (0..free).map(|i| Marble::new(i, RADIUS)).collect();
        Marbles { chain, next: None, due: VecDeque::new(), free, shown: free as f32, is_falling: false, is_gold: false, settled: 0.0, time: 0.0, rest: 0.0, gl: Arc::default() }
    }

    /// Ein neuer Block, `own`: selbst gefunden.
    pub fn block(&mut self, own: bool) {
        self.due.push_back(own);
        while self.due.len() > MOST {
            // Eigene gehen nicht verloren, solange es fremde zum Weglassen gibt.
            let skip = self.due.iter().position(|own| !own).unwrap_or(0);
            self.due.remove(skip);
        }
    }

    pub fn advance(&mut self, seconds: f32, mining: bool) {
        self.rest += seconds.min(0.1);
        while self.rest > STEP {
            self.rest -= STEP;
            self.step(mining);
        }
    }

    fn step(&mut self, mining: bool) {
        self.time += STEP;
        self.shown += (self.free as f32 - self.shown) * 7.0 * STEP;
        for m in &mut self.chain {
            // Nach dem Aufprall dreht sie aus.
            m.spin = add([0.0; 3], m.spin, 1.0 - 3.0 * STEP);
            m.turn(STEP);
        }
        let is_calm = self.free as f32 - self.shown < 0.15;
        if self.next.is_none() && is_calm && (mining || !self.due.is_empty()) {
            self.next = Some(Marble::new(self.free, ABOVE));
        }
        let Some(m) = &mut self.next else { return };
        if !self.is_falling && is_calm && let Some(own) = self.due.pop_front() {
            (self.is_falling, self.is_gold, self.settled) = (true, own, 0.0);
        }
        if self.is_falling {
            m.gold = (m.gold + if self.is_gold { 5.0 * STEP } else { 0.0 }).min(1.0);
            m.speed -= GRAVITY * STEP;
            m.high += m.speed * STEP;
            if m.high < RADIUS {
                m.high = RADIUS;
                m.speed = if m.speed < -0.8 { -m.speed * 0.32 } else { 0.0 };
                m.spin = add([0.0; 3], m.spin, 0.55);
            }
            self.settled = if m.high == RADIUS && m.speed == 0.0 { self.settled + STEP } else { 0.0 };
            m.turn(STEP);
            if self.settled > 0.12 {
                self.chain.extend(self.next.take());
                self.chain.pop_front();
                self.is_falling = false;
                self.free += 1;
            }
        } else if mining {
            // Weich auf ihren Platz, dort schwebt und dreht sie sich.
            let wanted = HOVER + 0.07 * (self.time * 2.6).sin();
            m.high += (wanted - m.high) * 9.0 * STEP;
            m.spin = add(m.spin, add([2.2, 5.5, 0.8], m.spin, -1.0), 3.0 * STEP);
            m.turn(STEP);
        } else {
            m.high += 9.0 * STEP;
            if m.high > ABOVE {
                self.next = None;
            }
        }
    }

    /// Mitte eines Kästchens. Das freie steht rechts von der Mitte, die Kette läuft links hinaus.
    fn place(&self, slot: f32, half: f32) -> f32 {
        half * 0.5 + (slot - self.shown) * PITCH
    }

    /// Ein Kästchen auf dem Boden, als Linie im Bild.
    fn outline(x: f32, on: &impl Fn(Vec3) -> Pos2) -> Vec<Pos2> {
        let corners = [(1.0, 1.0, 0.0f32), (-1.0, 1.0, 1.0), (-1.0, -1.0, 2.0), (1.0, -1.0, 3.0)];
        let arc = |(right, front, quarter): (f32, f32, f32)| {
            (0..=6).map(move |i| {
                let (sin, cos) = ((quarter + i as f32 / 6.0) * std::f32::consts::FRAC_PI_2).sin_cos();
                [x + right * (BOX - CORNER) + cos * CORNER, 0.0, front * (BOX - CORNER) + sin * CORNER]
            })
        };
        corners.into_iter().flat_map(arc).map(on).collect()
    }

    pub fn paint(&self, ui: &Ui, rect: Rect) {
        let aspect = rect.width() / rect.height();
        let half = 15.0 * LENS * aspect;
        let [right, up, back] = camera();
        let on = |p: Vec3| {
            let to = add(p, EYE, -1.0);
            let near = LENS * -dot(to, back);
            pos2(rect.center().x + dot(to, right) / near * rect.height() / 2.0, rect.center().y - dot(to, up) / near * rect.height() / 2.0)
        };
        let painter = ui.painter_at(rect);
        let ink = |strength: f32| -> Color32 { ui.visuals().text_color().gamma_multiply(strength) };
        let is_seen = |x: f32| x.abs() < half * 1.3 + PITCH;
        // Das freie Kästchen erscheint, sobald die Kette nachgerückt ist.
        let fresh = (1.0 - (self.free as f32 - self.shown)).clamp(0.0, 1.0);
        for slot in self.free - self.chain.len()..=self.free {
            let x = self.place(slot as f32, half);
            if !is_seen(x) {
                continue;
            }
            let strength = if slot == self.free { 0.35 * fresh } else { 0.8 };
            painter.add(Shape::closed_line(Self::outline(x, &on), Stroke::new(1.5, ink(strength))));
            if slot < self.free {
                let from = self.place(slot as f32 - 1.0, half) + BOX;
                painter.line_segment([on([from, 0.0, 0.0]), on([x - BOX, 0.0, 0.0])], Stroke::new(1.5, ink(0.8)));
            }
        }

        let mut scene = Scene::default();
        // Hinter der fallenden liegt nichts, die Reihenfolge stimmt daher schon.
        let seen = self.chain.iter().chain(&self.next).map(|m| (m, self.place(m.slot as f32, half))).filter(|(_, x)| is_seen(*x));
        for (i, (m, x)) in seen.collect::<Vec<_>>().into_iter().rev().take(MAX).enumerate() {
            scene.balls[i] = [x, m.high, 0.0, RADIUS];
            scene.axes[i] = m.axes;
            scene.colors[i] = m.colors();
            scene.count = i as i32 + 1;
        }
        let gl = self.gl.clone();
        let callback = CallbackFn::new(move |info, painter| {
            let mut slot = gl.lock().unwrap_or_else(|e| e.into_inner());
            let renderer = slot.get_or_insert_with(|| Renderer::new(painter.gl()));
            let size = info.viewport_in_pixels();
            renderer.draw(painter.gl(), &scene, [size.width_px as f32, size.height_px as f32]);
        });
        painter.add(Shape::Callback(PaintCallback { rect, callback: Arc::new(callback) }));
    }
}

/// Rechts, oben und zum Betrachter hin.
fn camera() -> Mat3 {
    let back = unit(add(EYE, TARGET, -1.0));
    let right = unit(cross([0.0, 1.0, 0.0], back));
    [right, cross(back, right), back]
}

#[derive(Default, Clone)]
struct Scene {
    count: i32,
    balls: [[f32; 4]; MAX],
    axes: [Mat3; MAX],
    colors: [[Vec3; 4]; MAX],
}

/// Abstand der Bilder: flüssig mit Grafikkarte. Rechnet der Prozessor die Bilder selbst,
/// bleiben es wenige, damit der Rechner leise ist.
pub fn pause(gl: &glow::Context) -> std::time::Duration {
    // SAFETY: gewöhnliche Abfrage mit dem aktiven Kontext des Fensters.
    let name = unsafe { gl.get_parameter_string(glow::RENDERER) }.to_lowercase();
    let slow = ["llvmpipe", "softpipe", "swrast", "software", "gdi generic", "basic render"].iter().any(|s| name.contains(s));
    std::time::Duration::from_millis(if slow { 83 } else { 16 })
}

struct Renderer {
    /// `None`, wenn die Grafikkarte das nicht kann. Dann bleibt die Fläche leer.
    program: Option<(glow::Program, glow::VertexArray)>,
}

impl Renderer {
    fn new(gl: &glow::Context) -> Self {
        let version = if gl.version().is_embedded { "#version 300 es\nprecision highp float;\n" } else { "#version 140\n" };
        // SAFETY: gewöhnliche Aufrufe mit dem aktiven Kontext des Fensters.
        let program = unsafe {
            let program = gl.create_program().ok();
            program.and_then(|program| {
                for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
                    let shader = gl.create_shader(kind).ok()?;
                    gl.shader_source(shader, &format!("{version}{source}"));
                    gl.compile_shader(shader);
                    if !gl.get_shader_compile_status(shader) {
                        eprintln!("Murmeln: {}", gl.get_shader_info_log(shader));
                        return None;
                    }
                    gl.attach_shader(program, shader);
                    gl.delete_shader(shader);
                }
                gl.link_program(program);
                if !gl.get_program_link_status(program) {
                    eprintln!("Murmeln: {}", gl.get_program_info_log(program));
                    return None;
                }
                Some((program, gl.create_vertex_array().ok()?))
            })
        };
        Renderer { program }
    }

    fn draw(&self, gl: &glow::Context, scene: &Scene, size: [f32; 2]) {
        let Some((program, array)) = self.program else { return };
        // SAFETY: Das Programm gehört zu diesem Kontext. egui setzt danach seinen Zustand neu.
        unsafe {
            gl.use_program(Some(program));
            gl.bind_vertex_array(Some(array));
            let at = |name: &str| gl.get_uniform_location(program, name);
            gl.uniform_2_f32(at("size").as_ref(), size[0], size[1]);
            gl.uniform_1_f32(at("lens").as_ref(), LENS);
            gl.uniform_1_i32(at("count").as_ref(), scene.count);
            gl.uniform_3_f32_slice(at("eye").as_ref(), &EYE);
            gl.uniform_matrix_3_f32_slice(at("view").as_ref(), false, camera().as_flattened());
            gl.uniform_4_f32_slice(at("balls").as_ref(), scene.balls.as_flattened());
            gl.uniform_matrix_3_f32_slice(at("axes").as_ref(), false, scene.axes.as_flattened().as_flattened());
            gl.uniform_3_f32_slice(at("colors").as_ref(), scene.colors.as_flattened().as_flattened());
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
        }
    }

}

/// Ein Dreieck, das die ganze Fläche bedeckt.
const VERTEX: &str = "
out vec2 place;
void main() {
    place = vec2(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0);
    gl_Position = vec4(place, 0.0, 1.0);
}";

const FRAGMENT: &str = "
in vec2 place;
out vec4 result;
uniform vec2 size;
uniform float lens;
uniform int count;
uniform vec3 eye;
uniform mat3 view;
uniform vec4 balls[16];
uniform mat3 axes[16];
uniform vec3 colors[64];

const vec3 SUN = vec3(-0.279, 0.837, 0.465);

float curve(float t, float one, float two) {
    return 3.0 * (1.0 - t) * t * ((1.0 - t) * one + t * two);
}

/// Muster des Logos an einem Punkt der Kugel, `soft` ist die Breite eines Bildpunkts.
vec3 pattern(vec3 p, int ball, float soft) {
    // Neigung wie im Logo, y zeigt darin nach unten.
    vec2 q = vec2(0.848 * p.x - 0.530 * p.y, -0.530 * p.x - 0.848 * p.y);
    vec3 color = mix(colors[ball * 4], colors[ball * 4 + 1], clamp((p.x - p.y) * 0.5 + 0.5, 0.0, 1.0));
    if (abs(q.y) < 0.78) {
        float low = 0.0, high = 1.0, t = 0.5;
        for (int i = 0; i < 12; i++) {
            float s = 1.0 - t;
            if (0.78 * (t * t * t - s * s * s) + 0.9 * s * t * (t - s) < q.y) low = t; else high = t;
            t = 0.5 * (low + high);
        }
        vec3 from = vec3(curve(t, 0.25, -0.75), curve(t, -0.75, -1.325), curve(t, 1.075, 0.25));
        vec3 to = vec3(curve(t, 0.75, -0.25), curve(t, -0.25, -1.075), curve(t, 1.325, 0.75));
        vec3 inside = clamp(min(q.x - from, to - q.x) / soft + 0.5, 0.0, 1.0);
        color = mix(color, vec3(1.0), inside.x);
        color = mix(color, colors[ball * 4 + 2], inside.y);
        color = mix(color, colors[ball * 4 + 3], inside.z);
    }
    return color;
}

float lamp(vec2 at, vec2 middle, vec2 half_size) {
    vec2 d = abs(at - middle) - half_size;
    return 1.0 - smoothstep(-0.03, 0.06, max(d.x, d.y));
}

/// Was sich im Glas spiegelt: ein Raum mit weichen Lampen.
vec3 studio(vec3 d) {
    vec3 room = mix(vec3(0.05, 0.055, 0.09), vec3(0.42, 0.46, 0.62), smoothstep(-0.3, 1.0, d.y));
    vec2 at = vec2(atan(d.x, d.z), asin(clamp(d.y, -1.0, 1.0)));
    float light = lamp(at, vec2(-0.75, 0.72), vec2(0.34, 0.22)) + lamp(at, vec2(0.95, 0.8), vec2(0.12, 0.28))
        + 0.6 * lamp(at, vec2(2.6, 0.9), vec2(0.5, 0.2));
    return room + vec3(3.2) * light;
}

void main() {
    vec2 s = place * lens * vec2(size.x / size.y, 1.0);
    vec3 ray = normalize(view * vec3(s, -1.0));
    float pixel = 2.0 * lens / size.y;
    vec4 sum = vec4(0.0);

    // Weiche Schatten auf dem Boden, der selbst unsichtbar bleibt.
    if (ray.y < 0.0) {
        vec3 ground = eye - ray * (eye.y / ray.y);
        float light = 1.0;
        vec3 glow = vec3(0.0);
        for (int i = 0; i < count; i++) {
            float high = max(balls[i].y - balls[i].w, 0.0);
            vec2 d = (ground.xz - balls[i].xz - vec2(0.12 + high * 0.33, -high * 0.5)) / (balls[i].w * (1.0 + high));
            float shade = 0.6 * exp(-dot(d, d) * 1.9) / (1.0 + high * 1.5);
            light *= 1.0 - shade;
            // Durch das Glas fällt etwas Farbe in den Schatten.
            glow += shade * 0.6 * mix(colors[i * 4], colors[i * 4 + 1], 0.5);
        }
        sum = vec4(pow(glow, vec3(1.0 / 2.2)) * (1.0 - light), 1.0 - light);
    }

    for (int i = 0; i < count; i++) {
        vec3 off = eye - balls[i].xyz;
        float r = balls[i].w, b = dot(off, ray), far = length(off);
        float miss = length(off - ray * b);
        float cover = clamp((r - miss) / (pixel * far) + 0.5, 0.0, 1.0);
        if (cover <= 0.0) continue;
        vec3 hit = off + ray * (-b - sqrt(max(r * r - miss * miss, 0.0)));
        vec3 n = normalize(hit);
        float facing = max(dot(n, -ray), 0.0);
        vec3 color = pattern(n * axes[i], i, pixel * far / r / max(facing, 0.15));

        // Schatten der Nachbarn und des Bodens.
        float open = 0.62 + 0.38 * n.y;
        for (int j = 0; j < count; j++) {
            if (j == i) continue;
            vec3 to = balls[j].xyz - balls[i].xyz - hit;
            float d = length(to);
            open *= 1.0 - 0.75 * max(dot(n, to / d), 0.0) * min(balls[j].w * balls[j].w / (d * d), 1.0);
        }
        float sun = max(dot(n, SUN), 0.0);
        vec3 lit = color * (open * 0.62 + sun * 0.62);
        // Licht, das durch das Glas auf die andere Seite fällt.
        lit += color * 0.28 * pow(max(dot(n, -SUN), 0.0), 2.0);

        vec3 mirror = reflect(ray, n);
        float fresnel = 0.045 + 0.75 * pow(1.0 - facing, 5.0);
        lit += studio(mirror) * fresnel * mix(0.45, 1.0, open);
        lit += vec3(1.6) * pow(max(dot(mirror, SUN), 0.0), 900.0);
        lit = pow(clamp(lit, 0.0, 1.0), vec3(1.0 / 2.2));
        sum = vec4(lit, 1.0) * cover + sum * (1.0 - cover);
    }
    result = sum;
}";

#[cfg(test)]
mod tests {
    use super::*;

    /// Bis nichts mehr fällt oder nachrückt.
    fn run(m: &mut Marbles, seconds: usize, mining: bool) {
        (0..seconds * 60).for_each(|_| m.advance(1.0 / 60.0, mining));
    }

    #[test]
    fn every_block_adds_one_marble() {
        let mut m = Marbles::new();
        run(&mut m, 5, false);
        assert!(m.free == MAX && m.next.is_none(), "ohne Block geschieht nichts");
        m.block(false);
        run(&mut m, 5, false);
        assert!(m.free == MAX + 1 && m.next.is_none() && m.chain.back().unwrap().gold == 0.0);
        m.block(true);
        run(&mut m, 5, false);
        assert!(m.free == MAX + 2 && m.chain.back().unwrap().gold == 1.0, "die eigene ist golden");
        assert!(m.chain.len() == MAX && (m.shown - m.free as f32).abs() < 0.01);
        assert!(m.chain.iter().all(|b| b.high == RADIUS && (dot(b.axes[0], b.axes[0]) - 1.0).abs() < 1e-3 && dot(b.axes[0], b.axes[1]).abs() < 1e-3));
    }

    #[test]
    fn the_next_marble_waits_while_mining() {
        let mut m = Marbles::new();
        run(&mut m, 5, true);
        let high = m.next.as_ref().unwrap().high;
        assert!(m.free == MAX && (high - HOVER).abs() < 0.1, "{high}");
        run(&mut m, 5, false);
        assert!(m.free == MAX && m.next.is_none(), "beim Anhalten steigt sie weg");
        // Tausende Blöcke vom ersten Abgleich halten niemanden auf, der eigene bleibt dabei.
        m.block(true);
        (0..5000).for_each(|_| m.block(false));
        run(&mut m, 10, true);
        assert_eq!((m.free, m.chain.iter().filter(|b| b.gold == 1.0).count()), (MAX + MOST, 1));
    }
}
