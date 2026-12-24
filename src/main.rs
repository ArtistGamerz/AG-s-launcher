#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod auth;
mod background;
mod config;
mod fabric;
mod java;
mod launcher;
mod mods;
mod skins;

use std::fs;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;

use eframe::egui::{self, Color32, Frame, Margin, RichText, Rounding, Stroke, Vec2};

use auth::{
    minecraft_login, ms_poll_device_login, ms_refresh, ms_start_device_login, offline_profile,
    AuthProfile,
};
use background::ClientBackground;
use config::{
    instance_game_dir, load_config, save_config, InstanceProfile, LauncherConfig,
};
use java::{download_temurin_jre, find_java_installations, resolve_java_for_launch, JavaInstall};
use launcher::{
    build_launch_args, fetch_manifest, install_version, resolve_version_json, VersionManifest,
};
use mods::{
    install_curseforge_mod, install_modrinth_mod, list_installed_mods, search_curseforge,
    search_modrinth, ModSearchResult,
};
use skins::{fetch_msa_capes, save_offline_asset, set_msa_cape, upload_msa_skin, CapeInfo};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Play,
    Instances,
    Mods,
    Skins,
    Accounts,
    Settings,
    Console,
}

enum UiEvent {
    Log(String),
    Progress(usize, usize),
    Status(String),
    ManifestLoaded(VersionManifest),
    JavaScanned(Vec<JavaInstall>),
    DeviceCode { uri: String, code: String },
    SignedIn(String),
    SignInFinished,
    LaunchFinished,
    ModsSearched(Vec<ModSearchResult>),
    ModInstalled(String),
    CapesLoaded(Vec<CapeInfo>),
    SkinUpdated(String),
    Error(String),
}

struct AgsApp {
    cfg: LauncherConfig,
    tab: Tab,
    bg: ClientBackground,
    manifest: Option<VersionManifest>,
    java_installs: Vec<JavaInstall>,
    logs: Vec<String>,
    status_text: String,
    progress_done: usize,
    progress_total: usize,
    busy: bool,
    signing_in: bool,
    device_code_info: Option<(String, String)>,
    error_banner: Option<String>,
    cancel_signin: Arc<AtomicBool>,
    tx: Sender<UiEvent>,
    rx: Receiver<UiEvent>,
    last_time: Option<f64>,
    // Instances
    new_instance_name: String,
    // Mods
    mod_query: String,
    mod_source: String,
    mod_results: Vec<ModSearchResult>,
    mod_busy: bool,
    installed_mods: Vec<String>,
    // Skins & Capes
    msa_capes: Vec<CapeInfo>,
    skin_status: String,
}

