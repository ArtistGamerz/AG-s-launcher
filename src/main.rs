#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod auth;
mod background;
mod config;
mod discord;
mod fabric;
mod icons;
mod java;
mod launcher;
mod mods;
mod skin3d;
mod skins;
mod ui;
mod window;

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;

use eframe::egui;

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
    list_files, Kind, ModSearchResult,
};
use skins::CapeInfo;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

/// Fields of the "new / edit instance" window.
struct InstanceForm {
    editing: Option<String>,
    name: String,
    version: String,
    fabric: bool,
    ram: u32,
    fps_mods: bool,
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Play,
    Instances,
    Mods,
    Skins,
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
    SignedIn { name: String, refresh: String },
    TokenRefreshed(String),
    JavaInstalled(String),
    SignInFinished,
    LaunchFinished(String),
    GameStarted(String),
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
    /// Instance (or JDK download) being prepared. Only one at a time, because
    /// instances share the libraries and assets folders.
    preparing: Option<String>,
    running: HashSet<String>,
    discord: std::sync::mpsc::Sender<discord::Msg>,
    window: window::LauncherWindow,
    opened: std::time::Instant,
    loading: bool,
    logo: egui::TextureHandle,
    form: Option<InstanceForm>,
    confirm_delete: Option<String>,
    skin_view: skin3d::SkinView,
    icons: icons::Icons,
    show_installed: bool,
    explore: Kind,
    signing_in: bool,
    device_code_info: Option<(String, String)>,
    error_banner: Option<String>,
    cancel_signin: Arc<AtomicBool>,
    tx: Sender<UiEvent>,
    rx: Receiver<UiEvent>,
    last_time: Option<f64>,
    // Mods
    mod_query: String,
    mod_results: Vec<ModSearchResult>,
    mod_busy: bool,
    installed_mods: Vec<String>,
    // Skins & Capes
    msa_capes: Vec<CapeInfo>,
    skin_status: String,
}

