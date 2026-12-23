//! Glasmurmeln auf der Mining-Seite, im Muster des Logos. Beim Minen rollen sie schneller.
//!
//! Gerechnet wird in Bildhöhen, damit dieselben Murmeln in jede Fläche passen. Ein Zeichen
//! zeigt mit `▀` zwei Bildpunkte übereinander, die sind dann etwa quadratisch.

use super::draw::{BACK, LINE, blend};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

const GRAVITY: f32 = 5.0;
/// Rest der Geschwindigkeit nach dem Aufprall auf den Boden.
const BOUNCE: f32 = 0.55;
const GOLD: usize = 0;
/// Farben einer Murmel im Muster des Logos.
struct Paint {
    /// Glas oben links und unten rechts.
    body: [Color; 2],
    /// Die beiden äußeren Blätter, das mittlere ist weiß.
    leaves: [Color; 2],
    /// Schatten am Rand.
    edge: Color,
}

const fn paint(body: [u32; 2], leaves: [u32; 2], edge: u32) -> Paint {
    const fn c(v: u32) -> Color {
        Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }
    Paint { body: [c(body[0]), c(body[1])], leaves: [c(leaves[0]), c(leaves[1])], edge: c(edge) }
}

const WHITE: Color = Color::Rgb(255, 255, 255);
const LOGO: usize = 1;
const COLORS: [Paint; 4] = [
    paint([0xf2b83a, 0xc77a12], [0xffe9a8, 0xffd27a], 0x4a2a05),
    paint([0x1f6bff, 0xa020e0], [0x5fbcff, 0xdca4ff], 0x1a0b5e),
    paint([0x12a5b8, 0x1f5fd0], [0x9af0e4, 0x8fc4ff], 0x06264a),
    paint([0x7a4bf0, 0xc02fb4], [0xb9a2ff, 0xffb4e2], 0x2c0a4e),
];
/// Neigung des Musters im Logo, 32 Grad.
const TILT: f32 = 0.558_505;

struct Marble {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    r: f32,
    /// So schnell rollt sie von sich aus.
    speed: f32,
    angle: f32,
    color: usize,
    /// Rollt aus dem Bild und verschwindet.
    leaving: bool,
}

pub(super) struct Scene {
    marbles: Vec<Marble>,
    random: u32,
}

impl Scene {
    pub(super) fn new() -> Self {
        let mut s = Scene { marbles: vec![], random: 0x9e37_79b9 };
        for color in 1..=3 {
            s.add(color, 0.9 * color as f32 - 0.3);
        }
        s
    }

    #[cfg(test)]
    pub(super) fn count(&self) -> usize {
        self.marbles.len()
    }

