#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod auth;
mod background;
mod config;
mod fabric;
mod java;
mod launcher;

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
use config::{game_dir, load_config, save_config, LauncherConfig};
use java::{download_temurin_jre, find_java_installations, resolve_java_for_launch, JavaInstall};
use launcher::{build_launch_args, fetch_manifest, install_version, resolve_version_json, VersionManifest};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Play,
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
}

impl AgsApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_style(&cc.egui_ctx);
        let (tx, rx) = mpsc::channel();
        let cfg = load_config();

        let app = Self {
            cfg,
            tab: Tab::Play,
            bg: ClientBackground::new(),
            manifest: None,
            java_installs: Vec::new(),
            logs: vec!["AG's Launcher (Rust Edition 2.0) initialized.".to_string()],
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
        };

        app.spawn_manifest_load();
        app.spawn_java_scan();
        app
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
                }
                UiEvent::Error(e) => {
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
                "Azure Client ID is required for Microsoft login. Create a public client App Registration in portal.azure.com and paste its Client ID.".to_string(),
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

        if self.cfg.version.is_empty() {
            self.error_banner = Some("Please select a Minecraft version.".to_string());
            return;
        }

        let _ = save_config(&self.cfg);
        self.busy = true;
        self.error_banner = None;
        self.status_text = "Preparing launch...".to_string();

        let cfg = self.cfg.clone();
        let tx = self.tx.clone();

        thread::spawn(move || {
            let log = |msg: &str| {
                let _ = tx.send(UiEvent::Log(msg.to_string()));
            };
            let progress = |done: usize, total: usize| {
                let _ = tx.send(UiEvent::Progress(done, total));
            };

            let res: Result<(), String> = (|| {
                let gdir = game_dir();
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

                let _ = tx.send(UiEvent::Status(format!("Installing {}...", cfg.version)));
                let vj = resolve_version_json(&cfg.version, &manifest, &log)?;
                let installed = install_version(&cfg.version, vj, &log, &progress)?;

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

                let fabric_prof = if cfg.use_fabric {
                    let _ = tx.send(UiEvent::Status(format!("Installing Fabric for {}...", cfg.version)));
                    let fp = fabric::install_fabric(&cfg.version, &log)?;
                    if cfg.install_fps_mods {
                        let _ = tx.send(UiEvent::Status("Installing FPS optimization mods...".to_string()));
                        fabric::install_fps_mods(&cfg.version, &log)?;
                    }
                    Some(fp)
                } else {
                    None
                };

                let args = build_launch_args(
                    &installed,
                    &cfg.version,
                    &auth,
                    cfg.ram,
                    fabric_prof.as_ref(),
                    cfg.max_fps_jvm,
                )?;
                let _ = tx.send(UiEvent::Status(format!("Running Minecraft {}...", cfg.version)));
                log(&format!(
                    "Launching {} with {}",
                    cfg.version,
                    java_exe.display()
                ));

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
                    // Top header bar
                    glass_card().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("AG'S LAUNCHER")
                                            .size(20.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                    badge(ui, "RUST 2.0", Color32::from_rgb(56, 189, 248));
                                });
                                ui.label(
                                    RichText::new("Fast Client-inspired Minecraft Launcher • Auto-JDK")
                                        .size(11.5)
                                        .color(Color32::from_rgb(148, 163, 184)),
                                );
                            });

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Game Folder").clicked() {
                                    let dir = game_dir();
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

                    // Main body: left sidebar + right view
                    ui.horizontal_top(|ui| {
                        // Sidebar
                        let sidebar_w = 175.0;
                        ui.allocate_ui_with_layout(
                            Vec2::new(sidebar_w, ui.available_height()),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                glass_card().show(ui, |ui| {
                                    ui.set_min_width(sidebar_w - 24.0);
                                    ui.set_min_height(ui.available_height() - 16.0);
                                    nav_button(ui, &mut self.tab, Tab::Play, "▶  Play");
                                    nav_button(ui, &mut self.tab, Tab::Accounts, "👤  Accounts");
                                    nav_button(ui, &mut self.tab, Tab::Settings, "⚙  Settings");
                                    nav_button(ui, &mut self.tab, Tab::Console, "🖥  Console");

                                    ui.add_space(18.0);
                                    ui.separator();
                                    ui.add_space(8.0);
                                    ui.label(
                                        RichText::new("JAVA RUNTIME")
                                            .size(10.5)
                                            .strong()
                                            .color(Color32::from_rgb(148, 163, 184)),
                                    );
                                    if let Some(j) = self.java_installs.first() {
                                        ui.label(
                                            RichText::new(format!("Java {} detected", j.major))
                                                .size(12.0)
                                                .color(Color32::from_rgb(52, 211, 153)),
                                        );
                                    } else if self.cfg.auto_java {
                                        ui.label(
                                            RichText::new("Auto-JDK Ready")
                                                .size(12.0)
                                                .color(Color32::from_rgb(56, 189, 248)),
                                        );
                                    } else {
                                        ui.label(
                                            RichText::new("No JDK Found")
                                                .size(12.0)
                                                .color(Color32::from_rgb(248, 113, 113)),
                                        );
                                    }
                                });
                            },
                        );

                        ui.add_space(12.0);

                        // Right content panel
                        ui.vertical(|ui| {
                            match self.tab {
                                Tab::Play => self.render_play_tab(ui),
                                Tab::Accounts => self.render_accounts_tab(ui),
                                Tab::Settings => self.render_settings_tab(ui),
                                Tab::Console => self.render_console_tab(ui),
                            }
                        });
                    });
                });
            });
    }
}

