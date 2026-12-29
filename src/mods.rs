use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use crate::config::{LAUNCHER_NAME, LAUNCHER_VERSION};

#[derive(Debug, Clone)]
pub struct ModSearchResult {
    pub id: String,
    pub title: String,
    pub description: String,
    pub downloads: u64,
    pub icon_url: Option<String>,
}

/// What the Explore tab is showing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Mod,
    ResourcePack,
    Shader,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Mod => "Mods",
            Kind::ResourcePack => "Resource Packs",
            Kind::Shader => "Shaders",
        }
    }

    pub fn folder(self) -> &'static str {
        match self {
            Kind::Mod => "mods",
            Kind::ResourcePack => "resourcepacks",
            Kind::Shader => "shaderpacks",
        }
    }

    fn extension(self) -> &'static str {
        if self == Kind::Mod {
            ".jar"
        } else {
            ".zip"
        }
    }

    fn modrinth_loaders(self) -> &'static [&'static str] {
        match self {
            Kind::Mod => &["fabric"],
            Kind::ResourcePack => &["minecraft"],
            Kind::Shader => &["iris", "optifine"],
        }
    }
}

fn http_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(format!("{LAUNCHER_NAME}/{LAUNCHER_VERSION}"))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

pub fn search_modrinth(
    query: &str,
    mc_version: &str,
    kind: Kind,
) -> Result<Vec<ModSearchResult>, String> {
    let client = http_client()?;
    let project_type = match kind {
        Kind::Mod => "mod",
        Kind::ResourcePack => "resourcepack",
        Kind::Shader => "shader",
    };
    let mut facets = vec![vec![format!("project_type:{project_type}")]];
    if kind != Kind::ResourcePack {
        // Any one of these is enough.
        let loaders = kind.modrinth_loaders();
        facets.push(loaders.iter().map(|l| format!("categories:{l}")).collect());
    }
    if !mc_version.is_empty() {
        facets.push(vec![format!("versions:{mc_version}")]);
    }
    let facets = serde_json::to_string(&facets).map_err(|e| e.to_string())?;

    let resp = client
        .get("https://api.modrinth.com/v2/search")
        .query(&[
            ("query", query),
            ("limit", "15"),
            ("facets", facets.as_str()),
        ])
        .send()
        .map_err(|e| format!("Modrinth search failed: {e}"))?;

    let val: serde_json::Value = resp
        .json()
        .map_err(|e| format!("Invalid Modrinth response: {e}"))?;

    let mut out = Vec::new();
    if let Some(hits) = val.get("hits").and_then(|v| v.as_array()) {
        for h in hits {
            out.push(ModSearchResult {
                id: h["project_id"].as_str().unwrap_or("").to_string(),
                title: h["title"].as_str().unwrap_or("Unknown").to_string(),
                description: h["description"].as_str().unwrap_or("").to_string(),
                downloads: h["downloads"].as_u64().unwrap_or(0),
                icon_url: h["icon_url"].as_str().filter(|u| !u.is_empty()).map(str::to_string),
            });
        }
    }
    Ok(out)
}

/// Downloads to a temporary file first, so a broken download is never used.
fn download(client: &reqwest::blocking::Client, url: &str, dir: &Path, filename: &str) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("Failed creating {}: {e}", dir.display()))?;
    // Only a plain file name may come from the server.
    if Path::new(filename).file_name().and_then(|n| n.to_str()) != Some(filename) {
        return Err(format!("Unsafe file name: {filename}"));
    }
    let part = dir.join(format!("{filename}.part"));
    let mut resp = client
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Failed downloading {filename}: {e}"))?;
    let saved = fs::File::create(&part)
        .and_then(|mut out| io::copy(&mut resp, &mut out))
        .and_then(|_| fs::rename(&part, dir.join(filename)));
    saved.map_err(|e| {
        let _ = fs::remove_file(&part);
        format!("Failed writing {filename}: {e}")
    })
}

fn get_json(client: &reqwest::blocking::Client, url: &str) -> Result<serde_json::Value, String> {
    client
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Modrinth request failed: {e}"))?
        .json()
        .map_err(|e| format!("Invalid Modrinth response: {e}"))
}

