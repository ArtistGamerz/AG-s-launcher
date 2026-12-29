use eframe::egui::{self, Color32, ColorImage, Pos2, Rect, TextureHandle, TextureOptions, Vec2};
use image::AnimationDecoder;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

/// Colours for the animated background: (saved name, hue turn, saturation).
pub const THEMES: [(&str, f32, f32); 9] = [
    ("Red", 0.0, 1.0),
    ("Orange", 24.0, 1.0),
    ("Gold", 45.0, 1.0),
    ("Green", 135.0, 0.9),
    ("Cyan", 185.0, 0.9),
    ("Blue", 220.0, 1.0),
    ("Purple", 270.0, 0.95),
    ("Pink", 325.0, 0.95),
    ("Grey", 0.0, 0.0),
];

/// Turns one of the red design colours into the chosen theme's colour.
pub fn tint(theme: &str, r: u8, g: u8, b: u8) -> Color32 {
    let (_, turn, saturation) = THEMES
        .iter()
        .find(|t| t.0 == theme)
        .copied()
        .unwrap_or(THEMES[0]);
    let (rf, gf, bf) = (r as f32, g as f32, b as f32);
    let max = rf.max(gf).max(bf);
    let chroma = max - rf.min(gf).min(bf);
    let hue = if chroma == 0.0 {
        0.0
    } else if max == rf {
        60.0 * ((gf - bf) / chroma)
    } else if max == gf {
        60.0 * ((bf - rf) / chroma + 2.0)
    } else {
        60.0 * ((rf - gf) / chroma + 4.0)
    };
    let hue = (hue + turn).rem_euclid(360.0);
    let channel = |n: f32| {
        let k = (n + hue / 60.0) % 6.0;
        (max - chroma * saturation * k.min(4.0 - k).clamp(0.0, 1.0)).round() as u8
    };
    Color32::from_rgb(channel(5.0), channel(3.0), channel(1.0))
}