    fn random(&mut self) -> f32 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 17;
        self.random ^= self.random << 5;
        (self.random >> 8) as f32 / (1u32 << 24) as f32
    }

    fn add(&mut self, color: usize, x: f32) {
        let r = if color == GOLD { 0.4 } else { 0.28 + 0.1 * self.random() };
        let speed = 0.7 + 0.5 * self.random();
        let vx = if self.random() < 0.5 { -speed } else { speed };
        self.marbles.push(Marble { x, y: -r, vx, vy: 0.0, r, speed, angle: 0.0, color, leaving: false });
    }

    /// Eine goldene Murmel fällt herein und löst die vorige ab.
    pub(super) fn reward(&mut self) {
        let gold = |m: &&mut Marble| m.color == GOLD && !m.leaving;
        if let Some(last) = self.marbles.iter_mut().find(gold) {
            last.leaving = true;
        }
        let x = 0.6 + self.random();
        self.add(GOLD, x);
    }

    /// Wie viele Murmeln bequem nebeneinander passen.
    fn room(width: f32) -> usize {
        (width as usize).clamp(1, 4)
    }

    /// Rechnet `seconds` weiter, in einer Fläche von `area`. Mit `fast` rollen die
    /// Murmeln flott, sonst gemächlich.
    pub(super) fn step(&mut self, seconds: f32, area: Rect, fast: bool) {
        let size = 1.0 / f32::from(area.height * 2).max(1.0);
        let (width, floor) = (f32::from(area.width) * size, 1.0 - size);
        // Bewusst träge nach einer Pause, sonst springen die Murmeln.
        let dt = seconds.clamp(0.0, 0.1) / 4.0;
        let staying = self.marbles.iter().filter(|m| !m.leaving).count();
        // Die ältesten machen Platz.
        for m in self.marbles.iter_mut().filter(|m| !m.leaving).take(staying.saturating_sub(Self::room(width))) {
            m.leaving = true;
        }
        for _ in 0..4 {
            for m in &mut self.marbles {
                m.vy += GRAVITY * dt;
                let wanted = (m.speed * if fast || m.leaving { 1.0 } else { 0.4 }).copysign(m.vx);
                m.vx += (wanted - m.vx) * (0.8 * dt);
                m.x += m.vx * dt;
                m.y += m.vy * dt;
                m.angle = (m.angle + m.vx * dt / m.r) % std::f32::consts::TAU;
                if m.y > floor - m.r {
                    m.y = floor - m.r;
                    m.vy = if m.vy > 0.3 { -m.vy * BOUNCE } else { 0.0 };
                }
                if m.leaving {
                    continue;
                }
                if m.x < m.r {
                    (m.x, m.vx) = (m.r, m.vx.abs());
                } else if m.x > width - m.r {
                    (m.x, m.vx) = ((width - m.r).max(m.r), -m.vx.abs());
                }
            }
            for i in 1..self.marbles.len() {
                let (left, right) = self.marbles.split_at_mut(i);
                left.iter_mut().for_each(|a| collide(a, &mut right[0]));
            }
        }
        self.marbles.retain(|m| !m.leaving || (-m.r..width + m.r).contains(&m.x));
    }

    pub(super) fn draw(&self, buffer: &mut Buffer, area: Rect) {
        let area = area.intersection(buffer.area);
        let rows = f32::from(area.height * 2);
        for y in 0..area.height {
            for x in 0..area.width {
                let dot = |row: u16| self.dot((f32::from(x) + 0.5) / rows, (f32::from(row) + 0.5) / rows, 1.0 / rows);
                let (top, bottom) = (dot(2 * y), dot(2 * y + 1));
                set(buffer, area.x + x, area.y + y, top, bottom);
            }
        }
    }

    /// Farbe eines Bildpunkts der Größe `size`.
    fn dot(&self, x: f32, y: f32, size: f32) -> Color {
        let mut color = BACK;
        if y > 1.0 - size {
            // Der Boden, mit Schatten unter den Murmeln.
            let shadow = |m: &Marble| (1.0 - (x - m.x).abs() / m.r).max(0.0) * (1.0 - (1.0 - size - m.r - m.y) * 2.0).clamp(0.0, 1.0);
            let dark = self.marbles.iter().map(shadow).fold(0.0, f32::max);
            color = blend(LINE, BACK, dark);
        }
        for m in &self.marbles {
            let (dx, dy) = ((x - m.x) / m.r, (y - m.y) / m.r);
            let far = dx.hypot(dy);
            // Weicher Rand statt Treppenstufen.
            let cover = ((1.0 - far) * m.r / size + 0.5).clamp(0.0, 1.0);
            if cover > 0.0 {
                // `smooth` mischt am Rand schon den Hintergrund ein, das genügt.
                let marble = smooth(m.color, m.angle, dx, dy, size / m.r);
                color = if far * m.r + size < m.r || color == BACK { marble } else { blend(color, marble, cover) };
            }
        }
        color
    }
}

fn collide(a: &mut Marble, b: &mut Marble) {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let (far, near) = (dx.hypot(dy), a.r + b.r);
    if far >= near || a.leaving || b.leaving {
        return;
    }
    let (nx, ny) = if far > 1e-4 { (dx / far, dy / far) } else { (1.0, 0.0) };
    let push = (near - far) / 2.0;
    a.x -= nx * push;
    a.y -= ny * push;
    b.x += nx * push;
    b.y += ny * push;
    let closing = (a.vx - b.vx) * nx + (a.vy - b.vy) * ny;
    if closing > 0.0 {
        a.vx -= closing * nx;
        a.vy -= closing * ny;
        b.vx += closing * nx;
        b.vy += closing * ny;
    }
}

/// Waagrechte Lage einer Kurve des Logos auf Höhe `y`. Sie läuft von oben nach unten,
/// `one` und `two` ziehen sie zur Seite.
fn curve(y: f32, one: f32, two: f32) -> f32 {
    let (mut low, mut high) = (0.0f32, 1.0f32);
    let mut t = 0.5;
    for _ in 0..10 {
        let s = 1.0 - t;
        let at = -0.78 * s * s * s - 0.9 * s * s * t + 0.9 * s * t * t + 0.78 * t * t * t;
        if at < y { low = t } else { high = t }
        t = (low + high) / 2.0;
    }
    3.0 * (1.0 - t) * t * ((1.0 - t) * one + t * two)
}

