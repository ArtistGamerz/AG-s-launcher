//! AG's Launcher interface.

use std::fs;
use std::sync::atomic::Ordering;
use std::thread;

use eframe::egui::{
    self, Align, Align2, Color32, FontId, Frame, Layout, Margin, RichText, Rounding, Sense,
    Stroke, Vec2,
};

use crate::background::{tint, THEMES};
use crate::config::{instance_game_dir, save_config, InstanceProfile};
use crate::mods::{
    has_iris, install_iris, install_modrinth, remember_icon, remembered_icon, search_modrinth, Kind,
};
use crate::skins::{fetch_msa_capes, save_offline_asset, set_msa_cape, upload_msa_skin};
use crate::icons::Source;
use crate::skin3d::check_texture;
use crate::{auth, open_folder, AgsApp, InstanceForm, Tab, UiEvent};

const ACCENT: Color32 = Color32::from_rgb(220, 38, 38);
const ACCENT_HOT: Color32 = Color32::from_rgb(248, 113, 113);
const MUTED: Color32 = Color32::from_rgb(148, 163, 184);
const GOOD: Color32 = Color32::from_rgb(52, 211, 153);
const BAD: Color32 = Color32::from_rgb(248, 113, 113);

pub fn configure_style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.window_rounding = Rounding::same(14.0);
    v.window_fill = Color32::from_rgb(28, 18, 20);
    v.selection.bg_fill = ACCENT;
    v.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
    ] {
        w.rounding = Rounding::same(8.0);
    }
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(52, 32, 36);
    v.widgets.inactive.bg_fill = Color32::from_rgb(52, 32, 36);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(76, 40, 45);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    ctx.set_visuals(v);

    let mut style = (*ctx.style()).clone();
    style.spacing.button_padding = Vec2::new(12.0, 7.0);
    style.spacing.item_spacing = Vec2::new(10.0, 8.0);
    ctx.set_style(style);
}

fn panel() -> Frame {
    Frame::none()
        .fill(Color32::from_rgba_unmultiplied(16, 9, 12, 208))
        .stroke(Stroke::new(1.0_f32, Color32::from_white_alpha(18)))
        .rounding(Rounding::same(14.0))
        .inner_margin(Margin::same(18.0))
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(20.0).strong().color(Color32::WHITE));
}

fn muted(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).size(12.0).color(MUTED));
}

fn accent_button(text: &str, size: Vec2) -> egui::Button<'static> {
    egui::Button::new(
        RichText::new(text.to_string())
            .size((size.y * 0.38).max(13.0))
            .strong()
            .color(Color32::WHITE),
    )
    .fill(ACCENT)
    .stroke(Stroke::new(1.0_f32, ACCENT_HOT))
    .rounding(Rounding::same(10.0))
    .min_size(size)
}

fn logo(ui: &mut egui::Ui, texture: &egui::TextureHandle) {
    ui.add(egui::Image::new((texture.id(), Vec2::splat(40.0))));
}

fn mod_card() -> Frame {
    Frame::none()
        .fill(Color32::from_rgb(38, 23, 26))
        .rounding(Rounding::same(12.0))
        .inner_margin(Margin::same(10.0))
}

fn short_number(n: u64) -> String {
    match n {
        1_000_000.. => format!("{:.1}M", n as f64 / 1e6),
        1_000.. => format!("{:.1}K", n as f64 / 1e3),
        _ => n.to_string(),
    }
}

fn loader_name(inst: &InstanceProfile) -> &'static str {
    if inst.use_fabric {
        "Fabric"
    } else {
        "Vanilla"
    }
}

impl eframe::App for AgsApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump_events();

        let time = ctx.input(|i| i.time);
        let dt = self.last_time.map_or(0.016, |prev| (time - prev) as f32);
        self.last_time = Some(time);
        // ~30 fps, and far less while a game is running.
        let wait = if self.running.is_empty() { 33 } else { 250 };
        ctx.request_repaint_after(std::time::Duration::from_millis(wait));

        // Stay on the loading screen until the version list has arrived, but
        // never for long: without internet the launcher must still open.
        if self.loading {
            let shown = self.opened.elapsed().as_secs_f32();
            let settled = self.manifest.is_some() || self.error_banner.is_some();
            self.loading = shown < 1.5 || (!settled && shown < 8.0);
        }

        egui::CentralPanel::default()
            .frame(Frame::none())
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                self.bg.theme.clone_from(&self.cfg.bg_color);
                self.bg.paint_with_mode(
                    ctx,
                    ui.painter(),
                    rect,
                    time,
                    dt,
                    &self.cfg.bg_mode,
                    &self.cfg.bg_path,
                    self.cfg.bg_dim,
                );
                if self.loading {
                    self.loading_screen(ui, rect);
                    return;
                }
                if !self.cfg.setup_done {
                    self.welcome_screen(ui, rect);
                    return;
                }
                let builder = egui::UiBuilder::new().max_rect(rect.shrink(16.0));
                ui.allocate_new_ui(builder, |ui| {
                    self.top_bar(ui);
                    ui.add_space(6.0);
                    self.error_bar(ui);
                    match self.tab {
                        Tab::Play => self.home_page(ui),
                        Tab::Instances => self.instances_page(ui),
                        Tab::Mods => self.mods_page(ui),
                        Tab::Skins => self.skins_page(ui),
                        Tab::Console => self.console_page(ui),
                        Tab::Settings => self.settings_page(ui),
                    }
                });
            });

        self.instance_window(ctx);
        self.delete_window(ctx);
    }
}

