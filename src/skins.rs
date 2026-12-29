use serde::Deserialize;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::{skins_dir, LAUNCHER_NAME, LAUNCHER_VERSION};

#[derive(Debug, Clone, Deserialize)]
pub struct CapeInfo {
    pub id: String,
    pub state: String,
    pub alias: String,
}

fn http_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(format!("{LAUNCHER_NAME}/{LAUNCHER_VERSION}"))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

pub fn save_offline_asset(src: &Path, kind: &str) -> Result<PathBuf, String> {
    let dir = skins_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed creating skins dir: {e}"))?;
    let dest = dir.join(format!("offline_{kind}.png"));
    fs::copy(src, &dest).map_err(|e| format!("Failed copying {kind} file: {e}"))?;
    Ok(dest)
}

pub fn fetch_msa_capes(mc_token: &str) -> Result<Vec<CapeInfo>, String> {
    let client = http_client()?;
    let resp: serde_json::Value = client
        .get("https://api.minecraftservices.com/minecraft/profile")
        .bearer_auth(mc_token)
        .send()
        .map_err(|e| format!("Profile request failed: {e}"))?
        .json()
        .map_err(|e| format!("Profile parse failed: {e}"))?;

    let capes = resp
        .get("capes")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| serde_json::from_value::<CapeInfo>(c.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    Ok(capes)
}

pub fn upload_msa_skin(mc_token: &str, png_path: &Path, variant: &str) -> Result<(), String> {
    let bytes = fs::read(png_path).map_err(|e| format!("Failed reading skin PNG: {e}"))?;
    let boundary = "----AGsLauncherBoundary7MA4YWxkTrZu0gW";
    let mut body = Vec::new();

    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"variant\"\r\n\r\n{variant}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"skin.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let client = http_client()?;
    let resp = client
        .post("https://api.minecraftservices.com/minecraft/profile/skins")
        .bearer_auth(mc_token)
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .map_err(|e| format!("Skin upload failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Minecraft API returned HTTP {}", resp.status()));
    }
    Ok(())
}

pub fn set_msa_cape(mc_token: &str, cape_id: Option<&str>) -> Result<(), String> {
    let client = http_client()?;
    let url = "https://api.minecraftservices.com/minecraft/profile/capes/active";
    let resp = match cape_id {
        Some(id) => client
            .put(url)
            .bearer_auth(mc_token)
            .json(&json!({ "capeId": id }))
            .send(),
        None => client.delete(url).bearer_auth(mc_token).send(),
    }
    .map_err(|e| format!("Cape update failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Cape API returned HTTP {}", resp.status()));
    }
    Ok(())
}