impl AgsApp {
    fn render_play_tab(&mut self, ui: &mut egui::Ui) {
        glass_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new("READY TO PLAY")
                    .size(11.0)
                    .strong()
                    .color(Color32::from_rgb(56, 189, 248)),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new("Launch Minecraft: Java Edition")
                    .size(22.0)
                    .strong()
                    .color(Color32::WHITE),
            );
            ui.label(
                RichText::new("Select your version and memory below. Missing JDKs are automatically downloaded from Eclipse Adoptium.")
                    .size(12.5)
                    .color(Color32::from_rgb(148, 163, 184)),
            );

            ui.add_space(16.0);

            let versions = self.filtered_versions();
            ui.horizontal(|ui| {
                ui.label(RichText::new("Version:").color(Color32::from_rgb(203, 213, 225)));
                egui::ComboBox::from_id_salt("mc_version_combo")
                    .selected_text(if self.cfg.version.is_empty() {
                        "Loading..."
                    } else {
                        &self.cfg.version
                    })
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        for v in &versions {
                            ui.selectable_value(&mut self.cfg.version, v.clone(), v);
                        }
                    });

                if ui
                    .checkbox(&mut self.cfg.snapshots, "Snapshots / Old")
                    .changed()
                {
                    if let Some(m) = &self.manifest {
                        let list = self.filtered_versions();
                        if !list.contains(&self.cfg.version) {
                            self.cfg.version = m.latest.release.clone();
                        }
                    }
                    let _ = save_config(&self.cfg);
                }
            });

            ui.add_space(10.0);

            ui.horizontal(|ui| {
                ui.label(RichText::new("Memory:").color(Color32::from_rgb(203, 213, 225)));
                ui.add(
                    egui::Slider::new(&mut self.cfg.ram, 512..=16384)
                        .step_by(256.0)
                        .suffix(" MB"),
                );
            });

            ui.add_space(10.0);

            ui.horizontal(|ui| {
                ui.label(RichText::new("Loader:").color(Color32::from_rgb(203, 213, 225)));
                if ui.radio_value(&mut self.cfg.use_fabric, false, "Vanilla").changed() {
                    let _ = save_config(&self.cfg);
                }
                if ui.radio_value(&mut self.cfg.use_fabric, true, "Fabric (Recommended for FPS)").changed() {
                    let _ = save_config(&self.cfg);
                }
            });

            ui.add_space(18.0);

            let btn_text = if self.busy {
                "LAUNCHING..."
            } else {
                "▶  LAUNCH MINECRAFT"
            };
            let btn = egui::Button::new(
                RichText::new(btn_text)
                    .size(16.0)
                    .strong()
                    .color(Color32::WHITE),
            )
            .fill(if self.busy {
                Color32::from_rgb(51, 65, 85)
            } else {
                Color32::from_rgb(37, 99, 235)
            })
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(56, 189, 248)))
            .rounding(Rounding::same(10.0))
            .min_size(Vec2::new(ui.available_width(), 46.0));

            if ui.add_enabled(!self.busy, btn).clicked() {
                self.start_launch();
            }

            ui.add_space(12.0);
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

        ui.add_space(12.0);

        // Recent log preview card
        glass_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("ACTIVITY")
                        .size(11.0)
                        .strong()
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Open Console").clicked() {
                        self.tab = Tab::Console;
                    }
                });
            });
            ui.add_space(4.0);
            let start = self.logs.len().saturating_sub(6);
            for line in &self.logs[start..] {
                ui.label(
                    RichText::new(line)
                        .monospace()
                        .size(11.5)
                        .color(Color32::from_rgb(203, 213, 225)),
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
                ui.label(
                    RichText::new("3–16 characters (letters, numbers, underscore). Used for singleplayer / offline servers.")
                        .size(11.5)
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(10.0);
                if ui.button("Save Username").clicked() {
                    let _ = save_config(&self.cfg);
                    self.logs.push(format!("Saved offline username: {}", self.cfg.username));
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
            ui.label(
                RichText::new("JAVA & PERFORMANCE")
                    .size(18.0)
                    .strong()
                    .color(Color32::WHITE),
            );
            ui.add_space(10.0);

            if ui
                .checkbox(
                    &mut self.cfg.auto_java,
                    "Auto-download compatible Eclipse Temurin JDK/JRE if missing (Recommended)",
                )
                .changed()
            {
                let _ = save_config(&self.cfg);
            }

            ui.add_space(6.0);
            if ui
                .checkbox(
                    &mut self.cfg.max_fps_jvm,
                    "Max FPS JVM Flags (G1GC + AlwaysPreTouch + GC tuning)",
                )
                .changed()
            {
                let _ = save_config(&self.cfg);
            }
            if ui
                .checkbox(
                    &mut self.cfg.install_fps_mods,
                    "Auto-install Fabric FPS mods (Sodium, Lithium, FerriteCore, EntityCulling)",
                )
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
                    .radio_value(&mut self.cfg.bg_mode, "animated".to_string(), "Animated Client")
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

            ui.add_space(10.0);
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

            ui.add_space(12.0);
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

            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);
            ui.label(
                RichText::new("Detected Java Installations")
                    .strong()
                    .color(Color32::WHITE),
            );
            if self.java_installs.is_empty() {
                ui.label(
                    RichText::new("No local Java found yet — click 'Java 21' above or just hit Launch with Auto-download enabled.")
                        .size(12.0)
                        .color(Color32::from_rgb(148, 163, 184)),
                );
            } else {
                for j in self.java_installs.clone() {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Java {} ({}) — {}",
                                j.major,
                                j.source,
                                j.path.display()
                            ))
                            .size(12.0)
                            .color(Color32::from_rgb(203, 213, 225)),
                        );
                        if ui.small_button("Use").clicked() {
                            self.cfg.java = j.path.to_string_lossy().to_string();
                            let _ = save_config(&self.cfg);
                        }
                    });
                }
            }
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
        .fill(Color32::from_rgba_unmultiplied(15, 23, 42, 195))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(148, 163, 184, 38),
        ))
        .rounding(Rounding::same(14.0))
        .inner_margin(Margin::same(16.0))
}

fn nav_button(ui: &mut egui::Ui, current: &mut Tab, target: Tab, label: &str) {
    let active = *current == target;
    let btn = egui::Button::new(
        RichText::new(label)
            .size(13.5)
            .strong()
            .color(if active {
                Color32::WHITE
            } else {
                Color32::from_rgb(148, 163, 184)
            }),
    )
    .fill(if active {
        Color32::from_rgba_unmultiplied(56, 189, 248, 42)
    } else {
        Color32::TRANSPARENT
    })
    .stroke(if active {
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(56, 189, 248, 130))
    } else {
        Stroke::NONE
    })
    .rounding(Rounding::same(8.0))
    .min_size(Vec2::new(ui.available_width(), 34.0));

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
            .with_inner_size([920.0, 620.0])
            .with_min_inner_size([760.0, 520.0])
            .with_title("AG's Launcher"),
        ..Default::default()
    };
    eframe::run_native(
        "AG's Launcher",
        options,
        Box::new(|cc| Ok(Box::new(AgsApp::new(cc)))),
    )
}
