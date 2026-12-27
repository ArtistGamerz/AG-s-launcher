//! Mod pictures, loaded in the background and cached.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui::{self, Color32, ColorImage, Rounding, Sense, TextureHandle, Vec2};

const MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Default, Clone)]
pub struct Icons {
    cache: Arc<Mutex<HashMap<String, Option<TextureHandle>>>>,
}

pub enum Source {
    Web(String),
    Jar(PathBuf),
}

impl Icons {
    /// Draws the picture, or the first letter of `name` while there is none.
    pub fn show(&self, ui: &mut egui::Ui, source: Source, name: &str) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(48.0), Sense::hover());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let key = match &source {
            Source::Web(url) => url.clone(),
            Source::Jar(path) => path.to_string_lossy().to_string(),
        };
        let cached = self.cache.lock().unwrap().get(&key).cloned();
        match cached {
            Some(Some(tex)) => {
                egui::Image::new(&tex)
                    .rounding(Rounding::same(10.0))
                    .paint_at(ui, rect);
                return;
            }
            Some(None) => {}
            None => {
                self.cache.lock().unwrap().insert(key.clone(), None);
                let (cache, ctx) = (self.cache.clone(), ui.ctx().clone());
                thread::spawn(move || {
                    let bytes = match source {
                        Source::Web(url) => download(&url),
                        Source::Jar(path) => from_jar(&path),
                    };
                    let Some(img) = bytes.and_then(|b| image::load_from_memory(&b).ok()) else {
                        return;
                    };
                    let small = img.thumbnail(96, 96).to_rgba8();
                    let size = [small.width() as usize, small.height() as usize];
                    let ci = ColorImage::from_rgba_unmultiplied(size, small.as_raw());
                    let tex = ctx.load_texture(&key, ci, egui::TextureOptions::LINEAR);
                    cache.lock().unwrap().insert(key, Some(tex));
                    ctx.request_repaint();
                });
            }
        }
        ui.painter()
            .rect_filled(rect, 10.0, Color32::from_rgb(70, 36, 40));
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            name.chars().next().unwrap_or('?').to_uppercase(),
            egui::FontId::proportional(20.0),
            Color32::WHITE,
        );
    }
}

fn read_limited(source: impl Read) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    source.take(MAX_BYTES).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

fn download(url: &str) -> Option<Vec<u8>> {
    if !url.starts_with("https://") {
        return None;
    }
    let client = reqwest::blocking::Client::builder()
        .user_agent("AGsLauncher/2.1")
        .timeout(Duration::from_secs(20))
        .build()
        .ok()?;
    let resp = client.get(url).send().ok()?.error_for_status().ok()?;
    read_limited(resp)
}

/// Fabric mods name their icon inside `fabric.mod.json`.
fn from_jar(path: &Path) -> Option<Vec<u8>> {
    let mut jar = zip::ZipArchive::new(fs::File::open(path).ok()?).ok()?;
    // Resource packs keep their picture here.
    if let Ok(entry) = jar.by_name("pack.png") {
        return read_limited(entry);
    }
    let info: serde_json::Value =
        serde_json::from_slice(&read_limited(jar.by_name("fabric.mod.json").ok()?)?).ok()?;
    let icon = &info["icon"];
    let name = icon
        .as_str()
        .or_else(|| icon.as_object()?.values().next()?.as_str())?;
    let entry = jar.by_name(name.trim_start_matches("./")).ok()?;
    read_limited(entry)
}