impl AgsApp {
    fn account_name(&self) -> String {
        if self.cfg.mode != "premium" {
            self.cfg.username.clone()
        } else if self.cfg.ms_name.is_empty() {
            "Not signed in".to_string()
        } else {
            self.cfg.ms_name.clone()
        }
    }

    fn loading_screen(&self, ui: &mut egui::Ui, rect: egui::Rect) {
        let shown = self.opened.elapsed().as_secs_f32();
        let painter = ui.painter();
        let center = rect.center();

        let logo = egui::Rect::from_center_size(center - Vec2::new(0.0, 60.0), Vec2::splat(200.0));
        let whole = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        painter.image(self.logo.id(), logo, whole, Color32::WHITE);

        // Fills quickly, then slows down while still waiting.
        let filled = 1.0 - (-shown * 1.6).exp();
        let track = egui::Rect::from_center_size(center + Vec2::new(0.0, 70.0), Vec2::new(300.0, 6.0));
        painter.rect_filled(track, Rounding::same(3.0), Color32::from_white_alpha(30));
        let mut bar = track;
        bar.set_width(track.width() * filled);
        painter.rect_filled(bar, Rounding::same(3.0), ACCENT_HOT);
        painter.text(
            center + Vec2::new(0.0, 94.0),
            Align2::CENTER_CENTER,
            "Loading...",
            FontId::proportional(13.0),
            MUTED,
        );
    }