impl AgsApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_style(&cc.egui_ctx);
        let (tx, rx) = mpsc::channel();
        let cfg = load_config();
        let mods_dir = instance_game_dir(&cfg.active_instance).join("mods");
        let installed_mods = list_installed_mods(&mods_dir);

        let app = Self {
            cfg,
            tab: Tab::Play,
            bg: ClientBackground::new(),
            manifest: None,
            java_installs: Vec::new(),
            logs: vec!["AG's Launcher (v2.1) initialized.".to_string()],
            status_text: "Loading Minecraft version manifest...".to_string(),
            progress_done: 0,
            progress_total: 1,
            busy: false,
            signing_in: false,
            device_code_info: None,
            error_banner: None,
            cancel_signin: Arc::new(AtomicBool::new(false)),
            tx,
            rx,
            last_time: None,
            new_instance_name: String::new(),
            mod_query: "sodium".to_string(),
            mod_source: "Modrinth".to_string(),
            mod_results: Vec::new(),
            mod_busy: false,
            installed_mods,
            msa_capes: Vec::new(),
            skin_status: String::new(),
        };

        app.spawn_manifest_load();
        app.spawn_java_scan();
        app
    }

    fn active_instance_mut(&mut self) -> &mut InstanceProfile {
        let id = self.cfg.active_instance.clone();
        if let Some(pos) = self.cfg.instances.iter().position(|i| i.id == id) {
            &mut self.cfg.instances[pos]
        } else {
            &mut self.cfg.instances[0]
        }
    }

    fn active_game_dir(&self) -> std::path::PathBuf {
        instance_game_dir(&self.cfg.active_instance)
    }

    fn refresh_installed_mods(&mut self) {
        let dir = self.active_game_dir().join("mods");
        self.installed_mods = list_installed_mods(&dir);
    }

    fn spawn_manifest_load(&self) {
        let tx = self.tx.clone();
        thread::spawn(move || match fetch_manifest() {
            Ok(m) => {
                let _ = tx.send(UiEvent::Log("Version manifest loaded.".to_string()));
                let _ = tx.send(UiEvent::Status("Ready to launch".to_string()));
                let _ = tx.send(UiEvent::ManifestLoaded(m));
            }
            Err(e) => {
                let _ = tx.send(UiEvent::Log(format!("ERROR: {e}")));
                let _ = tx.send(UiEvent::Status("Offline / manifest error".to_string()));
                let _ = tx.send(UiEvent::Error(e));
            }
        });
    }

    fn spawn_java_scan(&self) {
        let tx = self.tx.clone();
        thread::spawn(move || {
            let installs = find_java_installations();
            let _ = tx.send(UiEvent::JavaScanned(installs));
        });
    }

    fn pump_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                UiEvent::Log(msg) => {
                    self.logs.push(msg);
                    if self.logs.len() > 2000 {
                        let drain = self.logs.len() - 2000;
                        self.logs.drain(0..drain);
                    }
                }
                UiEvent::Progress(done, total) => {
                    self.progress_done = done;
                    self.progress_total = total.max(1);
                }
                UiEvent::Status(s) => {
                    self.status_text = s;
                }
                UiEvent::ManifestLoaded(m) => {
                    if self.cfg.version.is_empty() {
                        self.cfg.version = m.latest.release.clone();
                    }
                    for inst in &mut self.cfg.instances {
                        if inst.version.is_empty() {
                            inst.version = m.latest.release.clone();
                        }
                    }
                    self.manifest = Some(m);
                }
                UiEvent::JavaScanned(list) => {
                    if self.cfg.java.is_empty() {
                        if let Some(best) = list.first() {
                            self.cfg.java = best.path.to_string_lossy().to_string();
                        }
                    }
                    self.java_installs = list;
                }
                UiEvent::DeviceCode { uri, code } => {
                    self.device_code_info = Some((uri, code));
                }
                UiEvent::SignedIn(name) => {
                    self.cfg.ms_name = name.clone();
                    let _ = save_config(&self.cfg);
                    self.device_code_info = None;
                    self.logs.push(format!("Signed in as {name}"));
                }
                UiEvent::SignInFinished => {
                    self.signing_in = false;
                }
                UiEvent::LaunchFinished => {
                    self.busy = false;
                    self.progress_done = 0;
                    self.progress_total = 1;
                    self.status_text = "Ready to launch".to_string();
                    self.spawn_java_scan();
                    self.refresh_installed_mods();
                }
                UiEvent::ModsSearched(list) => {
                    self.mod_results = list;
                    self.mod_busy = false;
                }
                UiEvent::ModInstalled(fname) => {
                    self.mod_busy = false;
                    self.logs.push(format!("Installed mod: {fname}"));
                    self.refresh_installed_mods();
                }
                UiEvent::CapesLoaded(capes) => {
                    self.msa_capes = capes;
                    self.skin_status = "Loaded Microsoft capes.".to_string();
                }
                UiEvent::SkinUpdated(msg) => {
                    self.skin_status = msg;
                }
                UiEvent::Error(e) => {
                    self.mod_busy = false;
                    self.error_banner = Some(e);
                }
            }
        }
    }

    fn filtered_versions(&self) -> Vec<String> {
        let Some(m) = &self.manifest else {
            return Vec::new();
        };
        m.versions
            .iter()
            .filter(|v| self.cfg.snapshots || v.kind == "release")
            .map(|v| v.id.clone())
            .collect()
    }

    fn start_signin(&mut self) {
        let cid = self.cfg.client_id.trim().to_string();
        if cid.is_empty() {
            self.error_banner = Some(
                "Azure Client ID is required for Microsoft login.".to_string(),
            );
            return;
        }
        let _ = save_config(&self.cfg);
        self.signing_in = true;
        self.error_banner = None;
        self.cancel_signin.store(false, Ordering::Relaxed);

        let tx = self.tx.clone();
        let cancel = Arc::clone(&self.cancel_signin);
        thread::spawn(move || {
            let res: Result<(), String> = (|| {
                let dc = ms_start_device_login(&cid)?;
                let _ = tx.send(UiEvent::Log(format!(
                    "Open {} and enter code: {}",
                    dc.verification_uri, dc.user_code
                )));
                let _ = tx.send(UiEvent::DeviceCode {
                    uri: dc.verification_uri.clone(),
                    code: dc.user_code.clone(),
                });
                open_url(&dc.verification_uri);
                let tok = ms_poll_device_login(&cid, &dc, &cancel)?;
                let prof = minecraft_login(&tok.access_token)?;
                let mut cfg = load_config();
                cfg.ms_refresh = tok.refresh_token;
                cfg.ms_name = prof.name.clone();
                let _ = save_config(&cfg);
                let _ = tx.send(UiEvent::SignedIn(prof.name));
                Ok(())
            })();

            if let Err(e) = res {
                let _ = tx.send(UiEvent::Log(format!("Sign-in failed: {e}")));
                let _ = tx.send(UiEvent::Error(format!("Sign-in failed: {e}")));
            }
            let _ = tx.send(UiEvent::SignInFinished);
        });
    }

    fn start_download_jdk(&mut self, major: u32) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error_banner = None;
        self.status_text = format!("Downloading Java {major} (Temurin)...");
        let tx = self.tx.clone();
        thread::spawn(move || {
            let log = |msg: &str| {
                let _ = tx.send(UiEvent::Log(msg.to_string()));
            };
            match download_temurin_jre(major, &log) {
                Ok(path) => {
                    let mut cfg = load_config();
                    cfg.java = path.to_string_lossy().to_string();
                    let _ = save_config(&cfg);
                    let _ = tx.send(UiEvent::Status(format!("Java {major} installed!")));
                }
                Err(e) => {
                    let _ = tx.send(UiEvent::Log(format!("JDK download error: {e}")));
                    let _ = tx.send(UiEvent::Error(e));
                }
            }
            let _ = tx.send(UiEvent::LaunchFinished);
        });
    }

    fn start_launch(&mut self) {
        if self.busy {
            return;
        }
        let Some(manifest) = self.manifest.clone() else {
            self.error_banner = Some("Version list is still loading. Please wait.".to_string());
            return;
        };

        let name = self.cfg.username.trim().to_string();
        if self.cfg.mode == "offline"
            && (name.len() < 3
                || name.len() > 16
                || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        {
            self.error_banner =
                Some("Offline username must be 3-16 letters, digits, or underscores.".to_string());
            return;
        }

        let inst = self.active_instance_mut().clone();
        let version = if inst.version.is_empty() {
            self.cfg.version.clone()
        } else {
            inst.version.clone()
        };
        if version.is_empty() {
            self.error_banner = Some("Please select a Minecraft version.".to_string());
            return;
        }

        let _ = save_config(&self.cfg);
        self.busy = true;
        self.error_banner = None;
        self.status_text = "Preparing launch...".to_string();

        let cfg = self.cfg.clone();
        let gdir = self.active_game_dir();
        let tx = self.tx.clone();

        thread::spawn(move || {
            let log = |msg: &str| {
                let _ = tx.send(UiEvent::Log(msg.to_string()));
            };
            let progress = |done: usize, total: usize| {
                let _ = tx.send(UiEvent::Progress(done, total));
            };

            let res: Result<(), String> = (|| {
                fs::create_dir_all(&gdir)
                    .map_err(|e| format!("Failed creating game directory: {e}"))?;

                let _ = tx.send(UiEvent::Status("Authenticating...".to_string()));
                let auth: AuthProfile = if cfg.mode == "offline" {
                    offline_profile(&name)
                } else {
                    if cfg.client_id.trim().is_empty() || cfg.ms_refresh.trim().is_empty() {
                        return Err("Premium mode: please sign in on the Accounts tab first.".to_string());
                    }
                    log("Refreshing Microsoft session...");
                    let tok = ms_refresh(cfg.client_id.trim(), cfg.ms_refresh.trim())?;
                    if !tok.refresh_token.is_empty() {
                        let mut updated = load_config();
                        updated.ms_refresh = tok.refresh_token;
                        let _ = save_config(&updated);
                    }
                    minecraft_login(&tok.access_token)?
                };

                let _ = tx.send(UiEvent::Status(format!("Installing {version}...")));
                let vj = resolve_version_json(&version, &manifest, &log)?;
                let installed = install_version(&version, vj, &log, &progress)?;

                let _ = tx.send(UiEvent::Status(format!(
                    "Checking Java {}...",
                    installed.required_java_major
                )));
                let java_exe = resolve_java_for_launch(
                    &cfg.java,
                    installed.required_java_major,
                    cfg.auto_java,
                    &log,
                )?;

                let fabric_prof = if inst.use_fabric {
                    let _ = tx.send(UiEvent::Status(format!("Installing Fabric for {version}...")));
                    let fp = fabric::install_fabric(&version, &log)?;
                    if inst.install_fps_mods {
                        let _ = tx.send(UiEvent::Status("Installing FPS optimization mods...".to_string()));
                        fabric::install_fps_mods(&version, &gdir, &log)?;
                    }
                    Some(fp)
                } else {
                    None
                };

                let args = build_launch_args(
                    &installed,
                    &version,
                    &auth,
                    inst.ram,
                    &gdir,
                    fabric_prof.as_ref(),
                    inst.max_fps_jvm,
                )?;
                let _ = tx.send(UiEvent::Status(format!("Running Minecraft {version}...")));
                log(&format!("Launching {version} with {}", java_exe.display()));

                let mut cmd = Command::new(&java_exe);
                cmd.args(&args)
                    .current_dir(&gdir)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                #[cfg(windows)]
                cmd.creation_flags(CREATE_NO_WINDOW);

                let mut child = cmd
                    .spawn()
                    .map_err(|e| format!("Failed to start Java process: {e}"))?;

                if let Some(stdout) = child.stdout.take() {
                    let tx_out = tx.clone();
                    thread::spawn(move || {
                        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                            let _ = tx_out.send(UiEvent::Log(line));
                        }
                    });
                }
                if let Some(stderr) = child.stderr.take() {
                    let tx_err = tx.clone();
                    thread::spawn(move || {
                        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                            let _ = tx_err.send(UiEvent::Log(line));
                        }
                    });
                }

                let status = child
                    .wait()
                    .map_err(|e| format!("Error waiting for Minecraft: {e}"))?;
                let code = status.code().unwrap_or(-1);
                log(&format!("Minecraft exited with code {code}."));
                if code != 0 {
                    return Err(format!(
                        "Minecraft exited with code {code}. Check the Console tab for details."
                    ));
                }
                Ok(())
            })();

            if let Err(e) = res {
                let _ = tx.send(UiEvent::Log(format!("ERROR: {e}")));
                let _ = tx.send(UiEvent::Error(e));
            }
            let _ = tx.send(UiEvent::LaunchFinished);
        });
    }
}