/// Eine Stelle der Kugel, von der Mitte aus in Radien. Das Muster dreht sich um `angle`,
/// Licht und Schatten bleiben stehen.
fn glass(color: usize, angle: f32, dx: f32, dy: f32) -> Color {
    let p = &COLORS[color];
    let (sin, cos) = (angle + TILT).sin_cos();
    let (u, v) = (dx * cos + dy * sin, dy * cos - dx * sin);
    let mut c = blend(p.body[0], p.body[1], ((dx + dy) / 2.0 + 0.5).clamp(0.0, 1.0));
    let edge = ((dx + 0.16).hypot(dy + 0.24) / 1.24 - 0.6) / 0.4;
    c = blend(c, p.edge, edge.clamp(0.0, 1.0) * 0.55);
    if v.abs() < 0.78 {
        let within = |a: (f32, f32), b: (f32, f32)| (curve(v, a.0, a.1)..curve(v, b.0, b.1)).contains(&u);
        if within((0.25, -0.75), (0.75, -0.25)) {
            c = WHITE;
        } else if within((-0.75, -1.325), (-0.25, -1.075)) {
            c = p.leaves[0];
        } else if within((1.075, 0.25), (1.325, 0.75)) {
            c = p.leaves[1];
        }
    }
    // Der Lichtbogen oben links.
    let side = dy.atan2(dx);
    if (dx.hypot(dy) - 0.88).abs() < 0.07 && (-2.77..-2.07).contains(&side) {
        c = blend(c, WHITE, 0.85);
    }
    c
}

/// Mittlere Farbe des Bildpunkts um (`dx`, `dy`), `size` ist seine Breite in Radien.
fn smooth(color: usize, angle: f32, dx: f32, dy: f32, size: f32) -> Color {
    const N: usize = 4;
    let mut sum = [0.0f32; 3];
    let mut count = 0.0;
    for i in 0..N * N {
        let shift = |k: usize| ((k as f32 + 0.5) / N as f32 - 0.5) * size;
        let (x, y) = (dx + shift(i % N), dy + shift(i / N));
        if x * x + y * y <= 1.0
            && let Color::Rgb(r, g, b) = glass(color, angle, x, y)
        {
            sum = [sum[0] + f32::from(r), sum[1] + f32::from(g), sum[2] + f32::from(b)];
            count += 1.0;
        }
    }
    if count == 0.0 {
        return BACK;
    }
    let [r, g, b] = sum.map(|v| (v / count) as u8);
    blend(BACK, Color::Rgb(r, g, b), count / (N * N) as f32)
}

/// Das Zeichen des Logos, so groß es in `area` passt.
pub(super) fn logo(buffer: &mut Buffer, area: Rect) {
    let area = area.intersection(buffer.area);
    let r = f32::from((area.height * 2).min(area.width)) / 2.0;
    if r < 3.0 {
        return;
    }
    let (cx, cy) = (f32::from(area.width) / 2.0, f32::from(area.height));
    for y in 0..area.height {
        for x in 0..area.width {
            let dot = |row: u16| {
                let (dx, dy) = ((f32::from(x) + 0.5 - cx) / r, (f32::from(row) + 0.5 - cy) / r);
                smooth(LOGO, 0.0, dx, dy, 1.0 / r)
            };
            set(buffer, area.x + x, area.y + y, dot(2 * y), dot(2 * y + 1));
        }
    }
}

fn set(buffer: &mut Buffer, x: u16, y: u16, top: Color, bottom: Color) {
    if (top, bottom) != (BACK, BACK) {
        buffer[(x, y)].set_symbol("▀").set_fg(top).set_bg(bottom);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pattern_matches_the_logo() {
        // Stellen aus dem gerenderten Logo.
        assert_eq!(glass(LOGO, -TILT, 0.0, 0.0), WHITE);
        assert_eq!(glass(LOGO, -TILT, -0.62, 0.25), COLORS[LOGO].leaves[0]);
        assert_eq!(glass(LOGO, -TILT, 0.62, -0.25), COLORS[LOGO].leaves[1]);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 30, 12));
        for (w, h) in [(0, 0), (1, 1), (5, 2), (16, 8), (30, 12), (99, 99)] {
            logo(&mut buffer, Rect::new(0, 0, w, h));
        }
    }

    #[test]
    fn marbles_stay_in_the_picture() {
        let mut s = Scene::new();
        for i in 0..6000 {
            if i % 40 == 0 {
                s.reward();
            }
            // Auch wenn das Fenster ständig seine Größe ändert.
            let area = Rect::new(0, 0, [76, 30, 9, 1][i / 200 % 4], [6, 10, 3, 1][i / 300 % 4]);
            s.step([0.06, 0.0, 9.0][i % 3], area, i / 100 % 3 > 0);
            let width = f32::from(area.width) / f32::from(area.height * 2);
            for m in s.marbles.iter().filter(|m| !m.leaving) {
                assert!(m.x.is_finite() && m.y.is_finite() && m.vx.abs() < 20.0 && m.vy.abs() < 20.0);
                assert!((-1.0..width + 2.0).contains(&m.x) && m.y < 1.5, "{} {} bei {width}", m.x, m.y);
            }
            assert!(s.marbles.len() < 60);
            let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 5));
            s.draw(&mut buffer, area);
        }
        let area = Rect::new(0, 0, 76, 6);
        for fast in [false, true] {
            for _ in 0..500 {
                s.step(0.06, area, fast);
                assert!(s.marbles.iter().all(|m| m.vx != 0.0), "sie bleiben nie stehen");
            }
        }
    }
}
