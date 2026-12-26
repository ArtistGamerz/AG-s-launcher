use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

pub const LAUNCHER_NAME: &str = "AGsLauncher";
pub const LAUNCHER_VERSION: &str = "2.1";

pub fn root_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ags-launcher")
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
    pub active_instance: String,
    pub instances: Vec<InstanceProfile>,
    pub curseforge_api_key: String,
    pub offline_skin_path: String,
    pub offline_cape_path: String,
    pub skin_variant: String,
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
            active_instance: "default".to_string(),
            instances: vec![InstanceProfile::default()],
            curseforge_api_key: String::new(),
            offline_skin_path: String::new(),
            offline_cape_path: String::new(),
            skin_variant: "classic".to_string(),
        }
    }
}

pub fn load_config() -> LauncherConfig {
    let path = config_path();
    let mut cfg: LauncherConfig = match fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        Err(_) => LauncherConfig::default(),
    };
    if cfg.instances.is_empty() {
        cfg.instances.push(InstanceProfile::default());
    }
    if cfg.active_instance.is_empty() {
        cfg.active_instance = cfg.instances[0].id.clone();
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
