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
    pub source: String, // "Modrinth" or "CurseForge"
    pub cf_file_id: Option<u64>,
    pub icon_url: Option<String>,
}

fn http_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(format!("{LAUNCHER_NAME}/{LAUNCHER_VERSION}"))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

pub fn search_modrinth(query: &str, mc_version: &str) -> Result<Vec<ModSearchResult>, String> {
    let client = http_client()?;
    let facets = if mc_version.is_empty() {
        r#"[["categories:fabric"],["project_type:mod"]]"#.to_string()
    } else {
        format!(r#"[["categories:fabric"],["versions:{mc_version}"],["project_type:mod"]]"#)
    };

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
                source: "Modrinth".to_string(),
                cf_file_id: None,
                icon_url: h["icon_url"].as_str().filter(|u| !u.is_empty()).map(str::to_string),
            });
        }
    }
    Ok(out)
}

pub fn install_modrinth_mod(
    project_id: &str,
    mc_version: &str,
    mods_dir: &Path,
) -> Result<String, String> {
    let client = http_client()?;
    let url = if mc_version.is_empty() {
        format!("https://api.modrinth.com/v2/project/{project_id}/version?loaders=%5B%22fabric%22%5D")
    } else {
        format!(
            "https://api.modrinth.com/v2/project/{project_id}/version?loaders=%5B%22fabric%22%5D&game_versions=%5B%22{mc_version}%22%5D"
        )
    };

    let versions: serde_json::Value = client
        .get(&url)
        .send()
        .map_err(|e| format!("Modrinth version lookup failed: {e}"))?
        .json()
        .map_err(|e| format!("Invalid Modrinth version JSON: {e}"))?;

    let first = versions
        .as_array()
        .and_then(|a| a.first())
        .ok_or_else(|| format!("No compatible Fabric version found for {mc_version}"))?;

    let file_obj = first
        .pointer("/files/0")
        .ok_or("No downloadable file in Modrinth version")?;
    let dl_url = file_obj["url"].as_str().ok_or("Missing download URL")?;
    let filename = file_obj["filename"].as_str().ok_or("Missing filename")?;

    fs::create_dir_all(mods_dir).map_err(|e| format!("Failed creating mods dir: {e}"))?;
    let dest = mods_dir.join(filename);
    let mut resp = client
        .get(dl_url)
        .send()
        .map_err(|e| format!("Failed downloading {filename}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {} downloading {filename}", resp.status()));
    }
    let mut out =
        fs::File::create(&dest).map_err(|e| format!("Failed creating {}: {e}", dest.display()))?;
    io::copy(&mut resp, &mut out).map_err(|e| format!("Failed writing {filename}: {e}"))?;
    Ok(filename.to_string())
}

pub fn search_curseforge(
    query: &str,
    mc_version: &str,
    api_key: &str,
) -> Result<Vec<ModSearchResult>, String> {
    if api_key.trim().is_empty() {
        return Err("CurseForge requires an API key (set it in Settings).".to_string());
    }
    let client = http_client()?;
    let mut req = client
        .get("https://api.curseforge.com/v1/mods/search")
        .header("x-api-key", api_key.trim())
        .query(&[
            ("gameId", "432"),
            ("classId", "6"),
            ("modLoaderType", "4"), // Fabric
            ("searchFilter", query),
            ("pageSize", "15"),
        ]);
    if !mc_version.is_empty() {
        req = req.query(&[("gameVersion", mc_version)]);
    }

    let resp = req
        .send()
        .map_err(|e| format!("CurseForge search failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("CurseForge returned HTTP {}", resp.status()));
    }
    let val: serde_json::Value = resp
        .json()
        .map_err(|e| format!("Invalid CurseForge response: {e}"))?;

    let mut out = Vec::new();
    if let Some(data) = val.get("data").and_then(|v| v.as_array()) {
        for m in data {
            let id = m["id"].as_u64().unwrap_or(0).to_string();
            let cf_file_id = m
                .pointer("/latestFilesIndexes/0/fileId")
                .and_then(|v| v.as_u64());
            out.push(ModSearchResult {
                id,
                title: m["name"].as_str().unwrap_or("Unknown").to_string(),
                description: m["summary"].as_str().unwrap_or("").to_string(),
                downloads: m["downloadCount"].as_u64().unwrap_or(0),
                source: "CurseForge".to_string(),
                cf_file_id,
                icon_url: m["logo"]["thumbnailUrl"].as_str().map(str::to_string),
            });
        }
    }
    Ok(out)
}

pub fn install_curseforge_mod(
    mod_id: &str,
    file_id: u64,
    api_key: &str,
    mods_dir: &Path,
) -> Result<String, String> {
    let client = http_client()?;
    let url = format!("https://api.curseforge.com/v1/mods/{mod_id}/files/{file_id}");
    let val: serde_json::Value = client
        .get(&url)
        .header("x-api-key", api_key.trim())
        .send()
        .map_err(|e| format!("CurseForge file lookup failed: {e}"))?
        .json()
        .map_err(|e| format!("Invalid CurseForge file JSON: {e}"))?;

    let dl_url = val
        .pointer("/data/downloadUrl")
        .and_then(|v| v.as_str())
        .ok_or("CurseForge mod author disabled third-party downloads for this file.")?;
    let filename = val
        .pointer("/data/fileName")
        .and_then(|v| v.as_str())
        .unwrap_or("mod.jar");

    fs::create_dir_all(mods_dir).map_err(|e| format!("Failed creating mods dir: {e}"))?;
    let dest = mods_dir.join(filename);
    let mut resp = client
        .get(dl_url)
        .send()
        .map_err(|e| format!("Failed downloading {filename}: {e}"))?;
    let mut out =
        fs::File::create(&dest).map_err(|e| format!("Failed creating {}: {e}", dest.display()))?;
    io::copy(&mut resp, &mut out).map_err(|e| format!("Failed writing {filename}: {e}"))?;
    Ok(filename.to_string())
}

pub fn list_installed_mods(mods_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(mods_dir) else {
        return Vec::new();
    };
    let mut list: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".jar") {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    list.sort();
    list
}
