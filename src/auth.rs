use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{LAUNCHER_NAME, LAUNCHER_VERSION};

const MS_BASE: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0";
const MS_SCOPE: &str = "XboxLive.signin offline_access";

#[derive(Debug, Clone)]
pub struct AuthProfile {
    pub name: String,
    pub uuid: String,
    pub token: String,
    pub user_type: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default = "default_expires")]
    pub expires_in: u64,
    #[serde(default = "default_interval")]
    pub interval: u64,
}

fn default_expires() -> u64 {
    900
}
fn default_interval() -> u64 {
    5
}

#[derive(Debug, Clone, Deserialize)]
pub struct MsTokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
}

pub fn offline_uuid(name: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(format!("OfflinePlayer:{name}").as_bytes());
    let mut bytes: [u8; 16] = hasher.finalize().into();
    bytes[6] = (bytes[6] & 0x0F) | 0x30;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

pub fn offline_profile(name: &str) -> AuthProfile {
    AuthProfile {
        name: name.to_string(),
        uuid: offline_uuid(name),
        token: "0".to_string(),
        user_type: "legacy".to_string(),
    }
}

fn http_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(format!("{LAUNCHER_NAME}/{LAUNCHER_VERSION}"))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

pub fn ms_start_device_login(client_id: &str) -> Result<DeviceCodeResponse, String> {
    let client = http_client()?;
    let resp = client
        .post(format!("{MS_BASE}/devicecode"))
        .form(&[("client_id", client_id), ("scope", MS_SCOPE)])
        .send()
        .map_err(|e| format!("Device login request failed: {e}"))?;

    let val: serde_json::Value = resp
        .json()
        .map_err(|e| format!("Invalid device login response: {e}"))?;

    if val.get("device_code").is_none() {
        let err = val
            .get("error_description")
            .and_then(|v| v.as_str())
            .unwrap_or("Failed to start Microsoft device login");
        return Err(err.to_string());
    }

    serde_json::from_value(val).map_err(|e| format!("Failed to parse device code: {e}"))
}

pub fn ms_poll_device_login(
    client_id: &str,
    dc: &DeviceCodeResponse,
    cancelled: &Arc<AtomicBool>,
) -> Result<MsTokenResponse, String> {
    let client = http_client()?;
    let deadline = Instant::now() + Duration::from_secs(dc.expires_in);
    let mut interval = dc.interval.max(2);

    while Instant::now() < deadline && !cancelled.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_secs(interval));
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let resp = client
            .post(format!("{MS_BASE}/token"))
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", client_id),
                ("device_code", &dc.device_code),
            ])
            .send()
            .map_err(|e| format!("Token poll failed: {e}"))?;

        let val: serde_json::Value = resp
            .json()
            .map_err(|e| format!("Invalid token poll response: {e}"))?;

        if val.get("access_token").is_some() {
            return serde_json::from_value(val)
                .map_err(|e| format!("Failed to parse MS token: {e}"));
        }

        match val.get("error").and_then(|v| v.as_str()) {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval += 5;
                continue;
            }
            _ => {
                let desc = val
                    .get("error_description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Microsoft sign-in failed");
                return Err(desc.to_string());
            }
        }
    }

    Err("Login timed out or was cancelled.".to_string())
}

pub fn ms_refresh(client_id: &str, refresh_token: &str) -> Result<MsTokenResponse, String> {
    let client = http_client()?;
    let resp = client
        .post(format!("{MS_BASE}/token"))
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", refresh_token),
            ("scope", MS_SCOPE),
        ])
        .send()
        .map_err(|e| format!("Token refresh failed: {e}"))?;

    let val: serde_json::Value = resp
        .json()
        .map_err(|e| format!("Invalid refresh response: {e}"))?;

    if val.get("access_token").is_none() {
        let desc = val
            .get("error_description")
            .and_then(|v| v.as_str())
            .unwrap_or("Session expired, please sign in again.");
        return Err(desc.to_string());
    }

    serde_json::from_value(val).map_err(|e| format!("Failed to parse refreshed token: {e}"))
}

pub fn minecraft_login(ms_access_token: &str) -> Result<AuthProfile, String> {
    let client = http_client()?;

    // 1. Xbox Live
    let xbl: serde_json::Value = client
        .post("https://user.auth.xboxlive.com/user/authenticate")
        .json(&json!({
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": format!("d={ms_access_token}")
            },
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT"
        }))
        .send()
        .map_err(|e| format!("Xbox Live request failed: {e}"))?
        .json()
        .map_err(|e| format!("Xbox Live response parse failed: {e}"))?;

    let xbl_token = xbl
        .get("Token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("Xbox Live auth failed: {xbl}"))?;
    let uhs = xbl
        .pointer("/DisplayClaims/xui/0/uhs")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing Xbox user hash (uhs)".to_string())?;

    // 2. XSTS
    let xsts: serde_json::Value = client
        .post("https://xsts.auth.xboxlive.com/xsts/authorize")
        .json(&json!({
            "Properties": {
                "SandboxId": "RETAIL",
                "UserTokens": [xbl_token]
            },
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT"
        }))
        .send()
        .map_err(|e| format!("XSTS request failed: {e}"))?
        .json()
        .map_err(|e| format!("XSTS response parse failed: {e}"))?;

    if let Some(xerr) = xsts.get("XErr").and_then(|v| v.as_u64()) {
        if xerr == 2148916233 {
            return Err("This Microsoft account has no Xbox profile. Sign in once at xbox.com to create one.".to_string());
        }
        if xerr == 2148916238 {
            return Err("This is a child account; add it to a Microsoft Family first.".to_string());
        }
    }
    let xsts_token = xsts
        .get("Token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("XSTS auth failed: {xsts}"))?;

    // 3. Minecraft token
    let mc: serde_json::Value = client
        .post("https://api.minecraftservices.com/authentication/login_with_xbox")
        .json(&json!({
            "identityToken": format!("XBL3.0 x={uhs};{xsts_token}")
        }))
        .send()
        .map_err(|e| format!("Minecraft login request failed: {e}"))?
        .json()
        .map_err(|e| format!("Minecraft login parse failed: {e}"))?;

    let mc_token = mc
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("Minecraft auth failed: {mc}"))?;

    // 4. Profile
    let prof_resp = client
        .get("https://api.minecraftservices.com/minecraft/profile")
        .bearer_auth(mc_token)
        .send()
        .map_err(|e| format!("Profile request failed: {e}"))?;

    if prof_resp.status().as_u16() == 404 {
        return Err("This account doesn't own Minecraft: Java Edition.".to_string());
    }
    let prof: serde_json::Value = prof_resp
        .json()
        .map_err(|e| format!("Profile parse failed: {e}"))?;

    let name = prof
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing Minecraft profile name".to_string())?;
    let uuid = prof
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing Minecraft profile UUID".to_string())?;

    Ok(AuthProfile {
        name: name.to_string(),
        uuid: uuid.to_string(),
        token: mc_token.to_string(),
        user_type: "msa".to_string(),
    })
}
