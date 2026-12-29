use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::{libraries_dir, LAUNCHER_NAME, LAUNCHER_VERSION};

pub struct FabricProfile {
    pub main_class: String,
    pub libraries: Vec<String>,
    pub jvm_args: Vec<String>,
    pub game_args: Vec<String>,
}

fn http_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(format!("{LAUNCHER_NAME}/{LAUNCHER_VERSION}"))
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

fn maven_to_path(coord: &str) -> Option<(String, PathBuf)> {
    let parts: Vec<&str> = coord.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let group = parts[0].replace('.', "/");
    let artifact = parts[1];
    let version = parts[2];
    let rel = format!("{group}/{artifact}/{version}/{artifact}-{version}.jar");
    let dest = libraries_dir().join(&rel);
    Some((rel, dest))
}

pub fn install_fabric(mc_version: &str, log: &dyn Fn(&str)) -> Result<FabricProfile, String> {
    let client = http_client()?;
    log(&format!("Checking Fabric Loader for Minecraft {mc_version}..."));

    let loaders_url = format!("https://meta.fabricmc.net/v2/versions/loader/{mc_version}");
    let loaders: serde_json::Value = client
        .get(&loaders_url)
        .send()
        .map_err(|e| format!("Fabric Meta request failed: {e}"))?
        .json()
        .map_err(|e| format!("Invalid Fabric Meta response: {e}"))?;

    let arr = loaders
        .as_array()
        .ok_or_else(|| format!("Fabric does not support Minecraft {mc_version}"))?;
    if arr.is_empty() {
        return Err(format!("No Fabric Loader found for Minecraft {mc_version}."));
    }

    let chosen = arr
        .iter()
        .find(|x| x.pointer("/loader/stable").and_then(|v| v.as_bool()) == Some(true))
        .unwrap_or(&arr[0]);

    let loader_ver = chosen
        .pointer("/loader/version")
        .and_then(|v| v.as_str())
        .ok_or("Missing Fabric loader version")?;

    log(&format!("Using Fabric Loader {loader_ver}"));
    let prof_url =
        format!("https://meta.fabricmc.net/v2/versions/loader/{mc_version}/{loader_ver}/profile/json");
    let prof: serde_json::Value = client
        .get(&prof_url)
        .send()
        .map_err(|e| format!("Fabric profile request failed: {e}"))?
        .json()
        .map_err(|e| format!("Invalid Fabric profile JSON: {e}"))?;

    let main_class = prof
        .get("mainClass")
        .and_then(|v| v.as_str())
        .unwrap_or("net.fabricmc.loader.impl.launch.knot.KnotClient")
        .to_string();

    let mut lib_paths = Vec::new();
    if let Some(libs) = prof.get("libraries").and_then(|v| v.as_array()) {
        for lib in libs {
            let Some(name) = lib.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let base_url = lib
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("https://maven.fabricmc.net/");
            let Some((rel, dest)) = maven_to_path(name) else {
                continue;
            };
            if !dest.exists() {
                if let Some(parent) = dest.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let url = format!("{}/{}", base_url.trim_end_matches('/'), rel);
                let mut resp = client
                    .get(&url)
                    .send()
                    .map_err(|e| format!("Failed downloading Fabric lib {name}: {e}"))?;
                if !resp.status().is_success() {
                    return Err(format!("HTTP {} downloading Fabric lib {name}", resp.status()));
                }
                let mut out = fs::File::create(&dest)
                    .map_err(|e| format!("Failed creating {}: {e}", dest.display()))?;
                io::copy(&mut resp, &mut out)
                    .map_err(|e| format!("Failed writing {}: {e}", dest.display()))?;
            }
            lib_paths.push(dest.to_string_lossy().to_string());
        }
    }

    let extract_str_arr = |ptr: &str| -> Vec<String> {
        prof.pointer(ptr)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };

    Ok(FabricProfile {
        main_class,
        libraries: lib_paths,
        jvm_args: extract_str_arr("/arguments/jvm"),
        game_args: extract_str_arr("/arguments/game"),
    })
}

pub fn install_fps_mods(mc_version: &str, game_dir: &Path, log: &dyn Fn(&str)) -> Result<(), String> {
    let client = http_client()?;
    let mods_dir = game_dir.join("mods");
    fs::create_dir_all(&mods_dir).map_err(|e| format!("Failed creating mods dir: {e}"))?;

    let slugs = ["fabric-api", "sodium", "lithium", "ferrite-core", "entityculling"];
    log(&format!("Checking FPS optimization mods for {mc_version}..."));

    // Remembers which jar we installed for each mod, so old ones get removed.
    let record = mods_dir.join(".ags-fps-mods.json");
    let mut ours: std::collections::HashMap<String, String> = fs::read_to_string(&record)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();

    for slug in slugs {
        let url = format!(
            "https://api.modrinth.com/v2/project/{slug}/version?loaders=%5B%22fabric%22%5D&game_versions=%5B%22{mc_version}%22%5D"
        );
        let Ok(resp) = client.get(&url).send() else {
            log(&format!("Skipping {slug} (Modrinth unreachable)."));
            continue;
        };
        let Ok(versions) = resp.json::<serde_json::Value>() else {
            continue;
        };
        let Some(first) = versions.as_array().and_then(|a| a.first()) else {
            log(&format!("No {slug} release for {mc_version}, skipping."));
            continue;
        };
        let Some(file_obj) = first.pointer("/files/0") else {
            continue;
        };
        let (Some(dl_url), Some(filename)) = (
            file_obj.get("url").and_then(|v| v.as_str()),
            file_obj.get("filename").and_then(|v| v.as_str()),
        ) else {
            continue;
        };

        let dest = mods_dir.join(filename);
        if !dest.exists() {
            log(&format!("Downloading FPS mod: {filename}..."));
            let part = dest.with_extension("part");
            let saved = client.get(dl_url).send().is_ok_and(|mut r| {
                r.status().is_success()
                    && fs::File::create(&part).is_ok_and(|mut out| io::copy(&mut r, &mut out).is_ok())
            });
            if !saved || fs::rename(&part, &dest).is_err() {
                log(&format!("Could not download {filename}."));
                continue;
            }
        }
        if let Some(old) = ours.insert(slug.to_string(), filename.to_string()) {
            if old != filename {
                let _ = fs::remove_file(mods_dir.join(old));
            }
        }
    }
    if let Ok(raw) = serde_json::to_string(&ours) {
        let _ = fs::write(&record, raw);
    }
    Ok(())
}