impl eframe::App for AgsApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump_events();

        let time = ctx.input(|i| i.time);
        let dt = match self.last_time {
            Some(prev) => (time - prev) as f32,
            None => 0.016,
        };
        self.last_time = Some(time);
        ctx.request_repaint();

        egui::CentralPanel::default()
            .frame(Frame::none())
            .show(ctx, |ui| {
                let rect = ui.max_rect();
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

                let content_rect = rect.shrink(18.0);
                ui.scope_builder(egui::UiBuilder::new().max_rect(content_rect), |ui| {
                    glass_card().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("AGs Launcher")
                                        .size(20.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                badge(ui, "v2.1", Color32::from_rgb(249, 115, 22));
                            });

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Open Game Folder").clicked() {
                                    let dir = self.active_game_dir();
                                    let _ = fs::create_dir_all(&dir);
                                    open_folder(&dir);
                                }

                                let acct_name = if self.cfg.mode == "premium" {
                                    if self.cfg.ms_name.is_empty() {
                                        "Not Signed In".to_string()
                                    } else {
                                        self.cfg.ms_name.clone()
                                    }
                                } else {
                                    self.cfg.username.clone()
                                };
                                let acct_col = if self.cfg.mode == "premium" {
                                    Color32::from_rgb(52, 211, 153)
                                } else {
                                    Color32::from_rgb(167, 139, 250)
                                };
                                badge(ui, &format!("● {acct_name}"), acct_col);
                            });
                        });
                    });

                    ui.add_space(12.0);

                    if let Some(err) = self.error_banner.clone() {
                        Frame::none()
                            .fill(Color32::from_rgba_unmultiplied(127, 29, 29, 190))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(248, 113, 113)))
                            .rounding(Rounding::same(10.0))
                            .inner_margin(Margin::symmetric(12.0, 8.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(&err)
                                            .color(Color32::from_rgb(254, 226, 226))
                                            .size(12.5),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.small_button("Dismiss").clicked() {
                                                self.error_banner = None;
                                            }
                                        },
                                    );
                                });
                            });
                        ui.add_space(10.0);
                    }

                    ui.horizontal_top(|ui| {
                        let sidebar_w = 84.0;
                        ui.allocate_ui_with_layout(
                            Vec2::new(sidebar_w, ui.available_height()),
                            egui::Layout::top_down(egui::Align::Center),
                            |ui| {
                                glass_card().show(ui, |ui| {
                                    ui.set_min_width(sidebar_w - 16.0);
                                    ui.set_min_height(ui.available_height() - 16.0);
                                    rail_button(ui, &mut self.tab, Tab::Play, "▶", "PLAY", time);
                                    rail_button(ui, &mut self.tab, Tab::Instances, "⊞", "PROFILES", time);
                                    rail_button(ui, &mut self.tab, Tab::Mods, "🧭", "EXPLORE", time);
                                    rail_button(ui, &mut self.tab, Tab::Skins, "👕", "LOOKS", time);
                                    rail_button(ui, &mut self.tab, Tab::Accounts, "👤", "ACCOUNT", time);
                                    rail_button(ui, &mut self.tab, Tab::Settings, "⚙", "SETTINGS", time);
                                    rail_button(ui, &mut self.tab, Tab::Console, "🖥", "CONSOLE", time);

                                    ui.add_space(10.0);
                                    let j_txt = if let Some(j) = self.java_installs.first() {
                                        format!("J{}", j.major)
                                    } else if self.cfg.auto_java {
                                        "JDK".to_string()
                                    } else {
                                        "No JDK".to_string()
                                    };
                                    ui.label(
                                        RichText::new(j_txt)
                                            .size(10.0)
                                            .color(Color32::from_rgb(52, 211, 153)),
                                    );
                                });
                            },
                        );

                        ui.add_space(12.0);

                        ui.vertical(|ui| match self.tab {
                            Tab::Play => self.render_play_tab(ui, time),
                            Tab::Instances => self.render_instances_tab(ui),
                            Tab::Mods => self.render_mods_tab(ui),
                            Tab::Skins => self.render_skins_tab(ui),
                            Tab::Accounts => self.render_accounts_tab(ui),
                            Tab::Settings => self.render_settings_tab(ui),
                            Tab::Console => self.render_console_tab(ui),
                        });
                    });
                });
            });
    }
}