    fn welcome_screen(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        let area = egui::Rect::from_center_size(rect.center(), Vec2::new(420.0, 440.0));
        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(area), |ui| {
            self.error_bar(ui);
            panel().inner_margin(Margin::same(24.0)).show(ui, |ui| {
                ui.set_width(372.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("Welcome to AG's Launcher").size(24.0).strong().color(Color32::WHITE));
                    muted(ui, "Let's set up your player.");
                });
                ui.add_space(14.0);

                muted(ui, "MINECRAFT USERNAME (required)");
                ui.add(
                    egui::TextEdit::singleline(&mut self.cfg.username)
                        .hint_text("Enter your player name")
                        .char_limit(16)
                        .desired_width(f32::INFINITY)
                        .font(FontId::proportional(20.0))
                        .margin(Margin::symmetric(12.0, 10.0)),
                );
                let name = &self.cfg.username;
                let valid = name.len() >= 3
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                muted(ui, "3 to 16 letters, numbers or _");

                ui.add_space(12.0);
                muted(ui, "SKIN (optional)");
                let skin = self.cfg.offline_skin_path.clone();
                ui.horizontal(|ui| {
                    if !skin.is_empty() {
                        self.skin_view.head(ui, 40.0);
                    }
                    if ui.button("Choose skin (.png)").clicked() {
                        if let Some(p) = rfd::FileDialog::new().add_filter("PNG", &["png"]).pick_file() {
                            match check_texture(&p).and_then(|()| save_offline_asset(&p, "skin")) {
                                Ok(saved) => {
                                    self.cfg.offline_skin_path = saved.to_string_lossy().to_string();
                                }
                                Err(e) => self.error_banner = Some(e),
                            }
                        }
                    }
                });
                muted(ui, "You can change both later in Profile.");

                ui.add_space(18.0);
                ui.vertical_centered(|ui| {
                    let go = accent_button("Continue", Vec2::new(ui.available_width(), 44.0));
                    let clicked = ui.add_enabled(valid, go).clicked();
                    if valid && (clicked || ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                        self.cfg.setup_done = true;
                        self.error_banner = None;
                        if let Err(e) = save_config(&self.cfg) {
                            self.error_banner = Some(e);
                        }
                    }
                });
            });
        });
    }

    fn no_instance_page(&mut self, ui: &mut egui::Ui, hint: &str) {
        panel().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(ui.available_height() - 4.0);
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() / 2.0 - 80.0).max(0.0));
                heading(ui, "No instances yet");
                muted(ui, hint);
                ui.add_space(14.0);
                if ui.add(accent_button("+ New instance", Vec2::new(220.0, 46.0))).clicked() {
                    self.open_form(None);
                }
            });
        });
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        panel().inner_margin(Margin::symmetric(14.0, 8.0)).show(ui, |ui| {
            ui.horizontal(|ui| {
                logo(ui, &self.logo);
                ui.label(RichText::new("Launcher").size(16.0).strong().color(Color32::WHITE));
                ui.add_space(10.0);
                for (tab, label) in [
                    (Tab::Play, "Home"),
                    (Tab::Instances, "Instances"),
                    (Tab::Mods, "Explore"),
                    (Tab::Skins, "Profile"),
                    (Tab::Console, "Console"),
                    (Tab::Settings, "Settings"),
                ] {
                    let on = self.tab == tab;
                    let text = RichText::new(label)
                        .size(13.0)
                        .strong()
                        .color(if on { Color32::WHITE } else { MUTED });
                    let fill = if on { ACCENT } else { Color32::TRANSPARENT };
                    if ui.add(egui::Button::new(text).fill(fill)).clicked() {
                        self.tab = tab;
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(self.account_name()).on_hover_text("Account").clicked() {
                        self.tab = Tab::Skins;
                    }
                });
            });
        });
    }

    fn error_bar(&mut self, ui: &mut egui::Ui) {
        let Some(err) = self.error_banner.clone() else { return };
        panel()
            .fill(Color32::from_rgba_unmultiplied(110, 25, 25, 235))
            .inner_margin(Margin::symmetric(14.0, 8.0))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.small_button("Dismiss").clicked() {
                        self.error_banner = None;
                    }
                    // One line, so a long web address cannot stretch the window.
                    ui.add(egui::Label::new(RichText::new(&err).color(Color32::WHITE)).truncate())
                        .on_hover_text(&err);
                });
            });
        ui.add_space(6.0);
    }

    /// Play button that reflects what this instance is doing.
    fn play_button(&mut self, ui: &mut egui::Ui, id: &str, size: Vec2) {
        let (text, enabled) = if self.running.contains(id) {
            ("RUNNING", false)
        } else if self.preparing.as_deref() == Some(id) {
            ("STARTING...", false)
        } else {
            ("PLAY", self.preparing.is_none() && self.manifest.is_some())
        };
        if ui.add_enabled(enabled, accent_button(text, size)).clicked() {
            self.start_launch(id.to_string());
        }
    }

    fn open_form(&mut self, edit: Option<&InstanceProfile>) {
        let latest = self
            .manifest
            .as_ref()
            .map(|m| m.latest.release.clone())
            .unwrap_or_default();
        self.form = Some(match edit {
            Some(i) => InstanceForm {
                editing: Some(i.id.clone()),
                name: i.name.clone(),
                version: i.version.clone(),
                fabric: i.use_fabric,
                ram: i.ram,
                fps_mods: i.install_fps_mods,
            },
            None => InstanceForm {
                editing: None,
                name: String::new(),
                version: latest,
                fabric: true,
                ram: self.cfg.ram.max(2048),
                fps_mods: true,
            },
        });
    }

    fn home_page(&mut self, ui: &mut egui::Ui) {
        let Some(inst) = self.active_instance() else {
            self.no_instance_page(ui, "Create an instance to start playing.");
            return;
        };
        let instances = self.cfg.instances.clone();
        let hero_height = (ui.available_height() - 150.0).max(230.0);

        // No box here, so the artwork stays visible behind the Play button.
        Frame::none().inner_margin(Margin::same(18.0)).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(hero_height - 36.0);
            ui.vertical_centered(|ui| {
                // Sits below the moon in the artwork.
                ui.add_space((hero_height - 270.0).max(0.0) * 0.85);
                ui.label(RichText::new("AG's LAUNCHER").size(13.0).strong().color(ACCENT_HOT));
                ui.label(RichText::new(&inst.name).size(34.0).strong().color(Color32::WHITE));
                // Brighter than usual, because it sits directly on the artwork.
                let details = format!(
                    "Minecraft {}  |  {}  |  {} MB RAM",
                    inst.version,
                    loader_name(&inst),
                    inst.ram
                );
                ui.label(RichText::new(details).size(13.0).color(Color32::from_gray(225)));
                ui.add_space(18.0);
                self.play_button(ui, &inst.id, Vec2::new(280.0, 58.0));
                ui.add_space(6.0);
                if ui.button("Edit version and settings").clicked() {
                    self.open_form(Some(&inst));
                }
                ui.add_space(10.0);
                if self.preparing.is_some() {
                    let frac = self.progress_done as f32 / self.progress_total.max(1) as f32;
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_width(420.0)
                            .fill(ACCENT)
                            .text(&self.status_text),
                    );
                } else {
                    ui.label(RichText::new(&self.status_text).size(12.0).color(Color32::from_gray(225)));
                }
            });
        });

        ui.add_space(6.0);
        egui::ScrollArea::horizontal().show(ui, |ui| {
            ui.horizontal(|ui| {
                for i in &instances {
                    let on = i.id == inst.id;
                    let mut play_top = f32::INFINITY;
                    let card = panel()
                        .inner_margin(Margin::same(12.0))
                        .stroke(Stroke::new(
                            if on { 2.0_f32 } else { 1.0_f32 },
                            if on { ACCENT } else { Color32::from_white_alpha(18) },
                        ))
                        .show(ui, |ui| {
                            ui.set_width(170.0);
                            ui.vertical(|ui| {
                                let title = RichText::new(&i.name).strong().color(Color32::WHITE);
                                ui.add(egui::Label::new(title).truncate().selectable(false));
                                let info = RichText::new(format!("{} {}", loader_name(i), i.version));
                                ui.add(egui::Label::new(info.color(MUTED)).selectable(false));
                                play_top = ui.cursor().top();
                                self.play_button(ui, &i.id, Vec2::new(170.0, 30.0));
                            });
                        });
                    // Everything above the Play button selects the instance.
                    let mut area = card.response.rect;
                    area.max.y = area.max.y.min(play_top);
                    if ui.rect_contains_pointer(area) {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        if ui.input(|input| input.pointer.primary_clicked()) {
                            self.select_instance(i.id.clone());
                        }
                    }
                }
                if ui
                    .add(egui::Button::new("+ New instance").min_size(Vec2::new(150.0, 92.0)))
                    .clicked()
                {
                    self.open_form(None);
                }
            });
        });
    }

    fn instances_page(&mut self, ui: &mut egui::Ui) {
        let instances = self.cfg.instances.clone();
        panel().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(ui.available_height() - 4.0);
            ui.horizontal(|ui| {
                heading(ui, "Instances");
                muted(ui, "Each one has its own version, mods, worlds and settings.");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(accent_button("+ New instance", Vec2::new(150.0, 34.0))).clicked() {
                        self.open_form(None);
                    }
                });
            });
            ui.add_space(8.0);
            egui::ScrollArea::vertical().show(ui, |ui| {
                for i in &instances {
                    let selected = i.id == self.cfg.active_instance;
                    let idle = !self.running.contains(&i.id)
                        && self.preparing.as_ref() != Some(&i.id);
                    panel()
                        .fill(Color32::from_rgb(38, 23, 26))
                        .inner_margin(Margin::same(12.0))
                        .stroke(Stroke::new(
                            1.0_f32,
                            if selected { ACCENT } else { Color32::from_white_alpha(14) },
                        ))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(RichText::new(&i.name).size(15.0).strong().color(Color32::WHITE));
                                    muted(ui, format!("Minecraft {}  |  {}  |  {} MB", i.version, loader_name(i), i.ram));
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    self.play_button(ui, &i.id, Vec2::new(110.0, 34.0));
                                    if ui.add_enabled(idle, egui::Button::new("Delete")).clicked()
                                    {
                                        self.confirm_delete = Some(i.id.clone());
                                    }
                                    if ui.add_enabled(idle, egui::Button::new("Edit")).clicked() {
                                        self.open_form(Some(i));
                                    }
                                    if ui.button("Folder").clicked() {
                                        let dir = instance_game_dir(&i.id);
                                        let _ = fs::create_dir_all(&dir);
                                        open_folder(&dir);
                                    }
                                    if !selected && ui.button("Select").clicked() {
                                        self.select_instance(i.id.clone());
                                    }
                                });
                            });
                        });
                }
            });
        });
    }

    fn instance_window(&mut self, ctx: &egui::Context) {
        if self.form.is_none() {
            return;
        }
        let versions = self.filtered_versions();
        let mut snapshots = self.cfg.snapshots;
        let (mut save, mut close) = (false, false);
        let Some(form) = self.form.as_mut() else { return };
        let title = if form.editing.is_some() { "Edit instance" } else { "New instance" };

        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(340.0);
                muted(ui, "Name");
                ui.add(
                    egui::TextEdit::singleline(&mut form.name)
                        .hint_text("e.g. PvP 1.8.9")
                        .desired_width(f32::INFINITY),
                );
                muted(ui, "Minecraft version");
                egui::ComboBox::from_id_salt("form_version")
                    .width(340.0)
                    .selected_text(&form.version)
                    .show_ui(ui, |ui| {
                        for v in &versions {
                            ui.selectable_value(&mut form.version, v.clone(), v);
                        }
                    });
                ui.checkbox(&mut snapshots, "Show snapshots");
                // Fabric starts at Minecraft 1.14.
                let too_old = form
                    .version
                    .strip_prefix("1.")
                    .and_then(|v| v.split(['.', '-']).next()?.parse::<u32>().ok())
                    .is_some_and(|minor| minor < 14);
                if too_old {
                    form.fabric = false;
                }
                ui.horizontal(|ui| {
                    ui.radio_value(&mut form.fabric, false, "Vanilla");
                    ui.add_enabled_ui(!too_old, |ui| {
                        ui.radio_value(&mut form.fabric, true, "Fabric (for mods)");
                    });
                });
                if form.fabric {
                    ui.checkbox(&mut form.fps_mods, "Install FPS boost mods");
                }
                muted(ui, "Memory");
                ui.add(egui::Slider::new(&mut form.ram, 1024..=16384).step_by(512.0).suffix(" MB"));
                if form.editing.is_some() {
                    muted(ui, "If you change the version, remove mods made for the old one.");
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let ready = !form.version.is_empty();
                    if ui.add_enabled(ready, accent_button("Save", Vec2::new(120.0, 34.0))).clicked() {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });

        if snapshots != self.cfg.snapshots {
            self.cfg.snapshots = snapshots;
            let _ = save_config(&self.cfg);
        }
        if save {
            self.save_form();
        } else if close {
            self.form = None;
        }
    }

    fn delete_window(&mut self, ctx: &egui::Context) {
        let Some(id) = self.confirm_delete.clone() else { return };
        let name = self
            .cfg
            .instances
            .iter()
            .find(|i| i.id == id)
            .map(|i| i.name.clone())
            .unwrap_or_default();
        egui::Window::new("Delete instance?")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(format!("Remove \"{name}\" from the list? Its worlds and files stay on disk."));
                ui.horizontal(|ui| {
                    if ui.button("Delete").clicked() {
                        self.cfg.instances.retain(|i| i.id != id);
                        self.confirm_delete = None;
                        if self.cfg.active_instance == id {
                            let next = self.cfg.instances.first().map(|i| i.id.clone());
                            self.select_instance(next.unwrap_or_default());
                        } else {
                            let _ = save_config(&self.cfg);
                        }
                    }
                    if ui.button("Cancel").clicked() {
                        self.confirm_delete = None;
                    }
                });
            });
    }

    fn mods_page(&mut self, ui: &mut egui::Ui) {
        let Some(inst) = self.active_instance() else {
            self.no_instance_page(ui, "Create an instance first, then add mods, packs and shaders to it.");
            return;
        };
        let mc_ver = inst.version.clone();
        let kind = self.explore;
        let mods_dir = self.active_game_dir().join(kind.folder());

        panel().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(ui.available_height() - 4.0);
            ui.horizontal(|ui| {
                heading(ui, "Explore");
                muted(ui, format!("for {} ({})", inst.name, mc_ver));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Open folder").clicked() {
                        let _ = fs::create_dir_all(&mods_dir);
                        open_folder(&mods_dir);
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!self.mod_busy, |ui| {
                    for k in [Kind::Mod, Kind::ResourcePack, Kind::Shader] {
                        if ui.selectable_value(&mut self.explore, k, RichText::new(k.label()).size(15.0)).changed() {
                            self.mod_query.clear();
                            self.mod_results.clear();
                            self.refresh_installed_mods();
                        }
                    }
                });
            });
            match kind {
                Kind::Mod if !inst.use_fabric => {
                    ui.colored_label(ACCENT_HOT, "This instance is Vanilla. Switch it to Fabric to use mods.");
                }
                Kind::Shader if !inst.use_fabric => {
                    ui.colored_label(ACCENT_HOT, "Shaders need a Fabric instance.");
                }
                Kind::Shader => muted(ui, "Iris is added for you. In game: Options > Video Settings > Shader Packs."),
                Kind::ResourcePack => muted(ui, "In game, turn a pack on in Options > Resource Packs."),
                Kind::Mod => {}
            }
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.mod_query).hint_text("Search (empty = popular)"));
                if ui.add_enabled(!self.mod_busy, egui::Button::new("Search")).clicked() {
                    self.mod_busy = true;
                    let q = self.mod_query.clone();
                    let ver = mc_ver.clone();
                    let tx = self.tx.clone();
                    thread::spawn(move || {
                        let res = search_modrinth(&q, &ver, kind);
                        let _ = tx.send(res.map_or_else(UiEvent::Error, UiEvent::ModsSearched));
                    });
                }
            });

            ui.horizontal(|ui| {
                let installed = format!("Installed ({})", self.installed_mods.len());
                ui.selectable_value(&mut self.show_installed, false, "Browse");
                ui.selectable_value(&mut self.show_installed, true, installed);
                if self.mod_busy {
                    ui.spinner();
                }
            });
            ui.add_space(4.0);
            if self.show_installed {
                self.installed_list(ui, &mods_dir);
            } else {
                let can_install = kind != Kind::Shader || inst.use_fabric;
                self.result_list(ui, &mc_ver, &mods_dir, can_install);
            }
        });
    }

    fn result_list(&mut self, ui: &mut egui::Ui, mc_ver: &str, mods_dir: &std::path::Path, can_install: bool) {
        let kind = self.explore;
        let game_mods = self.active_game_dir().join("mods");
        egui::ScrollArea::vertical()
            .id_salt("results")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.mod_results.is_empty() {
                    muted(ui, "Press Search to browse.");
                }
                for m in self.mod_results.clone() {
                    mod_card().show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let url = m.icon_url.clone().unwrap_or_default();
                            self.icons.show(ui, Source::Web(url), &m.title);
                            ui.vertical(|ui| {
                                ui.set_width((ui.available_width() - 110.0).max(100.0));
                                ui.label(RichText::new(&m.title).size(15.0).strong().color(Color32::WHITE));
                                ui.add(egui::Label::new(RichText::new(&m.description).size(12.0).color(MUTED)).truncate());
                                muted(ui, format!("{} downloads", short_number(m.downloads)));
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let btn = accent_button("Install", Vec2::new(90.0, 32.0));
                                if ui.add_enabled(!self.mod_busy && can_install, btn).clicked() {
                                    self.mod_busy = true;
                                    let id = m.id.clone();
                                    let ver = mc_ver.to_string();
                                    let dir = mods_dir.to_path_buf();
                                    let tx = self.tx.clone();
                                    let icon = m.icon_url.clone();
                                    let game_mods = game_mods.clone();
                                    thread::spawn(move || {
                                        let res = (|| {
                                            if kind == Kind::Shader && !has_iris(&game_mods) {
                                                install_iris(&ver, &game_mods)?;
                                            }
                                            let name = install_modrinth(&id, &ver, &dir, kind)?;
                                            if let (Kind::Shader, Some(url)) = (kind, icon) {
                                                remember_icon(&dir, &name, &url);
                                            }
                                            Ok(name)
                                        })();
                                        let _ = tx.send(res.map_or_else(UiEvent::Error, UiEvent::ModInstalled));
                                    });
                                }
                            });
                        });
                    });
                }
            });
    }

    fn installed_list(&mut self, ui: &mut egui::Ui, mods_dir: &std::path::Path) {
        let mut remove = None;
        egui::ScrollArea::vertical()
            .id_salt("installed")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.installed_mods.is_empty() {
                    muted(ui, "Nothing installed in this instance yet.");
                }
                for f in &self.installed_mods {
                    mod_card().show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let source = match remembered_icon(mods_dir, f) {
                                Some(url) => Source::Web(url),
                                None => Source::Jar(mods_dir.join(f)),
                            };
                            self.icons.show(ui, source, f);
                            ui.label(RichText::new(f.trim_end_matches(".jar").trim_end_matches(".zip")).color(Color32::WHITE));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.button("Remove").clicked() {
                                    remove = Some(f.clone());
                                }
                            });
                        });
                    });
                }
            });
        if let Some(f) = remove {
            let _ = fs::remove_file(mods_dir.join(f));
            self.refresh_installed_mods();
        }
    }

    fn skins_page(&mut self, ui: &mut egui::Ui) {
        let height = ui.available_height() - 4.0;
        ui.columns(2, |cols| {
            panel().show(&mut cols[0], |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height(height - 36.0);
                egui::ScrollArea::vertical()
                    .id_salt("account")
                    .max_height(height - 36.0)
                    .show(ui, |ui| self.account_panel(ui));
            });
            panel().show(&mut cols[1], |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height(height - 36.0);
                heading(ui, "Your skin");
                muted(ui, "Drag to rotate");
                let premium = self.cfg.mode == "premium";
                let (skin, cape) = if premium {
                    let last = crate::config::skins_dir().join("offline_msa.png");
                    (last.to_string_lossy().to_string(), String::new())
                } else {
                    (self.cfg.offline_skin_path.clone(), self.cfg.offline_cape_path.clone())
                };
                let size = Vec2::new(ui.available_width(), (height - 190.0).max(180.0));
                let slim = self.cfg.skin_variant == "slim";
                self.skin_view.show(ui, &skin, &cape, slim, size);
                muted(
                    ui,
                    if premium {
                        "Shows the last skin you uploaded from this launcher."
                    } else {
                        "Preview only: offline skins do not show in game yet."
                    },
                );
            });
        });
    }

    fn account_panel(&mut self, ui: &mut egui::Ui) {
        let name = self.account_name();
        ui.horizontal(|ui| {
            self.skin_view.head(ui, 56.0);
            ui.vertical(|ui| {
                heading(ui, &name);
                muted(ui, if self.cfg.mode == "premium" { "Microsoft account" } else { "Offline player" });
            });
        });
        ui.add_space(10.0);

        let before = self.cfg.mode.clone();
        ui.columns(2, |cols| {
            for (col, mode, label) in [(0, "offline", "Offline"), (1, "premium", "Microsoft")] {
                let on = self.cfg.mode == mode;
                let button = egui::Button::new(RichText::new(label).strong().color(Color32::WHITE))
                    .min_size(Vec2::new(cols[col].available_width(), 38.0));
                let button = if on { button.fill(ACCENT) } else { button };
                if cols[col].add(button).clicked() {
                    self.cfg.mode = mode.to_string();
                }
            }
        });
        if before != self.cfg.mode {
            let _ = save_config(&self.cfg);
        }
        ui.add_space(10.0);

        if self.cfg.mode != "premium" {
            muted(ui, "USERNAME");
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.cfg.username)
                    .hint_text("Enter your player name")
                    .char_limit(16)
                    .font(FontId::proportional(20.0))
                    .margin(Margin::symmetric(12.0, 10.0))
                    .desired_width(f32::INFINITY),
            );
            let name = &self.cfg.username;
            let valid = name.len() >= 3
                && name.len() <= 16
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            ui.horizontal(|ui| {
                if valid {
                    ui.colored_label(GOOD, "Looks good");
                } else {
                    ui.colored_label(BAD, "3-16 letters, numbers or _");
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    muted(ui, format!("{}/16", name.chars().count()));
                });
            });
            let save = ui.add_enabled(valid, accent_button("Save name", Vec2::new(ui.available_width(), 38.0)));
            if save.clicked() || (valid && field.lost_focus()) {
                let _ = save_config(&self.cfg);
                self.skin_status = "Name saved.".to_string();
            }
        } else {
            muted(ui, "AZURE APP CLIENT ID");
            ui.add(egui::TextEdit::singleline(&mut self.cfg.client_id).desired_width(f32::INFINITY));
            ui.horizontal(|ui| {
                let btn = accent_button("Sign in with Microsoft", Vec2::new(210.0, 36.0));
                if ui.add_enabled(!self.signing_in, btn).clicked() {
                    self.start_signin();
                }
                if self.signing_in && ui.button("Cancel").clicked() {
                    self.cancel_signin.store(true, Ordering::Relaxed);
                }
            });
            if let Some((uri, code)) = &self.device_code_info {
                ui.label(RichText::new(format!("Enter code {code} at {uri}")).strong().color(ACCENT_HOT));
            }
        }

        ui.add_space(8.0);
        ui.separator();
        muted(ui, "SKIN MODEL");
        ui.horizontal(|ui| {
            let before = self.cfg.skin_variant.clone();
            ui.radio_value(&mut self.cfg.skin_variant, "classic".to_string(), "Classic (Steve)");
            ui.radio_value(&mut self.cfg.skin_variant, "slim".to_string(), "Slim (Alex)");
            if before != self.cfg.skin_variant {
                let _ = save_config(&self.cfg);
            }
        });
        if self.cfg.mode == "premium" {
            self.premium_skins(ui);
        } else {
            self.offline_skins(ui);
        }
        if !self.skin_status.is_empty() {
            ui.colored_label(GOOD, &self.skin_status);
        }
    }

    /// Runs an account action on a background thread with a fresh token.
    fn with_minecraft_token<F>(&self, action: F)
    where
        F: FnOnce(&str) -> Result<UiEvent, String> + Send + 'static,
    {
        let cid = self.cfg.client_id.clone();
        let rt = self.cfg.ms_refresh.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let res = (|| {
                let tok = auth::ms_refresh(cid.trim(), rt.trim())?;
                if !tok.refresh_token.is_empty() {
                    let _ = tx.send(UiEvent::TokenRefreshed(tok.refresh_token.clone()));
                }
                let mc = auth::minecraft_login(&tok.access_token)?;
                action(&mc.token)
            })();
            let _ = tx.send(res.unwrap_or_else(UiEvent::Error));
        });
    }

    fn premium_skins(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Upload skin (.png)").clicked() {
                if let Some(p) = rfd::FileDialog::new().add_filter("PNG", &["png"]).pick_file() {
                    if let Err(e) = check_texture(&p) {
                        self.error_banner = Some(e);
                        return;
                    }
                    let variant = self.cfg.skin_variant.clone();
                    self.with_minecraft_token(move |t| {
                        upload_msa_skin(t, &p, &variant)?;
                        save_offline_asset(&p, "msa")?;
                        Ok(UiEvent::SkinUpdated("Skin uploaded!".to_string()))
                    });
                }
            }
            if ui.button("Load my capes").clicked() {
                self.with_minecraft_token(|t| fetch_msa_capes(t).map(UiEvent::CapesLoaded));
            }
        });
        for c in self.msa_capes.clone() {
            ui.horizontal(|ui| {
                if ui.small_button("Equip").clicked() {
                    let id = c.id.clone();
                    self.with_minecraft_token(move |t| {
                        set_msa_cape(t, Some(&id))?;
                        Ok(UiEvent::SkinUpdated("Cape equipped!".to_string()))
                    });
                }
                ui.label(format!("{} ({})", c.alias, c.state));
            });
        }
    }

    fn offline_skins(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for (kind, label) in [("skin", "Choose skin (.png)"), ("cape", "Choose cape (.png)")] {
                if ui.button(label).clicked() {
                    if let Some(p) = rfd::FileDialog::new().add_filter("PNG", &["png"]).pick_file() {
                        match check_texture(&p).and_then(|()| save_offline_asset(&p, kind)) {
                            Ok(saved) => {
                                let saved = saved.to_string_lossy().to_string();
                                if kind == "skin" {
                                    self.cfg.offline_skin_path = saved;
                                } else {
                                    self.cfg.offline_cape_path = saved;
                                }
                                let _ = save_config(&self.cfg);
                                self.skin_status = format!("Saved {kind}.");
                            }
                            Err(e) => self.error_banner = Some(e),
                        }
                    }
                }
            }
        });
    }

    fn console_page(&mut self, ui: &mut egui::Ui) {
        panel().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(ui.available_height() - 4.0);
            ui.horizontal(|ui| {
                heading(ui, "Console");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Clear").clicked() {
                        self.logs.clear();
                    }
                    if ui.button("Copy all").clicked() {
                        let all = self.logs.join("\n");
                        ui.output_mut(|o| o.copied_text = all);
                    }
                });
            });
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in &self.logs {
                        let color = if line.contains("ERROR") { BAD } else { MUTED };
                        ui.label(RichText::new(line).monospace().size(11.5).color(color));
                    }
                });
        });
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        panel().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(ui.available_height() - 4.0);
            egui::ScrollArea::vertical().show(ui, |ui| {
                let mut changed = false;
                heading(ui, "Java");
                changed |= ui
                    .checkbox(&mut self.cfg.auto_java, "Download the right Java automatically")
                    .changed();
                muted(ui, "Preferred java.exe (optional, used only when it suits the version)");
                ui.horizontal(|ui| {
                    changed |= ui.text_edit_singleline(&mut self.cfg.java).changed();
                    if ui.button("Browse...").clicked() {
                        if let Some(p) = rfd::FileDialog::new().pick_file() {
                            self.cfg.java = p.to_string_lossy().to_string();
                            changed = true;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Install:");
                    for ver in [25u32, 21, 17, 8] {
                        let btn = egui::Button::new(format!("Java {ver}"));
                        if ui.add_enabled(self.preparing.is_none(), btn).clicked() {
                            self.start_download_jdk(ver);
                        }
                    }
                    if ui.button("Rescan").clicked() {
                        self.spawn_java_scan();
                    }
                });
                muted(ui, format!("{} Java install(s) found", self.java_installs.len()));

                ui.separator();
                heading(ui, "While playing");
                changed |= ui
                    .checkbox(&mut self.cfg.hide_on_play, "Hide the launcher while Minecraft is running")
                    .changed();
                muted(ui, "It comes back when you close the game. Your Discord status stays on.");

                ui.separator();
                heading(ui, "Discord");
                if ui
                    .checkbox(&mut self.cfg.discord_status, "Show AG's Launcher on my Discord status")
                    .changed()
                {
                    let _ = self.discord.send(crate::discord::Msg::Enabled(self.cfg.discord_status));
                    changed = true;
                }

                ui.separator();
                heading(ui, "Background");
                ui.horizontal(|ui| {
                    for (mode, label) in [("animated", "Animated"), ("image", "Image / GIF"), ("video", "Video")] {
                        changed |= ui
                            .radio_value(&mut self.cfg.bg_mode, mode.to_string(), label)
                            .changed();
                    }
                });
                if self.cfg.bg_mode == "animated" {
                    ui.horizontal(|ui| {
                        ui.label("Colour");
                        for (name, ..) in THEMES {
                            let (rect, spot) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
                            let spot = spot.on_hover_text(name);
                            ui.painter().circle_filled(rect.center(), 11.0, tint(name, 220, 38, 38));
                            if self.cfg.bg_color == name {
                                ui.painter().circle_stroke(rect.center(), 14.0, Stroke::new(2.0_f32, Color32::WHITE));
                            }
                            if spot.clicked() {
                                self.cfg.bg_color = name.to_string();
                                changed = true;
                            }
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        changed |= ui.text_edit_singleline(&mut self.cfg.bg_path).changed();
                        if ui.button("Browse...").clicked() {
                            if let Some(p) = rfd::FileDialog::new()
                                .add_filter("Media", &["png", "jpg", "jpeg", "webp", "gif", "mp4", "webm", "mov", "mkv"])
                                .pick_file()
                            {
                                self.cfg.bg_path = p.to_string_lossy().to_string();
                                changed = true;
                            }
                        }
                    });
                    changed |= ui
                        .add(egui::Slider::new(&mut self.cfg.bg_dim, 0.0..=0.85).text("Dim"))
                        .changed();
                    if let Some(err) = &self.bg.last_error {
                        ui.colored_label(BAD, err);
                    }
                }
                if changed {
                    let _ = save_config(&self.cfg);
                }
            });
        });
    }
}
