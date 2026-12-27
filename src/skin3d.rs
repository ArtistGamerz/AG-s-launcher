//! Rotatable 3D preview of a Minecraft skin (and cape), drawn with egui meshes.

use std::path::Path;
use std::time::SystemTime;

use eframe::egui::{
    self, epaint::Vertex, pos2, Color32, ColorImage, Mesh, Pos2, Rect, Sense, Shape,
    TextureHandle, TextureOptions, Vec2,
};

struct Loaded {
    tex: TextureHandle,
    width: f32,
    height: f32,
    hat_opaque: bool,
}

#[derive(Default)]
struct Slot {
    key: Option<(String, Option<SystemTime>)>,
    img: Option<Loaded>,
}

impl Slot {
    /// Reloads only when the path or the file's modified time changes.
    fn update(&mut self, ctx: &egui::Context, path: &str, name: &str) {
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        let key = Some((path.to_string(), modified));
        if self.key == key {
            return;
        }
        self.key = key;
        self.img = read_png(Path::new(path)).ok().map(|rgba| {
            let size = [rgba.width() as usize, rgba.height() as usize];
            // A 64x32 skin with a solid hat area has no real hat layer.
            let hat_opaque = rgba.height() * 2 == rgba.width() && {
                let s = rgba.width() / 64;
                (32 * s..64 * s).all(|x| (0..16 * s).all(|y| rgba.get_pixel(x, y)[3] == 255))
            };
            let image = ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            Loaded {
                tex: ctx.load_texture(name, image, TextureOptions::NEAREST),
                width: 64.0,
                height: 64.0 * size[1] as f32 / size[0] as f32,
                hat_opaque,
            }
        });
    }
}

fn read_png(path: &Path) -> Result<image::RgbaImage, String> {
    let (w, h) = image::image_dimensions(path).map_err(|e| format!("Not a readable PNG: {e}"))?;
    if w < 64 || w > 1024 || w % 64 != 0 || (h != w && h * 2 != w) {
        return Err(format!("A skin or cape must be 64x64 or 64x32, this is {w}x{h}."));
    }
    Ok(image::open(path)
        .map_err(|e| format!("Not a readable PNG: {e}"))?
        .to_rgba8())
}

pub fn check_texture(path: &Path) -> Result<(), String> {
    read_png(path).map(|_| ())
}

pub struct SkinView {
    skin: Slot,
    cape: Slot,
    yaw: f32,
}

impl Default for SkinView {
    fn default() -> Self {
        Self { skin: Slot::default(), cape: Slot::default(), yaw: 0.5 }
    }
}

/// Box in model pixels: centre, size, and texture origin of its unwrapped faces.
#[derive(Clone, Copy)]
struct Part {
    center: [f32; 3],
    size: [f32; 3],
    uv: [f32; 2],
    overlay: Option<[f32; 2]>,
    grow: f32,
    mirror: bool,
    is_cape: bool,
}

struct Face {
    points: [Pos2; 4],
    uvs: [Pos2; 4],
    front: bool,
    shade: u8,
}

const PITCH: f32 = 0.22;

impl SkinView {
    pub fn show(&mut self, ui: &mut egui::Ui, skin: &str, cape: &str, slim: bool, size: Vec2) {
        self.skin.update(ui.ctx(), skin, "preview_skin");
        self.cape.update(ui.ctx(), cape, "preview_cape");
        let (rect, response) = ui.allocate_exact_size(size, Sense::drag());
        let Some(skin) = &self.skin.img else {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Choose a skin to see it in 3D",
                egui::FontId::proportional(14.0),
                Color32::from_gray(170),
            );
            return;
        };
        if response.dragged() {
            self.yaw += response.drag_delta().x * 0.012;
        } else if !response.hovered() {
            self.yaw += ui.input(|i| i.stable_dt).min(0.1) * 0.6;
        }
        response.on_hover_cursor(egui::CursorIcon::Grab);