impl AgsApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        ui::configure_style(&cc.egui_ctx);
        let (tx, rx) = mpsc::channel();
        let cfg = load_config();
        let discord_status = cfg.discord_status;
        let mods_dir = instance_game_dir(&cfg.active_instance).join("mods");
        let installed_mods = list_files(&mods_dir, Kind::Mod);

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
            preparing: None,
            running: HashSet::new(),
            discord: discord::start(discord_status),
            window: window::LauncherWindow::new(cc),
            opened: std::time::Instant::now(),
            loading: true,
            logo: {
                let logo = logo_image();
                let size = [logo.width() as usize, logo.height() as usize];
                cc.egui_ctx.load_texture(
                    "logo",
                    egui::ColorImage::from_rgba_unmultiplied(size, &logo),
                    egui::TextureOptions::LINEAR,
                )
            },
            form: None,
            confirm_delete: None,
            skin_view: Default::default(),
            icons: Default::default(),
            show_installed: false,
            explore: Kind::Mod,
            signing_in: false,
            device_code_info: None,
            error_banner: None,
            cancel_signin: Arc::new(AtomicBool::new(false)),
            tx,
            rx,
            last_time: None,
            mod_query: "sodium".to_string(),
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

    /// The selected instance, or None when the user has not made one yet.
    fn active_instance(&self) -> Option<InstanceProfile> {
        let found = self.cfg.instances.iter().find(|i| i.id == self.cfg.active_instance);
        found.or_else(|| self.cfg.instances.first()).cloned()
    }

    fn active_game_dir(&self) -> std::path::PathBuf {
        instance_game_dir(&self.cfg.active_instance)
    }

    fn refresh_installed_mods(&mut self) {
        let dir = self.active_game_dir().join(self.explore.folder());
        self.installed_mods = list_files(&dir, self.explore);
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
                    self.java_installs = list;
                }
                UiEvent::DeviceCode { uri, code } => {
                    self.device_code_info = Some((uri, code));
                }
                UiEvent::TokenRefreshed(token) => {
                    self.cfg.ms_refresh = token;
                    let _ = save_config(&self.cfg);
                }
                UiEvent::JavaInstalled(path) => {
                    self.cfg.java = path;
                    let _ = save_config(&self.cfg);
                }
                UiEvent::SignedIn { name, refresh } => {
                    self.cfg.ms_name = name.clone();
                    self.cfg.ms_refresh = refresh;
                    let _ = save_config(&self.cfg);
                    self.device_code_info = None;
                    self.logs.push(format!("Signed in as {name}"));
                }
                UiEvent::SignInFinished => {
                    self.signing_in = false;
                }
                UiEvent::GameStarted(id) => {
                    self.running.insert(id);
                    self.preparing = None;
                    self.progress_done = 0;
                    self.status_text = "Ready to launch".to_string();
                }
                UiEvent::LaunchFinished(id) => {
                    self.running.remove(&id);
                    if self.preparing.as_ref() == Some(&id) {
                        self.preparing = None;
                        self.progress_done = 0;
                        self.progress_total = 1;
                        self.status_text = "Ready to launch".to_string();
                    }
                    self.spawn_java_scan();
                    self.refresh_installed_mods();
                }
                UiEvent::ModsSearched(list) => {
                    self.mod_results = list;
                    self.mod_busy = false;
                }
                UiEvent::ModInstalled(fname) => {
                    self.mod_busy = false;
                    self.logs.push(format!("Installed: {fname}"));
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
                let _ = tx.send(UiEvent::SignedIn {
                    name: prof.name,
                    refresh: tok.refresh_token,
                });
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
        if self.preparing.is_some() {
            return;
        }
        self.preparing = Some("jdk".to_string());
        self.error_banner = None;
        self.status_text = format!("Downloading Java {major} (Temurin)...");
        let tx = self.tx.clone();
        thread::spawn(move || {
            let log = |msg: &str| {
                let _ = tx.send(UiEvent::Log(msg.to_string()));
            };
            match download_temurin_jre(major, &log) {
                Ok(path) => {
                    let _ = tx.send(UiEvent::JavaInstalled(path.to_string_lossy().to_string()));
                    let _ = tx.send(UiEvent::Status(format!("Java {major} installed!")));
                }
                Err(e) => {
                    let _ = tx.send(UiEvent::Log(format!("JDK download error: {e}")));
                    let _ = tx.send(UiEvent::Error(e));
                }
            }
            let _ = tx.send(UiEvent::LaunchFinished("jdk".to_string()));
        });
    }

    fn start_launch(&mut self, id: String) {
        if self.preparing.is_some() || self.running.contains(&id) {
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

        let Some(inst) = self.cfg.instances.iter().find(|i| i.id == id).cloned() else {
            return;
        };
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
        self.preparing = Some(id.clone());
        self.error_banner = None;
        self.status_text = "Preparing launch...".to_string();

        let cfg = self.cfg.clone();
        let gdir = instance_game_dir(&id);
        let tx = self.tx.clone();
        let discord = self.discord.clone();
        let window = self.window.clone();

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
                        return Err("Premium mode: please sign in on the Profile tab first.".to_string());
                    }
                    log("Refreshing Microsoft session...");
                    let tok = ms_refresh(cfg.client_id.trim(), cfg.ms_refresh.trim())?;
                    if !tok.refresh_token.is_empty() {
                        let _ = tx.send(UiEvent::TokenRefreshed(tok.refresh_token.clone()));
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

                let _ = tx.send(UiEvent::GameStarted(inst.id.clone()));
                let _ = discord.send(discord::Msg::Start {
                    id: inst.id.clone(),
                    name: inst.name.clone(),
                    version: version.clone(),
                });

                if let Some(stdout) = child.stdout.take() {
                    let tag = inst.name.clone();
                    let tx_out = tx.clone();
                    thread::spawn(move || {
                        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                            let _ = tx_out.send(UiEvent::Log(format!("[{tag}] {line}")));
                        }
                    });
                }
                if let Some(stderr) = child.stderr.take() {
                    let tag = inst.name.clone();
                    let tx_err = tx.clone();
                    thread::spawn(move || {
                        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                            let _ = tx_err.send(UiEvent::Log(format!("[{tag}] {line}")));
                        }
                    });
                }

                // Dropped when this block ends, however the game exits.
                let _hidden = cfg.hide_on_play.then(|| window.hide());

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
            let _ = discord.send(discord::Msg::Stop(inst.id.clone()));
            let _ = tx.send(UiEvent::LaunchFinished(inst.id.clone()));
        });
    }

    /// Creates a new instance, or saves changes to the one being edited.
    fn save_form(&mut self) {
        let Some(form) = self.form.take() else { return };
        let typed = form.name.trim();
        let name = if typed.is_empty() {
            format!("Minecraft {}", form.version)
        } else {
            typed.to_string()
        };
        let id = match form.editing {
            Some(id) => id,
            None => self.unused_id(&name),
        };
        let inst = InstanceProfile {
            id: id.clone(),
            name,
            version: form.version,
            use_fabric: form.fabric,
            ram: form.ram,
            max_fps_jvm: true,
            install_fps_mods: form.fps_mods,
        };
        match self.cfg.instances.iter_mut().find(|i| i.id == id) {
            Some(old) => {
                let max_fps_jvm = old.max_fps_jvm;
                *old = InstanceProfile { max_fps_jvm, ..inst };
            }
            None => self.cfg.instances.push(inst),
        }
        self.select_instance(id);
    }

    /// A folder name no other instance (current or deleted) has used.
    fn unused_id(&self, name: &str) -> String {
        let slug = name
            .to_lowercase()
            .replace(|c: char| !c.is_ascii_alphanumeric(), "_");
        let mut id = slug.clone();
        let mut n = 2;
        while id == "default"
            || self.cfg.instances.iter().any(|i| i.id == id)
            || instance_game_dir(&id).exists()
        {
            id = format!("{slug}_{n}");
            n += 1;
        }
        id
    }

    fn select_instance(&mut self, id: String) {
        self.cfg.active_instance = id;
        let _ = save_config(&self.cfg);
        self.refresh_installed_mods();
    }
}

/// The AG's Launcher logo, built into the program.
fn logo_image() -> image::RgbaImage {
    image::load_from_memory(include_bytes!("../assets/logo.png"))
        .expect("the built-in logo is a valid PNG")
        .to_rgba8()
}

fn generate_app_icon() -> egui::IconData {
    let logo = logo_image();
    egui::IconData {
        width: logo.width(),
        height: logo.height(),
        rgba: logo.into_raw(),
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