impl AgsApp {
    fn render_play_tab(&mut self, ui: &mut egui::Ui, time: f64) {
        let versions = self.filtered_versions();
        let active_id = self.cfg.active_instance.clone();
        let instances_list: Vec<(String, String)> = self
            .cfg
            .instances
            .iter()
            .map(|i| (i.id.clone(), i.name.clone()))
            .collect();

        ui.horizontal_top(|ui| {
            // Left / Center Hero Area
            ui.vertical(|ui| {
                ui.set_max_width(ui.available_width() - 230.0);
                glass_card().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.set_min_height(300.0);

                    // Center character showcase
                    ui.add_space(28.0);
                    ui.horizontal(|ui| {
                        ui.add_space(40.0);
                        let active_name = if self.cfg.mode == "premium" {
                            if self.cfg.ms_name.is_empty() {
                                "Not Signed In".to_string()
                            } else {
                                self.cfg.ms_name.clone()
                            }
                        } else {
                            self.cfg.username.clone()
                        };

                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(&active_name)
                                    .size(16.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            badge(
                                ui,
                                if self.cfg.mode == "premium" { "Microsoft" } else { "Offline" },
                                Color32::from_rgb(249, 115, 22),
                            );
                        });

                        ui.add_space(40.0);
                        if ui.button("+ Add Account").clicked() {
                            self.tab = Tab::Accounts;
                        }
                    });

                    ui.add_space(90.0);

                    // Bottom-left version + big orange Play button
                    let inst = self.active_instance_mut();
                    let mut changed = false;
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("mc_version_combo")
                            .selected_text(if inst.version.is_empty() {
                                "Loading..."
                            } else {
                                &inst.version
                            })
                            .width(170.0)
                            .show_ui(ui, |ui| {
                                for v in &versions {
                                    if ui.selectable_value(&mut inst.version, v.clone(), v).changed() {
                                        changed = true;
                                    }
                                }
                            });
                        if ui.radio_value(&mut inst.use_fabric, false, "Vanilla").changed() {
                            changed = true;
                        }
                        if ui.radio_value(&mut inst.use_fabric, true, "Fabric").changed() {
                            changed = true;
                        }
                    });
                    if changed {
                        let _ = save_config(&self.cfg);
                    }

                    ui.add_space(10.0);
                    let pulse = ((time * 2.5).sin() * 0.5 + 0.5) as f32;
                    let glow_g = (105.0 + 30.0 * pulse) as u8;
                    let btn_text = if self.busy { "LAUNCHING..." } else { "▶  Play" };
                    let btn = egui::Button::new(
                        RichText::new(btn_text).size(16.0).strong().color(Color32::WHITE),
                    )
                    .fill(if self.busy {
                        Color32::from_rgb(51, 65, 85)
                    } else {
                        Color32::from_rgb(249, glow_g, 22)
                    })
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(251, 146, 60)))
                    .rounding(Rounding::same(10.0))
                    .min_size(Vec2::new(180.0, 44.0));

                    ui.horizontal(|ui| {
                        if ui.add_enabled(!self.busy, btn).clicked() {
                            self.start_launch();
                        }
                        if ui.button("⚙").clicked() {
                            self.tab = Tab::Settings;
                        }
                    });