        let legacy = skin.height < 64.0;
        let arm = if slim { 3.0 } else { 4.0 };
        let arm_x = 4.0 + arm / 2.0;
        let part = |center, size, uv, overlay: Option<[f32; 2]>, grow| Part {
            center,
            size,
            uv,
            overlay,
            grow,
            mirror: false,
            is_cape: false,
        };
        let modern = |o: [f32; 2]| (!legacy).then_some(o);
        let mut parts = vec![
            part(
                [0.0, 28.0, 0.0],
                [8.0, 8.0, 8.0],
                [0.0, 0.0],
                (!skin.hat_opaque).then_some([32.0, 0.0]),
                0.5,
            ),
            part([0.0, 18.0, 0.0], [8.0, 12.0, 4.0], [16.0, 16.0], modern([16.0, 32.0]), 0.25),
            part([-arm_x, 18.0, 0.0], [arm, 12.0, 4.0], [40.0, 16.0], modern([40.0, 32.0]), 0.25),
            part([-2.0, 6.0, 0.0], [4.0, 12.0, 4.0], [0.0, 16.0], modern([0.0, 32.0]), 0.25),
        ];
        // Old 64x32 skins mirror the right arm and leg onto the left.
        let mut left_arm = part([arm_x, 18.0, 0.0], [arm, 12.0, 4.0], [32.0, 48.0], modern([48.0, 48.0]), 0.25);
        let mut left_leg = part([2.0, 6.0, 0.0], [4.0, 12.0, 4.0], [16.0, 48.0], modern([0.0, 48.0]), 0.25);
        if legacy {
            (left_arm.uv, left_arm.mirror) = ([40.0, 16.0], true);
            (left_leg.uv, left_leg.mirror) = ([0.0, 16.0], true);
        }
        parts.extend([left_arm, left_leg]);
        if self.cape.img.is_some() {
            let mut c = part([0.0, 16.0, -2.8], [10.0, 16.0, 1.0], [0.0, 0.0], None, 0.0);
            c.is_cape = true;
            parts.push(c);
        }

        // Far parts first.
        let yaw = self.yaw;
        parts.sort_by(|a, b| rotate(a.center, yaw)[2].total_cmp(&rotate(b.center, yaw)[2]));

        let scale = (rect.height() / 38.0).min(rect.width() / 22.0);
        let painter = ui.painter().with_clip_rect(rect);
        for p in &parts {
            let loaded = match (&self.cape.img, p.is_cape) {
                (Some(cape), true) => cape,
                _ => skin,
            };
            let base = faces(p, p.uv, 0.0, yaw, rect, scale, loaded);
            let over = p.overlay.map(|uv| faces(p, uv, p.grow, yaw, rect, scale, loaded));
            let mut mesh = Mesh::with_texture(loaded.tex.id());
            // Inside of the outer layer, then the body, then the outer layer's front.
            for f in over.iter().flatten().filter(|f| !f.front) {
                push(&mut mesh, f);
            }
            for f in base.iter().filter(|f| f.front) {
                push(&mut mesh, f);
            }
            for f in over.iter().flatten().filter(|f| f.front) {
                push(&mut mesh, f);
            }
            painter.add(Shape::mesh(mesh));
        }
    }

    /// The face of the loaded skin, for an avatar.
    pub fn head(&self, ui: &mut egui::Ui, size: f32) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
        match &self.skin.img {
            Some(s) => {
                for x in [8.0, 40.0] {
                    if x == 40.0 && s.hat_opaque {
                        continue;
                    }
                    let uv = Rect::from_min_max(
                        pos2(x / s.width, 8.0 / s.height),
                        pos2((x + 8.0) / s.width, 16.0 / s.height),
                    );
                    ui.painter().image(s.tex.id(), rect, uv, Color32::WHITE);
                }
            }
            None => {
                ui.painter().rect_filled(rect, 8.0, Color32::from_rgb(70, 36, 40));
            }
        }
    }
}

