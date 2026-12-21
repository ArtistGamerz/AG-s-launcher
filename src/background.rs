use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2};

struct Particle {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    radius: f32,
    alpha: u8,
}

pub struct ClientBackground {
    particles: Vec<Particle>,
}

impl ClientBackground {
    pub fn new() -> Self {
        let mut particles = Vec::with_capacity(48);
        // Deterministic pseudo-random distribution so we need no extra RNG crate
        let mut seed: u64 = 0x5A17_C0DE_91A2_34F1;
        let mut next_f32 = || -> f32 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as f32) / (u32::MAX as f32 / 2.0)
        };

        for i in 0..48 {
            particles.push(Particle {
                x: next_f32(),
                y: next_f32(),
                vx: (next_f32() - 0.5) * 0.025,
                vy: (next_f32() - 0.5) * 0.025 - 0.008,
                radius: 1.4 + (i % 4) as f32 * 0.7,
                alpha: 65 + ((i * 19) % 110) as u8,
            });
        }
        Self { particles }
    }

    pub fn paint(&mut self, painter: &egui::Painter, rect: Rect, time: f64, dt: f32) {
        // 1. Deep obsidian -> midnight indigo vertical gradient (Fast Client / OneClient base)
        let top_col = Color32::from_rgb(8, 10, 20);
        let mid_col = Color32::from_rgb(13, 17, 34);
        let bot_col = Color32::from_rgb(7, 9, 18);

        let steps = 16;
        for i in 0..steps {
            let t0 = i as f32 / steps as f32;
            let t1 = (i + 1) as f32 / steps as f32;
            let band = Rect::from_min_max(
                Pos2::new(rect.left(), rect.top() + rect.height() * t0),
                Pos2::new(rect.right(), rect.top() + rect.height() * t1 + 1.0),
            );
            let c = if t0 < 0.5 {
                lerp_color(top_col, mid_col, t0 * 2.0)
            } else {
                lerp_color(mid_col, bot_col, (t0 - 0.5) * 2.0)
            };
            painter.rect_filled(band, 0.0, c);
        }

        // 2. Drifting atmospheric neon glows (cyan + electric violet)
        let t = time as f32;
        let orb1 = Pos2::new(
            rect.left() + rect.width() * (0.22 + 0.08 * (t * 0.28).sin()),
            rect.top() + rect.height() * (0.28 + 0.07 * (t * 0.22).cos()),
        );
        let orb2 = Pos2::new(
            rect.left() + rect.width() * (0.78 + 0.07 * (t * 0.24).cos()),
            rect.top() + rect.height() * (0.70 + 0.08 * (t * 0.31).sin()),
        );
        let orb3 = Pos2::new(
            rect.left() + rect.width() * (0.55 + 0.10 * (t * 0.17).sin()),
            rect.top() + rect.height() * (0.18 + 0.05 * (t * 0.29).cos()),
        );

        paint_glow(painter, orb1, rect.width() * 0.34, Color32::from_rgb(56, 189, 248), 26);
        paint_glow(painter, orb2, rect.width() * 0.38, Color32::from_rgb(139, 92, 246), 28);
        paint_glow(painter, orb3, rect.width() * 0.26, Color32::from_rgb(59, 130, 246), 18);

        // 3. Subtle cyber perspective grid
        let grid_col = Color32::from_rgba_unmultiplied(148, 163, 184, 14);
        let spacing = 48.0;
        let offset_x = (t * 8.0) % spacing;
        let mut x = rect.left() - spacing + offset_x;
        while x < rect.right() {
            painter.line_segment(
                [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                Stroke::new(1.0_f32, grid_col),
            );
            x += spacing;
        }
        let mut y = rect.top();
        while y < rect.bottom() {
            painter.line_segment(
                [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
                Stroke::new(1.0_f32, grid_col),
            );
            y += spacing;
        }

        // 4. Update & draw constellation particles
        let clamped_dt = dt.clamp(0.0, 0.05);
        for p in &mut self.particles {
            p.x = (p.x + p.vx * clamped_dt).rem_euclid(1.0);
            p.y = (p.y + p.vy * clamped_dt).rem_euclid(1.0);
        }

        let positions: Vec<(Pos2, u8, f32)> = self
            .particles
            .iter()
            .map(|p| {
                (
                    Pos2::new(
                        rect.left() + p.x * rect.width(),
                        rect.top() + p.y * rect.height(),
                    ),
                    p.alpha,
                    p.radius,
                )
            })
            .collect();

        // Subtle connecting lines between nearby particles
        let max_dist = 115.0;
        for i in 0..positions.len() {
            for j in (i + 1)..positions.len() {
                let d = positions[i].0.distance(positions[j].0);
                if d < max_dist {
                    let strength = ((1.0 - d / max_dist) * 42.0) as u8;
                    painter.line_segment(
                        [positions[i].0, positions[j].0],
                        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(125, 211, 252, strength)),
                    );
                }
            }
        }

        for (pos, alpha, radius) in positions {
            painter.circle_filled(
                pos,
                radius * 2.2,
                Color32::from_rgba_unmultiplied(56, 189, 248, alpha / 4),
            );
            painter.circle_filled(
                pos,
                radius,
                Color32::from_rgba_unmultiplied(224, 242, 254, alpha),
            );
        }

        // 5. Diagonal subtle light sheen across top
        let sheen_start = rect.left_top() + Vec2::new(rect.width() * 0.1, 0.0);
        let sheen_end = rect.left_top() + Vec2::new(rect.width() * 0.9, rect.height() * 0.35);
        painter.line_segment(
            [sheen_start, sheen_end],
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 8)),
        );
    }
}

fn paint_glow(painter: &egui::Painter, center: Pos2, radius: f32, color: Color32, max_alpha: u8) {
    let rings = 8;
    for i in (1..=rings).rev() {
        let frac = i as f32 / rings as f32;
        let alpha = ((1.0 - frac * 0.85) * max_alpha as f32) as u8;
        painter.circle_filled(
            center,
            radius * frac,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha),
        );
    }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    Color32::from_rgb(
        (a.r() as f32 + (b.r() as f32 - a.r() as f32) * t) as u8,
        (a.g() as f32 + (b.g() as f32 - a.g() as f32) * t) as u8,
        (a.b() as f32 + (b.b() as f32 - a.b() as f32) * t) as u8,
    )
}
