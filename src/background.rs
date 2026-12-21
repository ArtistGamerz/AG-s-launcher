use eframe::egui::{self, Color32, ColorImage, Pos2, Rect, Stroke, TextureHandle, TextureOptions, Vec2};
use image::AnimationDecoder;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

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
    loaded_key: String,
    frames: Vec<(TextureHandle, f32)>,
    frame_idx: usize,
    frame_timer: f32,
    pub last_error: Option<String>,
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
        Self {
            particles,
            loaded_key: String::new(),
            frames: Vec::new(),
            frame_idx: 0,
            frame_timer: 0.0,
            last_error: None,
        }
    }

    pub fn ensure_media(&mut self, ctx: &egui::Context, mode: &str, path_str: &str) {
        if mode == "animated" || path_str.trim().is_empty() {
            if !self.loaded_key.is_empty() {
                self.frames.clear();
                self.loaded_key.clear();
                self.last_error = None;
            }
            return;
        }
        let key = format!("{mode}::{path_str}");
        if self.loaded_key == key {
            return;
        }
        self.loaded_key = key;
        self.frames.clear();
        self.frame_idx = 0;
        self.frame_timer = 0.0;
        self.last_error = None;

        let path = Path::new(path_str);
        if !path.exists() {
            self.last_error = Some(format!("Background file not found: {path_str}"));
            return;
        }

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if ext == "gif" {
            match fs::File::open(path) {
                Ok(file) => match image::codecs::gif::GifDecoder::new(std::io::BufReader::new(file)) {
                    Ok(dec) => {
                        let mut count = 0usize;
                        for frame in dec.into_frames().flatten() {
                            let delay = frame.delay().numer_denom_ms();
                            let secs = (delay.0 as f32 / delay.1.max(1) as f32) / 1000.0;
                            let rgba = frame.into_buffer();
                            let size = [rgba.width() as usize, rgba.height() as usize];
                            let ci = ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                            let tex = ctx.load_texture(
                                format!("bg_gif_{count}"),
                                ci,
                                TextureOptions::LINEAR,
                            );
                            self.frames.push((tex, secs.max(0.02)));
                            count += 1;
                            if count >= 180 {
                                break;
                            }
                        }
                        if self.frames.is_empty() {
                            self.last_error = Some("GIF had no readable frames.".to_string());
                        }
                    }
                    Err(e) => self.last_error = Some(format!("GIF decode error: {e}")),
                },
                Err(e) => self.last_error = Some(format!("Failed opening GIF: {e}")),
            }
            return;
        }

        if matches!(ext.as_str(), "mp4" | "webm" | "mov" | "mkv" | "avi") {
            match extract_video_frames(path) {
                Ok(frame_paths) => {
                    for (i, fp) in frame_paths.iter().enumerate() {
                        if let Ok(img) = image::open(fp) {
                            let rgba = img.to_rgba8();
                            let size = [rgba.width() as usize, rgba.height() as usize];
                            let ci = ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                            let tex = ctx.load_texture(
                                format!("bg_vid_{i}"),
                                ci,
                                TextureOptions::LINEAR,
                            );
                            self.frames.push((tex, 1.0 / 24.0));
                        }
                    }
                    if self.frames.is_empty() {
                        self.last_error = Some("Could not decode extracted video frames.".to_string());
                    }
                }
                Err(e) => self.last_error = Some(e),
            }
            return;
        }

        // Static image (png, jpg, jpeg, webp, etc.)
        match image::open(path) {
            Ok(img) => {
                let rgba = img.to_rgba8();
                let size = [rgba.width() as usize, rgba.height() as usize];
                let ci = ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                let tex = ctx.load_texture("bg_wallpaper", ci, TextureOptions::LINEAR);
                self.frames.push((tex, 1.0));
            }
            Err(e) => self.last_error = Some(format!("Image load error: {e}")),
        }
    }

    pub fn paint_with_mode(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        rect: Rect,
        time: f64,
        dt: f32,
        mode: &str,
        path_str: &str,
        dim: f32,
    ) {
        self.ensure_media(ctx, mode, path_str);
        if mode != "animated" && !self.frames.is_empty() {
            if self.frames.len() > 1 {
                self.frame_timer += dt.clamp(0.0, 0.1);
                let delay = self.frames[self.frame_idx].1;
                if self.frame_timer >= delay {
                    self.frame_timer -= delay;
                    self.frame_idx = (self.frame_idx + 1) % self.frames.len();
                }
            }
            let tex = &self.frames[self.frame_idx].0;
            let tex_size = tex.size_vec2();
            let scale = (rect.width() / tex_size.x).max(rect.height() / tex_size.y);
            let draw_w = tex_size.x * scale;
            let draw_h = tex_size.y * scale;
            let draw_rect = Rect::from_center_size(rect.center(), Vec2::new(draw_w, draw_h));
            painter.image(
                tex.id(),
                draw_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
            let alpha = (dim.clamp(0.0, 0.9) * 255.0) as u8;
            painter.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(6, 9, 18, alpha));
            return;
        }
        self.paint(painter, rect, time, dt);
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

fn extract_video_frames(video_path: &Path) -> Result<Vec<PathBuf>, String> {
    let cache_dir = crate::config::root_dir().join("bg_cache");
    if cache_dir.exists() {
        let _ = fs::remove_dir_all(&cache_dir);
    }
    fs::create_dir_all(&cache_dir).map_err(|e| format!("Failed creating bg_cache: {e}"))?;

    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-y",
        "-i",
        &video_path.to_string_lossy(),
        "-vf",
        "fps=24,scale=1280:-1",
        "-t",
        "8",
    ])
    .arg(cache_dir.join("frame_%04d.jpg"));
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = cmd.output().map_err(|_| {
        "MP4/WebM video backgrounds require 'ffmpeg' on PATH (or use an animated .gif / image wallpaper instead).".to_string()
    })?;

    if !out.status.success() {
        return Err("ffmpeg failed to decode video background.".to_string());
    }

    let mut frames: Vec<PathBuf> = fs::read_dir(&cache_dir)
        .map_err(|e| format!("Failed reading bg_cache: {e}"))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jpg"))
        .collect();
    frames.sort();
    Ok(frames)
}