                    ui.add_space(10.0);
                    let frac = if self.progress_total > 0 {
                        self.progress_done as f32 / self.progress_total as f32
                    } else {
                        0.0
                    };
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_width(ui.available_width())
                            .text(&self.status_text),
                    );
                });
            });

            ui.add_space(10.0);

            // Right sidebar: Quick Profile + Activity
            ui.vertical(|ui| {
                glass_card().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new("ACTIVE PROFILE")
                            .size(11.0)
                            .strong()
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    let cur_name = instances_list
                        .iter()
                        .find(|(id, _)| *id == active_id)
                        .map(|(_, n)| n.as_str())
                        .unwrap_or("Default");
                    egui::ComboBox::from_id_salt("play_instance_combo")
                        .selected_text(cur_name)
                        .width(170.0)
                        .show_ui(ui, |ui| {
                            for (id, name) in &instances_list {
                                if ui
                                    .selectable_value(&mut self.cfg.active_instance, id.clone(), name)
                                    .changed()
                                {
                                    let _ = save_config(&self.cfg);
                                    self.refresh_installed_mods();
                                }
                            }
                        });
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("ACTIVITY")
                            .size(11.0)
                            .strong()
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    let start = self.logs.len().saturating_sub(5);
                    for line in &self.logs[start..] {
                        ui.label(
                            RichText::new(line)
                                .monospace()
                                .size(10.5)
                                .color(Color32::from_rgb(203, 213, 225)),
                        );
                    }
                    if ui.small_button("Open Console").clicked() {
                        self.tab = Tab::Console;
                    }
                });
            });
        });
    }

    fn render_instances_tab(&mut self, ui: &mut egui::Ui) {
        glass_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Your Profiles")
                        .size(18.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.add_space(12.0);
                ui.text_edit_singleline(&mut self.new_instance_name);
                if ui.button("+ Create Profile").clicked() {
                    let clean = self.new_instance_name.trim().to_string();
                    if !clean.is_empty() {
                        let id = clean
                            .to_lowercase()
                            .replace(|c: char| !c.is_ascii_alphanumeric(), "_");
                        let ver = self
                            .manifest
                            .as_ref()
                            .map(|m| m.latest.release.clone())
                            .unwrap_or_default();
                        self.cfg.instances.push(InstanceProfile {
                            id: id.clone(),
                            name: clean,
                            version: ver,
                            use_fabric: true,
                            ram: 2048,
                            max_fps_jvm: true,
                            install_fps_mods: true,
                        });
                        self.cfg.active_instance = id;
                        self.new_instance_name.clear();
                        let _ = save_config(&self.cfg);
                        self.refresh_installed_mods();
                    }
                }
            });

            ui.add_space(12.0);

            let mut to_delete: Option<usize> = None;
            let mut select_id: Option<String> = None;
            let active_id = self.cfg.active_instance.clone();
            let instances = self.cfg.instances.clone();

            egui::Grid::new("profiles_grid")
                .num_columns(3)
                .spacing([12.0, 12.0])
                .show(ui, |ui| {
                    for (idx, inst) in instances.iter().enumerate() {
                        let is_active = inst.id == active_id;
                        let card = Frame::none()
                            .fill(Color32::from_rgba_unmultiplied(24, 24, 30, 230))
                            .stroke(Stroke::new(
                                1.0_f32,
                                if is_active {
                                    Color32::from_rgb(249, 115, 22)
                                } else {
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 24)
                                },
                            ))
                            .rounding(Rounding::same(10.0))
                            .inner_margin(Margin::same(12.0));

                        card.show(ui, |ui| {
                            ui.set_min_width(210.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(&inst.name)
                                        .size(14.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                let loader = if inst.use_fabric { "Fabric" } else { "Vanilla" };
                                ui.label(
                                    RichText::new(format!("AGs Launcher + {loader} {}", inst.version))
                                        .size(11.5)
                                        .color(Color32::from_rgb(148, 163, 184)),
                                );
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    if !is_active && ui.small_button("Select").clicked() {
                                        select_id = Some(inst.id.clone());
                                    }
                                    if ui.small_button("Explore").clicked() {
                                        let dir = instance_game_dir(&inst.id);
                                        let _ = fs::create_dir_all(&dir);
                                        open_folder(&dir);
                                    }
                                    if inst.id != "default" && ui.small_button("Delete").clicked() {
                                        to_delete = Some(idx);
                                    }
                                });
                            });
                        });
                        if (idx + 1) % 3 == 0 {
                            ui.end_row();
                        }
                    }
                });

            if let Some(id) = select_id {
                self.cfg.active_instance = id;
                let _ = save_config(&self.cfg);
                self.refresh_installed_mods();
            }
            if let Some(idx) = to_delete {
                self.cfg.instances.remove(idx);
                self.cfg.active_instance = self.cfg.instances[0].id.clone();
                let _ = save_config(&self.cfg);
                self.refresh_installed_mods();
            }
        });
    }

    fn render_mods_tab(&mut self, ui: &mut egui::Ui) {
        let mc_ver = self.active_instance_mut().version.clone();
        let mods_dir = self.active_game_dir().join("mods");

        glass_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("MOD DOWNLOADER")
                        .size(18.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Open Mods Folder").clicked() {
                        let _ = fs::create_dir_all(&mods_dir);
                        open_folder(&mods_dir);
                    }
                });
            });
            ui.add_space(8.0);

            ui.horizontal(|ui| {
                ui.radio_value(&mut self.mod_source, "Modrinth".to_string(), "Modrinth");
                ui.radio_value(&mut self.mod_source, "CurseForge".to_string(), "CurseForge");
                ui.text_edit_singleline(&mut self.mod_query);
                if ui
                    .add_enabled(!self.mod_busy, egui::Button::new("Search"))
                    .clicked()
                {
                    self.mod_busy = true;
                    let q = self.mod_query.clone();
                    let src = self.mod_source.clone();
                    let ver = mc_ver.clone();
                    let cf_key = self.cfg.curseforge_api_key.clone();
                    let tx = self.tx.clone();
                    thread::spawn(move || {
                        let res = if src == "Modrinth" {
                            search_modrinth(&q, &ver)
                        } else {
                            search_curseforge(&q, &ver, &cf_key)
                        };
                        match res {
                            Ok(list) => {
                                let _ = tx.send(UiEvent::ModsSearched(list));
                            }
                            Err(e) => {
                                let _ = tx.send(UiEvent::Error(e));
                            }
                        }
                    });
                }
            });

            ui.add_space(10.0);
            egui::ScrollArea::vertical()
                .max_height(240.0)
                .show(ui, |ui| {
                    for m in self.mod_results.clone() {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(format!("{} [{}]", m.title, m.source))
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                ui.label(
                                    RichText::new(&m.description)
                                        .size(11.5)
                                        .color(Color32::from_rgb(148, 163, 184)),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add_enabled(!self.mod_busy, egui::Button::new("Install"))
                                        .clicked()
                                    {
                                        self.mod_busy = true;
                                        let id = m.id.clone();
                                        let src = m.source.clone();
                                        let cf_fid = m.cf_file_id;
                                        let ver = mc_ver.clone();
                                        let cf_key = self.cfg.curseforge_api_key.clone();
                                        let mdir = mods_dir.clone();
                                        let tx = self.tx.clone();
                                        thread::spawn(move || {
                                            let res = if src == "Modrinth" {
                                                install_modrinth_mod(&id, &ver, &mdir)
                                            } else if let Some(fid) = cf_fid {
                                                install_curseforge_mod(&id, fid, &cf_key, &mdir)
                                            } else {
                                                Err("No downloadable CurseForge file ID".to_string())
                                            };
                                            match res {
                                                Ok(fname) => {
                                                    let _ = tx.send(UiEvent::ModInstalled(fname));
                                                }
                                                Err(e) => {
                                                    let _ = tx.send(UiEvent::Error(e));
                                                }
                                            }
                                        });
                                    }
                                },
                            );
                        });
                        ui.separator();
                    }
                });

            ui.add_space(8.0);
            ui.label(
                RichText::new(format!("Installed Mods ({})", self.installed_mods.len()))
                    .strong()
                    .color(Color32::WHITE),
            );
            egui::ScrollArea::vertical()
                .max_height(120.0)
                .show(ui, |ui| {
                    let mut remove_file: Option<String> = None;
                    for fname in &self.installed_mods {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(fname).size(12.0));
                            if ui.small_button("Remove").clicked() {
                                remove_file = Some(fname.clone());
                            }
                        });
                    }
                    if let Some(f) = remove_file {
                        let _ = fs::remove_file(mods_dir.join(f));
                        self.refresh_installed_mods();
                    }
                });
        });
    }

    fn render_skins_tab(&mut self, ui: &mut egui::Ui) {
        glass_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new("SKINS, CAPES & ELYTRA")
                    .size(18.0)
                    .strong()
                    .color(Color32::WHITE),
            );
            ui.add_space(8.0);

            ui.horizontal(|ui| {
                ui.label("Model:");
                if ui
                    .radio_value(&mut self.cfg.skin_variant, "classic".to_string(), "Classic (Steve)")
                    .changed()
                {
                    let _ = save_config(&self.cfg);
                }
                if ui
                    .radio_value(&mut self.cfg.skin_variant, "slim".to_string(), "Slim (Alex)")
                    .changed()
                {
                    let _ = save_config(&self.cfg);
                }
            });

            ui.add_space(10.0);
            if self.cfg.mode == "premium" {
                ui.label("Premium (Microsoft) — uploads directly to your Minecraft profile:");
                ui.horizontal(|ui| {
                    if ui.button("Upload Skin (.png)").clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter("PNG", &["png"])
                            .pick_file()
                        {
                            let cid = self.cfg.client_id.clone();
                            let rt = self.cfg.ms_refresh.clone();
                            let var = self.cfg.skin_variant.clone();
                            let tx = self.tx.clone();
                            thread::spawn(move || {
                                let res = (|| {
                                    let tok = ms_refresh(cid.trim(), rt.trim())?;
                                    let mc = minecraft_login(&tok.access_token)?;
                                    upload_msa_skin(&mc.token, &p, &var)
                                })();
                                match res {
                                    Ok(()) => {
                                        let _ = tx.send(UiEvent::SkinUpdated(
                                            "Skin uploaded to Minecraft!".to_string(),
                                        ));
                                    }
                                    Err(e) => {
                                        let _ = tx.send(UiEvent::Error(e));
                                    }
                                }
                            });
                        }
                    }
                    if ui.button("Load My Capes / Elytra").clicked() {
                        let cid = self.cfg.client_id.clone();
                        let rt = self.cfg.ms_refresh.clone();
                        let tx = self.tx.clone();
                        thread::spawn(move || {
                            let res = (|| {
                                let tok = ms_refresh(cid.trim(), rt.trim())?;
                                let mc = minecraft_login(&tok.access_token)?;
                                fetch_msa_capes(&mc.token)
                            })();
                            match res {
                                Ok(capes) => {
                                    let _ = tx.send(UiEvent::CapesLoaded(capes));
                                }
                                Err(e) => {
                                    let _ = tx.send(UiEvent::Error(e));
                                }
                            }
                        });
                    }
                });

                for c in self.msa_capes.clone() {
                    ui.horizontal(|ui| {
                        ui.label(format!("{} ({})", c.alias, c.state));
                        if ui.small_button("Equip").clicked() {
                            let cid = self.cfg.client_id.clone();
                            let rt = self.cfg.ms_refresh.clone();
                            let cap_id = c.id.clone();
                            let tx = self.tx.clone();
                            thread::spawn(move || {
                                let res = (|| {
                                    let tok = ms_refresh(cid.trim(), rt.trim())?;
                                    let mc = minecraft_login(&tok.access_token)?;
                                    set_msa_cape(&mc.token, Some(&cap_id))
                                })();
                                match res {
                                    Ok(()) => {
                                        let _ = tx.send(UiEvent::SkinUpdated("Cape equipped!".to_string()));
                                    }
                                    Err(e) => {
                                        let _ = tx.send(UiEvent::Error(e));
                                    }
                                }
                            });
                        }
                    });
                }
            } else {
                ui.label("Offline (Cracked) — select local PNG files for your skin & cape/elytra:");
                ui.horizontal(|ui| {
                    if ui.button("Choose Skin (.png)").clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter("PNG", &["png"])
                            .pick_file()
                        {
                            if let Ok(saved) = save_offline_asset(&p, "skin") {
                                self.cfg.offline_skin_path = saved.to_string_lossy().to_string();
                                let _ = save_config(&self.cfg);
                                self.skin_status = "Saved offline skin!".to_string();
                            }
                        }
                    }
                    if ui.button("Choose Cape / Elytra (.png)").clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter("PNG", &["png"])
                            .pick_file()
                        {
                            if let Ok(saved) = save_offline_asset(&p, "cape") {
                                self.cfg.offline_cape_path = saved.to_string_lossy().to_string();
                                let _ = save_config(&self.cfg);
                                self.skin_status = "Saved offline cape/elytra!".to_string();
                            }
                        }
                    }
                });
                if !self.cfg.offline_skin_path.is_empty() {
                    ui.label(format!("Skin: {}", self.cfg.offline_skin_path));
                }
                if !self.cfg.offline_cape_path.is_empty() {
                    ui.label(format!("Cape/Elytra: {}", self.cfg.offline_cape_path));
                }
            }

            if !self.skin_status.is_empty() {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(&self.skin_status)
                        .color(Color32::from_rgb(52, 211, 153)),
                );
            }
        });
    }

    fn render_accounts_tab(&mut self, ui: &mut egui::Ui) {
        glass_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new("ACCOUNT MODE")
                    .size(18.0)
                    .strong()
                    .color(Color32::WHITE),
            );
            ui.add_space(10.0);

            ui.horizontal(|ui| {
                ui.radio_value(&mut self.cfg.mode, "offline".to_string(), "Cracked (Offline)");
                ui.radio_value(
                    &mut self.cfg.mode,
                    "premium".to_string(),
                    "Premium (Microsoft)",
                );
            });

            ui.add_space(14.0);
            ui.separator();
            ui.add_space(14.0);

            if self.cfg.mode == "offline" {
                ui.label(RichText::new("Offline Username").strong().color(Color32::WHITE));
                ui.add_space(4.0);
                ui.text_edit_singleline(&mut self.cfg.username);
                ui.add_space(10.0);
                if ui.button("Save Username").clicked() {
                    let _ = save_config(&self.cfg);
                    self.logs
                        .push(format!("Saved offline username: {}", self.cfg.username));
                }
            } else {
                ui.label(RichText::new("Azure App Client ID").strong().color(Color32::WHITE));
                ui.add_space(4.0);
                ui.text_edit_singleline(&mut self.cfg.client_id);
                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!self.signing_in, egui::Button::new("Sign in with Microsoft"))
                        .clicked()
                    {
                        self.start_signin();
                    }
                    if self.signing_in && ui.button("Cancel").clicked() {
                        self.cancel_signin.store(true, Ordering::Relaxed);
                    }
                });

                if let Some((uri, code)) = &self.device_code_info {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(format!("Enter code {code} at {uri}"))
                            .size(14.0)
                            .strong()
                            .color(Color32::from_rgb(56, 189, 248)),
                    );
                }

                ui.add_space(8.0);
                let status = if !self.cfg.ms_name.is_empty() && !self.cfg.ms_refresh.is_empty() {
                    format!("Signed in as {}", self.cfg.ms_name)
                } else {
                    "Not signed in".to_string()
                };
                ui.label(RichText::new(status).color(Color32::from_rgb(148, 163, 184)));
            }
        });
    }

    fn render_settings_tab(&mut self, ui: &mut egui::Ui) {
        glass_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.label(
                    RichText::new("JAVA & PERFORMANCE")
                        .size(18.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.add_space(8.0);

                if ui
                    .checkbox(
                        &mut self.cfg.auto_java,
                        "Auto-download compatible Eclipse Temurin JDK/JRE if missing",
                    )
                    .changed()
                {
                    let _ = save_config(&self.cfg);
                }

                let inst = self.active_instance_mut();
                let mut changed = false;
                if ui
                    .checkbox(
                        &mut inst.max_fps_jvm,
                        "Max FPS JVM Flags (G1GC + AlwaysPreTouch + GC tuning)",
                    )
                    .changed()
                {
                    changed = true;
                }
                if ui
                    .checkbox(
                        &mut inst.install_fps_mods,
                        "Auto-install Fabric FPS mods (Sodium, Lithium, FerriteCore, EntityCulling)",
                    )
                    .changed()
                {
                    changed = true;
                }
                if changed {
                    let _ = save_config(&self.cfg);
                }

                ui.add_space(10.0);
                ui.label(RichText::new("CurseForge API Key (optional):").color(Color32::WHITE));
                if ui
                    .text_edit_singleline(&mut self.cfg.curseforge_api_key)
                    .changed()
                {
                    let _ = save_config(&self.cfg);
                }

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(8.0);
                ui.label(
                    RichText::new("BACKGROUND & WALLPAPER")
                        .size(14.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.horizontal(|ui| {
                    if ui
                        .radio_value(&mut self.cfg.bg_mode, "animated".to_string(), "Animated")
                        .changed()
                    {
                        let _ = save_config(&self.cfg);
                    }
                    if ui
                        .radio_value(&mut self.cfg.bg_mode, "image".to_string(), "Wallpaper / GIF")
                        .changed()
                    {
                        let _ = save_config(&self.cfg);
                    }
                    if ui
                        .radio_value(&mut self.cfg.bg_mode, "video".to_string(), "Video (MP4/WebM)")
                        .changed()
                    {
                        let _ = save_config(&self.cfg);
                    }
                });

                if self.cfg.bg_mode != "animated" {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.cfg.bg_path)
                                .desired_width(ui.available_width() - 95.0),
                        );
                        if ui.button("Browse...").clicked() {
                            if let Some(p) = rfd::FileDialog::new()
                                .set_title("Select wallpaper, GIF, or video")
                                .add_filter(
                                    "Media",
                                    &["png", "jpg", "jpeg", "webp", "gif", "mp4", "webm", "mov", "mkv"],
                                )
                                .pick_file()
                            {
                                self.cfg.bg_path = p.to_string_lossy().to_string();
                                let _ = save_config(&self.cfg);
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Background Dim:");
                        if ui
                            .add(egui::Slider::new(&mut self.cfg.bg_dim, 0.0..=0.85))
                            .changed()
                        {
                            let _ = save_config(&self.cfg);
                        }
                    });
                    if let Some(err) = &self.bg.last_error {
                        ui.label(
                            RichText::new(err)
                                .size(11.5)
                                .color(Color32::from_rgb(248, 113, 113)),
                        );
                    }
                }

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(8.0);
                ui.label(RichText::new("Custom java.exe path (optional)").color(Color32::WHITE));
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.cfg.java)
                            .desired_width(ui.available_width() - 95.0),
                    );
                    if ui.button("Browse...").clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .set_title("Select java executable")
                            .pick_file()
                        {
                            self.cfg.java = p.to_string_lossy().to_string();
                            let _ = save_config(&self.cfg);
                        }
                    }
                });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label("Quick Install JDK:");
                    for ver in [21u32, 17, 8] {
                        if ui
                            .add_enabled(!self.busy, egui::Button::new(format!("Java {ver}")))
                            .clicked()
                        {
                            self.start_download_jdk(ver);
                        }
                    }
                    if ui.button("Rescan").clicked() {
                        self.spawn_java_scan();
                    }
                });
            });
        });
    }

    fn render_console_tab(&mut self, ui: &mut egui::Ui) {
        glass_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("LAUNCHER & GAME CONSOLE")
                        .size(16.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Clear").clicked() {
                        self.logs.clear();
                    }
                });
            });
            ui.add_space(8.0);

            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .max_height(ui.available_height() - 16.0)
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    for line in &self.logs {
                        ui.label(
                            RichText::new(line)
                                .monospace()
                                .size(11.5)
                                .color(Color32::from_rgb(212, 212, 216)),
                        );
                    }
                });
        });
    }
}