fn rotate([x, y, z]: [f32; 3], yaw: f32) -> [f32; 3] {
    let (s, c) = yaw.sin_cos();
    let (x, z) = (x * c + z * s, -x * s + z * c);
    let (s, c) = PITCH.sin_cos();
    [x, y * c - z * s, y * s + z * c]
}

fn faces(p: &Part, uv: [f32; 2], grow: f32, yaw: f32, rect: Rect, scale: f32, tex: &Loaded) -> Vec<Face> {
    let [w, h, d] = p.size;
    let [u, v] = uv;
    let [hx, hy, hz] = [w / 2.0 + grow, h / 2.0 + grow, d / 2.0 + grow];
    // Corners as seen from outside: top-left, top-right, bottom-right, bottom-left.
    let front = [[-hx, hy, hz], [hx, hy, hz], [hx, -hy, hz], [-hx, -hy, hz]];
    let back = [[hx, hy, -hz], [-hx, hy, -hz], [-hx, -hy, -hz], [hx, -hy, -hz]];
    let neg_x = [[-hx, hy, -hz], [-hx, hy, hz], [-hx, -hy, hz], [-hx, -hy, -hz]];
    let pos_x = [[hx, hy, hz], [hx, hy, -hz], [hx, -hy, -hz], [hx, -hy, hz]];
    let top = [[-hx, hy, -hz], [hx, hy, -hz], [hx, hy, hz], [-hx, hy, hz]];
    let bottom = [[-hx, -hy, hz], [hx, -hy, hz], [hx, -hy, -hz], [-hx, -hy, -hz]];

    let mut front_uv = [u + d, v + d, w, h];
    let mut back_uv = [u + 2.0 * d + w, v + d, w, h];
    let mut neg_uv = [u, v + d, d, h];
    let mut pos_uv = [u + d + w, v + d, d, h];
    if p.is_cape {
        // The cape's outside faces away from the player.
        std::mem::swap(&mut front_uv, &mut back_uv);
    }
    if p.mirror {
        std::mem::swap(&mut neg_uv, &mut pos_uv);
    }
    [
        (front, front_uv, [0.0, 0.0, 1.0], 255),
        (back, back_uv, [0.0, 0.0, -1.0], 215),
        (neg_x, neg_uv, [-1.0, 0.0, 0.0], 200),
        (pos_x, pos_uv, [1.0, 0.0, 0.0], 200),
        (top, [u + d, v, w, d], [0.0, 1.0, 0.0], 255),
        (bottom, [u + d + w, v, w, d], [0.0, -1.0, 0.0], 170),
    ]
    .into_iter()
    .map(|(corners, [tu, tv, tw, th], normal, shade)| {
        let points = corners.map(|[x, y, z]| {
            let r = rotate(
                [x + p.center[0], y + p.center[1] - 16.0, z + p.center[2]],
                yaw,
            );
            pos2(rect.center().x + r[0] * scale, rect.center().y - r[1] * scale)
        });
        let (mut l, mut r) = (tu / tex.width, (tu + tw) / tex.width);
        if p.mirror {
            std::mem::swap(&mut l, &mut r);
        }
        let (t, b) = (tv / tex.height, (tv + th) / tex.height);
        Face {
            points,
            uvs: [pos2(l, t), pos2(r, t), pos2(r, b), pos2(l, b)],
            front: rotate(normal, yaw)[2] > 0.0,
            shade,
        }
    })
    .collect()
}

fn push(mesh: &mut Mesh, f: &Face) {
    let start = mesh.vertices.len() as u32;
    for (pos, uv) in f.points.into_iter().zip(f.uvs) {
        mesh.vertices.push(Vertex { pos, uv, color: Color32::from_gray(f.shade) });
    }
    mesh.indices
        .extend([start, start + 1, start + 2, start, start + 2, start + 3]);
}