fn faded(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

struct Particle {
    x: f32,
    y: f32,
    speed: f32,
    radius: f32,
}

pub struct ClientBackground {
    particles: Vec<Particle>,
    scene: Option<(String, TextureHandle)>,
    glow: Option<TextureHandle>,
    loaded_key: String,
    frames: Vec<(TextureHandle, f32)>,
    frame_idx: usize,
    frame_timer: f32,
    pub last_error: Option<String>,
    /// Name of one of THEMES.
    pub theme: String,
}

impl ClientBackground {
    pub fn new() -> Self {
        let mut particles = Vec::with_capacity(56);
        let mut seed: u64 = 0x5A17_C0DE_91A2_34F1;
        let mut next_f32 = || -> f32 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as f32) / (u32::MAX as f32 / 2.0)
        };

        for i in 0..56 {
            particles.push(Particle {
                x: next_f32(),
                y: next_f32(),
                speed: 0.02 + next_f32() * 0.06,
                radius: 0.9 + (i % 4) as f32 * 0.45,
            });
        }
        Self {
            particles,
            scene: None,
            glow: None,
            loaded_key: String::new(),
            frames: Vec::new(),
            frame_idx: 0,
            frame_timer: 0.0,
            last_error: None,
            theme: THEMES[0].0.to_string(),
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
            painter.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(18, 6, 8, alpha));
            return;
        }
        self.paint(painter, rect, time, dt);
    }

    pub fn paint(&mut self, painter: &egui::Painter, rect: Rect, time: f64, dt: f32) {
        let ctx = painter.ctx().clone();
        if self.scene.as_ref().map_or(true, |(theme, _)| *theme != self.theme) {
            let art = scene_image(&self.theme);
            let texture = ctx.load_texture("bg_scene", art, TextureOptions::LINEAR);
            self.scene = Some((self.theme.clone(), texture));
        }
        let glow = self
            .glow
            .get_or_insert_with(|| ctx.load_texture("bg_glow", glow_image(), TextureOptions::LINEAR))
            .id();
        let Some((_, scene)) = &self.scene else { return };

        let t = time as f32;
        let whole = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        // A slow camera drift, always zoomed enough to cover the window.
        let zoom = 1.04 + 0.02 * (t * 0.07).sin();
        let scale = (rect.width() / ART_W).max(rect.height() / ART_H) * zoom;
        let size = Vec2::new(ART_W, ART_H) * scale;
        let spare = size - rect.size();
        let drift = Vec2::new(spare.x * 0.3 * (t * 0.05).sin(), spare.y * 0.3 * (t * 0.04).cos());
        let art = Rect::from_center_size(rect.center() + drift, size);
        painter.image(scene.id(), art, whole, Color32::WHITE);

        // Everything below is placed using pixel positions in the artwork.
        let at = |x: f32, y: f32| art.min + Vec2::new(x, y) * scale;
        let theme = self.theme.as_str();
        // Zero alpha makes a colour add light instead of covering the art.
        let light = |x: f32, y: f32, w: f32, h: f32, color: Color32, strength: f32| {
            let k = strength.clamp(0.0, 1.0);
            let c = Color32::from_rgba_premultiplied(
                (color.r() as f32 * k) as u8,
                (color.g() as f32 * k) as u8,
                (color.b() as f32 * k) as u8,
                0,
            );
            let spot = Rect::from_center_size(at(x, y), Vec2::new(w, h) * scale);
            painter.image(glow, spot, whole, c);
        };
        let accent = tint(theme, 255, 40, 40);
        let moonlight = Color32::from_rgb(190, 195, 230);

        // Moon, beam, lanterns and castle windows.
        light(914.0, 229.0, 340.0, 340.0, moonlight, 0.22 + 0.08 * (t * 0.8).sin());
        light(1321.0, 80.0, 70.0, 330.0, accent, 0.45 + 0.30 * (t * 2.1).sin());
        for (n, (x, y, size)) in [
            (216.0, 603.0, 170.0),
            (1298.0, 662.0, 110.0),
            (1317.0, 272.0, 100.0),
            (1490.0, 322.0, 80.0),
            (1283.0, 420.0, 210.0),
        ]
        .into_iter()
        .enumerate()
        {
            let n = n as f32;
            let flicker = (t * 7.3 + n * 2.0).sin() * (t * 3.1 + n).sin();
            light(x, y, size, size, accent, 0.30 + 0.16 * flicker);
        }

        // Stars.
        for n in 0..36 {
            let n = n as f32;
            let x = 520.0 + (n * 263.0) % 760.0;
            let y = 12.0 + (n * 97.0) % 180.0;
            let blink = (t * (0.9 + (n % 5.0) * 0.3) + n * 1.7).sin().max(0.0);
            light(x, y, 11.0, 11.0, Color32::WHITE, blink * blink);
        }

        // Fog rolling through the valley.
        let mist = tint(theme, 150, 112, 130);
        for n in 0..11 {
            let n = n as f32;
            let speed = 9.0 + (n % 4.0) * 5.0;
            let x = (n * 197.0 + t * speed).rem_euclid(ART_W + 600.0) - 300.0;
            let y = 560.0 + (n * 53.0) % 190.0 + 8.0 * (t * 0.3 + n).sin();
            light(x, y, 520.0, 120.0, mist, 0.16);
        }

        // Ripples on the river.
        for n in 0..22 {
            let n = n as f32;
            let y = 805.0 + (n * 29.0) % 130.0;
            let x = 940.0 + (n * 71.0) % 190.0 + 18.0 * (t * 0.7 + n).sin();
            let shine = (t * 1.6 + n * 2.3).sin().max(0.0);
            light(x, y, 90.0, 9.0, accent, shine * 0.8);
        }

        // Embers rising past the camera.
        let step = dt.clamp(0.0, 0.05);
        for (n, p) in self.particles.iter_mut().enumerate() {
            p.y -= p.speed * step;
            if p.y < -0.05 {
                p.y = 1.05;
            }
            let sway = 0.012 * (t * 1.3 + n as f32).sin();
            let x = rect.left() + (p.x + sway) * rect.width();
            let pos = Pos2::new(x, rect.top() + p.y * rect.height());
            // Brightest near the bottom, gone by the top.
            let fade = p.y.clamp(0.0, 1.0);
            painter.circle_filled(pos, p.radius * 3.0, faded(accent, (40.0 * fade) as u8));
            painter.rect_filled(
                Rect::from_center_size(pos, Vec2::splat(p.radius * 1.6)),
                0.0,
                faded(tint(theme, 255, 120, 100), (230.0 * fade) as u8),
            );
        }
    }
}

const ART_W: f32 = 1672.0;
const ART_H: f32 = 941.0;

/// The built-in artwork, with its reds turned into the theme colour. The
/// moon, clouds and fog have little colour, so they stay as painted.
fn scene_image(theme: &str) -> ColorImage {
    let mut art = image::load_from_memory(include_bytes!("../assets/scene.jpg"))
        .expect("the built-in artwork is a valid JPEG")
        .to_rgba8();
    if theme != THEMES[0].0 {
        for p in art.pixels_mut() {
            let [r, g, b, _] = p.0;
            let max = r.max(g).max(b);
            if max - r.min(g).min(b) > 24 && max == r {
                let c = tint(theme, r, g, b);
                p.0 = [c.r(), c.g(), c.b(), 255];
            }
        }
    }
    ColorImage::from_rgba_unmultiplied([art.width() as usize, art.height() as usize], art.as_raw())
}

/// A soft round spot, used for every light and patch of fog.
fn glow_image() -> ColorImage {
    const N: usize = 64;
    let mut pixels = Vec::with_capacity(N * N);
    for y in 0..N {
        for x in 0..N {
            let dx = (x as f32 + 0.5) / N as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / N as f32 * 2.0 - 1.0;
            let near = (1.0 - (dx * dx + dy * dy).sqrt()).max(0.0);
            let v = (near * near * 255.0) as u8;
            pixels.push(Color32::from_rgba_premultiplied(v, v, v, v));
        }
    }
    ColorImage { size: [N, N], pixels }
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