fn glass_card() -> Frame {
    Frame::none()
        .fill(Color32::from_rgba_unmultiplied(18, 18, 22, 220))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(255, 255, 255, 22),
        ))
        .rounding(Rounding::same(12.0))
        .inner_margin(Margin::same(16.0))
}

fn rail_button(
    ui: &mut egui::Ui,
    current: &mut Tab,
    target: Tab,
    icon: &str,
    label: &str,
    time: f64,
) {
    let active = *current == target;
    let pulse = ((time * 3.0).sin() * 0.5 + 0.5) as f32;
    let btn = egui::Button::new(
        RichText::new(format!("{icon}\n{label}"))
            .size(10.5)
            .strong()
            .color(if active {
                Color32::WHITE
            } else {
                Color32::from_rgb(148, 163, 184)
            }),
    )
    .fill(if active {
        Color32::from_rgba_unmultiplied(249, 115, 22, (36.0 + 18.0 * pulse) as u8)
    } else {
        Color32::TRANSPARENT
    })
    .stroke(if active {
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(249, 115, 22, 160))
    } else {
        Stroke::NONE
    })
    .rounding(Rounding::same(10.0))
    .min_size(Vec2::new(64.0, 50.0));

    if ui.add(btn).clicked() {
        *current = target;
    }
    ui.add_space(4.0);
}

