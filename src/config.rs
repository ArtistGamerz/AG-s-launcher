use std::sync::OnceLock;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const LAUNCHER_NAME: &str = "AGsLauncher";
pub const LAUNCHER_VERSION: &str = "2.1";

const FOLDER: &str = ".ags-launcher";

/// Where earlier versions kept everything: directly in the user's folder.
fn old_root_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(FOLDER)
}

/// `AppData\Roaming\.ags-launcher` on Windows. The first call moves an older
/// folder there, so worlds, mods and settings are kept.
pub fn root_dir() -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let old = old_root_dir();
        let Some(new) = dirs::data_dir().map(|d| d.join(FOLDER)) else {
            return old;
        };
        if old.is_dir() && !new.exists() {
            let _ = new.parent().map(fs::create_dir_all);
            // Fails while a game still has files open: keep using the old
            // folder and try again next time.
            if fs::rename(&old, &new).is_err() {
                return old;
            }
        }
        new
    })
    .clone()
}

/// Saved file paths that pointed inside the old folder follow the move.
fn follow_move(path: &mut String) {
    if let Ok(rest) = Path::new(path.as_str()).strip_prefix(old_root_dir()) {
        let moved = root_dir().join(rest);
        if moved.exists() {
            *path = moved.to_string_lossy().to_string();
        }
    }
}

pub fn versions_dir() -> PathBuf {
    root_dir().join("versions")
}

pub fn libraries_dir() -> PathBuf {
    root_dir().join("libraries")
}

pub fn assets_dir() -> PathBuf {
    root_dir().join("assets")
}

pub fn game_dir() -> PathBuf {
    root_dir().join("game")
}

pub fn instances_dir() -> PathBuf {
    root_dir().join("instances")
}

pub fn instance_game_dir(instance_id: &str) -> PathBuf {
    if instance_id.is_empty() || instance_id == "default" {
        game_dir()
    } else {
        instances_dir().join(instance_id)
    }
}

pub fn skins_dir() -> PathBuf {
    root_dir().join("skins")
}

pub fn runtimes_dir() -> PathBuf {
    root_dir().join("runtimes")
}

pub fn config_path() -> PathBuf {
    root_dir().join("config.json")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct InstanceProfile {
    pub id: String,
    pub name: String,
    pub version: String,
    pub use_fabric: bool,
    pub ram: u32,
    pub max_fps_jvm: bool,
    pub install_fps_mods: bool,
}

impl Default for InstanceProfile {
    fn default() -> Self {
        Self {
            id: "default".to_string(),
            name: "Default".to_string(),
            version: String::new(),
            use_fabric: false,
            ram: 2048,
            max_fps_jvm: true,
            install_fps_mods: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    pub mode: String,
    pub username: String,
    pub client_id: String,
    pub ms_refresh: String,
    pub ms_name: String,
    pub version: String,
    pub snapshots: bool,
    pub ram: u32,
    pub java: String,
    pub auto_java: bool,
    pub use_fabric: bool,
    pub max_fps_jvm: bool,
    pub install_fps_mods: bool,
    pub bg_mode: String,
    pub bg_path: String,
    pub bg_dim: f32,
    pub bg_color: String,
    pub active_instance: String,
    pub instances: Vec<InstanceProfile>,
    pub offline_skin_path: String,
    pub offline_cape_path: String,
    pub skin_variant: String,
    pub discord_status: bool,
    pub hide_on_play: bool,
    /// False only until a new user has finished the welcome screen.
    pub setup_done: bool,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            mode: "offline".to_string(),
            username: "Player".to_string(),
            client_id: String::new(),
            ms_refresh: String::new(),
            ms_name: String::new(),
            version: String::new(),
            snapshots: false,
            ram: 2048,
            java: String::new(),
            auto_java: true,
            use_fabric: false,
            max_fps_jvm: true,
            install_fps_mods: true,
            bg_mode: "animated".to_string(),
            bg_path: String::new(),
            bg_dim: 0.45,
            bg_color: "Red".to_string(),
            active_instance: String::new(),
            instances: Vec::new(),
            offline_skin_path: String::new(),
            offline_cape_path: String::new(),
            skin_variant: "classic".to_string(),
            discord_status: true,
            hide_on_play: false,
            setup_done: true,
        }
    }
}

pub fn load_config() -> LauncherConfig {
    let path = config_path();
    let mut cfg: LauncherConfig = match fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        // No saved settings: this is a new user.
        Err(_) => LauncherConfig {
            username: String::new(),
            setup_done: false,
            ..LauncherConfig::default()
        },
    };
    for saved in [
        &mut cfg.java,
        &mut cfg.bg_path,
        &mut cfg.offline_skin_path,
        &mut cfg.offline_cape_path,
    ] {
        follow_move(saved);
    }
    if cfg.active_instance.is_empty() {
        if let Some(first) = cfg.instances.first() {
            cfg.active_instance = first.id.clone();
        }
    }
    cfg
}

pub fn save_config(cfg: &LauncherConfig) -> Result<(), String> {
    let root = root_dir();
    fs::create_dir_all(&root).map_err(|e| format!("Failed to create config dir: {e}"))?;
    let data =
        serde_json::to_string_pretty(cfg).map_err(|e| format!("Failed to serialize config: {e}"))?;
    fs::write(config_path(), data).map_err(|e| format!("Failed to write config: {e}"))
}