/// Newest release of a project for this game version.
fn newest_version(
    client: &reqwest::blocking::Client,
    project: &str,
    mc_version: &str,
    kind: Kind,
) -> Result<serde_json::Value, String> {
    let loaders = serde_json::to_string(kind.modrinth_loaders()).map_err(|e| e.to_string())?;
    let games = serde_json::to_string(&[mc_version]).map_err(|e| e.to_string())?;
    let versions: serde_json::Value = client
        .get(format!("https://api.modrinth.com/v2/project/{project}/version"))
        .query(&[("loaders", loaders), ("game_versions", games)])
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Modrinth version lookup failed: {e}"))?
        .json()
        .map_err(|e| format!("Invalid Modrinth version JSON: {e}"))?;
    versions
        .get(0)
        .cloned()
        .ok_or_else(|| format!("Nothing compatible with Minecraft {mc_version} was found."))
}

fn save_version(
    client: &reqwest::blocking::Client,
    version: &serde_json::Value,
    dir: &Path,
) -> Result<String, String> {
    let files = version["files"].as_array().ok_or("No downloadable file")?;
    let file = files
        .iter()
        .find(|f| f["primary"] == true)
        .or_else(|| files.first())
        .ok_or("No downloadable file")?;
    let url = file["url"].as_str().ok_or("Missing download URL")?;
    let filename = file["filename"].as_str().ok_or("Missing filename")?;
    download(client, url, dir, filename)?;
    Ok(filename.to_string())
}

pub fn install_modrinth(
    project_id: &str,
    mc_version: &str,
    dir: &Path,
    kind: Kind,
) -> Result<String, String> {
    let client = http_client()?;
    let version = newest_version(&client, project_id, mc_version, kind)?;
    save_version(&client, &version, dir)
}

fn is_sodium(name: &str) -> bool {
    name.starts_with("sodium-fabric") || name.starts_with("sodium-mc")
}

pub fn has_iris(mods_dir: &Path) -> bool {
    list_files(mods_dir, Kind::Mod)
        .iter()
        .any(|n| n.starts_with("iris-fabric") || n.starts_with("iris-mc"))
}

/// Shaders need the Iris mod, and Iris only works with the Sodium build it
/// names, so both are installed as a matching pair.
pub fn install_iris(mc_version: &str, mods_dir: &Path) -> Result<(), String> {
    let client = http_client()?;
    let iris = newest_version(&client, "iris", mc_version, Kind::Mod)?;
    let sodium_project = get_json(&client, "https://api.modrinth.com/v2/project/sodium")?;
    let pinned = iris["dependencies"].as_array().and_then(|deps| {
        deps.iter()
            .find(|d| d["project_id"] == sodium_project["id"])
            .and_then(|d| d["version_id"].as_str())
    });
    let sodium = match pinned {
        Some(id) => get_json(&client, &format!("https://api.modrinth.com/v2/version/{id}"))?,
        None => newest_version(&client, "sodium", mc_version, Kind::Mod)?,
    };

    let kept = save_version(&client, &sodium, mods_dir)?;
    for old in list_files(mods_dir, Kind::Mod) {
        if is_sodium(&old) && old != kept {
            let _ = fs::remove_file(mods_dir.join(old));
        }
    }
    if !has_iris(mods_dir) {
        save_version(&client, &iris, mods_dir)?;
    }
    Ok(())
}

pub fn list_files(dir: &Path, kind: Kind) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut list: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|name| name.ends_with(kind.extension()))
        .collect();
    list.sort();
    list
}

/// Shader files carry no picture, so remember the web one.
pub fn remember_icon(dir: &Path, filename: &str, url: &str) {
    let icons = dir.join(".icons");
    if fs::create_dir_all(&icons).is_ok() {
        let _ = fs::write(icons.join(format!("{filename}.txt")), url);
    }
}

pub fn remembered_icon(dir: &Path, filename: &str) -> Option<String> {
    fs::read_to_string(dir.join(".icons").join(format!("{filename}.txt"))).ok()
}