fn badge(ui: &mut egui::Ui, text: &str, color: Color32) {
    Frame::none()
        .fill(Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 32))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 110),
        ))
        .rounding(Rounding::same(12.0))
        .inner_margin(Margin::symmetric(8.0, 3.0))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).strong().color(color));
        });
}

fn configure_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_rounding = Rounding::same(12.0);
    visuals.widgets.noninteractive.bg_fill = Color32::from_rgba_unmultiplied(15, 23, 42, 200);
    visuals.widgets.inactive.bg_fill = Color32::from_rgba_unmultiplied(30, 41, 59, 200);
    visuals.widgets.hovered.bg_fill = Color32::from_rgba_unmultiplied(51, 65, 85, 220);
    visuals.widgets.active.bg_fill = Color32::from_rgb(37, 99, 235);
    visuals.selection.bg_fill = Color32::from_rgb(56, 189, 248);
    ctx.set_visuals(visuals);
}

fn generate_app_icon() -> egui::IconData {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let idx = (y * size + x) * 4;
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= 14.5 {
                rgba[idx] = 37;
                rgba[idx + 1] = (120.0 + (y as f32 / 32.0) * 70.0) as u8;
                rgba[idx + 2] = 246;
                rgba[idx + 3] = 255;
            }
        }
    }
    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

fn open_url(url: &str) {
    #[cfg(windows)]
    {
        let _ = Command::new("cmd").args(["/C", "start", "", url]).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(url).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("xdg-open").arg(url).spawn();
    }
}

fn open_folder(path: &std::path::Path) {
    #[cfg(windows)]
    {
        let _ = Command::new("explorer").arg(path).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("xdg-open").arg(path).spawn();
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 640.0])
            .with_min_inner_size([780.0, 540.0])
            .with_icon(Arc::new(generate_app_icon()))
            .with_title("AG's Launcher"),
        ..Default::default()
    };
    eframe::run_native(
        "AG's Launcher",
        options,
        Box::new(|cc| Ok(Box::new(AgsApp::new(cc)))),
    )
}
