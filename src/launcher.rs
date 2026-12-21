use regex::Regex;
use serde::Deserialize;
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::auth::AuthProfile;
use crate::config::{
    assets_dir, game_dir, libraries_dir, versions_dir, LAUNCHER_NAME, LAUNCHER_VERSION,
};
use crate::fabric::FabricProfile;

pub const MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const ASSET_URL: &str = "https://resources.download.minecraft.net/";

#[derive(Debug, Clone, Deserialize)]
pub struct LatestVersions {
    pub release: String,
    #[allow(dead_code)]
    pub snapshot: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VersionSummary {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VersionManifest {
    pub latest: LatestVersions,
    pub versions: Vec<VersionSummary>,
}

fn os_name() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    }
}

fn is_64bit() -> bool {
    cfg!(target_pointer_width = "64")
}

fn http_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(format!("{LAUNCHER_NAME}/{LAUNCHER_VERSION}"))
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

pub fn fetch_manifest() -> Result<VersionManifest, String> {
    let client = http_client()?;
    client
        .get(MANIFEST_URL)
        .send()
        .map_err(|e| format!("Failed to reach Mojang servers: {e}"))?
        .json::<VersionManifest>()
        .map_err(|e| format!("Failed to parse version manifest: {e}"))
}

fn sha1_of(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha1::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn download_file(
    client: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
) -> Result<(), String> {
    if dest.exists() {
        if let Some(sha) = expected_sha1 {
            if let Ok(actual) = sha1_of(dest) {
                if actual == sha {
                    return Ok(());
                }
            }
        } else {
            return Ok(());
        }
    }

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
    }

    let tmp = dest.with_extension("part");
    let mut last_err = String::new();

    for _ in 0..3 {
        match client.get(url).send() {
            Ok(mut resp) => {
                if !resp.status().is_success() {
                    last_err = format!("HTTP {} for {url}", resp.status());
                    continue;
                }
                match fs::File::create(&tmp) {
                    Ok(mut out) => {
                        if let Err(e) = io::copy(&mut resp, &mut out) {
                            last_err = format!("Write error: {e}");
                            continue;
                        }
                    }
                    Err(e) => {
                        last_err = format!("Create tmp failed: {e}");
                        continue;
                    }
                }
                if let Some(sha) = expected_sha1 {
                    match sha1_of(&tmp) {
                        Ok(actual) if actual == sha => {}
                        Ok(_) => {
                            last_err = format!("SHA-1 mismatch for {url}");
                            continue;
                        }
                        Err(e) => {
                            last_err = format!("SHA-1 read error: {e}");
                            continue;
                        }
                    }
                }
                if let Err(e) = fs::rename(&tmp, dest) {
                    let _ = fs::remove_file(dest);
                    fs::rename(&tmp, dest).map_err(|_| format!("Rename failed: {e}"))?;
                }
                return Ok(());
            }
            Err(e) => {
                last_err = format!("{e}");
            }
        }
    }

    Err(format!("Failed to download {url}: {last_err}"))
}

pub fn rules_allow(rules: Option<&serde_json::Value>) -> bool {
    let Some(arr) = rules.and_then(|v| v.as_array()) else {
        return true;
    };
    if arr.is_empty() {
        return true;
    }

    let mut allowed = false;
    for rule in arr {
        let mut matches = true;
        if let Some(os_obj) = rule.get("os").and_then(|v| v.as_object()) {
            if let Some(name) = os_obj.get("name").and_then(|v| v.as_str()) {
                if name != os_name() {
                    matches = false;
                }
            }
            if let Some(arch) = os_obj.get("arch").and_then(|v| v.as_str()) {
                if arch == "x86" && is_64bit() {
                    matches = false;
                }
            }
        }
        if let Some(features) = rule.get("features").and_then(|v| v.as_object()) {
            if !features.is_empty() {
                // We don't enable custom resolution/demo/quick-play feature flags
                for (_, val) in features {
                    if val.as_bool() == Some(true) {
                        matches = false;
                    }
                }
            }
        }
        if matches {
            allowed = rule.get("action").and_then(|v| v.as_str()) == Some("allow");
        }
    }
    allowed
}

pub struct InstalledVersion {
    pub version_json: serde_json::Value,
    pub classpath: Vec<String>,
    pub natives_dir: PathBuf,
    pub required_java_major: u32,
}

pub fn resolve_version_json(
    version_id: &str,
    manifest: &VersionManifest,
    log: &dyn Fn(&str),
) -> Result<serde_json::Value, String> {
    let entry = manifest
        .versions
        .iter()
        .find(|v| v.id == version_id)
        .ok_or_else(|| format!("Unknown version {version_id}"))?;

    let vdir = versions_dir().join(version_id);
    let vjson_path = vdir.join(format!("{version_id}.json"));
    if vjson_path.exists() {
        let raw = fs::read_to_string(&vjson_path)
            .map_err(|e| format!("Failed reading version JSON: {e}"))?;
        serde_json::from_str(&raw).map_err(|e| format!("Invalid version JSON: {e}"))
    } else {
        log(&format!("Fetching metadata for {version_id}..."));
        let client = http_client()?;
        let raw = client
            .get(&entry.url)
            .send()
            .map_err(|e| format!("Failed fetching version JSON: {e}"))?
            .text()
            .map_err(|e| format!("Failed reading version JSON body: {e}"))?;
        fs::create_dir_all(&vdir).map_err(|e| format!("mkdir failed: {e}"))?;
        fs::write(&vjson_path, &raw).map_err(|e| format!("Failed caching version JSON: {e}"))?;
        serde_json::from_str(&raw).map_err(|e| format!("Invalid version JSON: {e}"))
    }
}

pub fn install_version(
    version_id: &str,
    vj: serde_json::Value,
    log: &dyn Fn(&str),
    progress: &(dyn Fn(usize, usize) + Sync),
) -> Result<InstalledVersion, String> {
    let client = http_client()?;
    let vdir = versions_dir().join(version_id);
    let lib_dir = libraries_dir();
    let ast_dir = assets_dir();

    // 1. Client jar
    let client_dl = vj
        .pointer("/downloads/client")
        .ok_or("Missing client download info in version JSON")?;
    let client_url = client_dl["url"].as_str().ok_or("Missing client url")?;
    let client_sha = client_dl["sha1"].as_str();
    let client_jar = vdir.join(format!("{version_id}.jar"));
    log("Checking client jar...");
    download_file(&client, client_url, &client_jar, client_sha)?;

    // 2. Libraries
    struct DownloadJob {
        url: String,
        dest: PathBuf,
        sha1: Option<String>,
    }

    let mut jobs: Vec<DownloadJob> = Vec::new();
    let mut natives_jars: Vec<(PathBuf, Vec<String>)> = Vec::new();
    let mut classpath: Vec<String> = Vec::new();

    if let Some(libs) = vj.get("libraries").and_then(|v| v.as_array()) {
        for lib in libs {
            if !rules_allow(lib.get("rules")) {
                continue;
            }
            if let Some(art) = lib.pointer("/downloads/artifact") {
                if let (Some(path), Some(url)) = (art["path"].as_str(), art["url"].as_str()) {
                    let dest = lib_dir.join(path);
                    jobs.push(DownloadJob {
                        url: url.to_string(),
                        dest: dest.clone(),
                        sha1: art["sha1"].as_str().map(str::to_string),
                    });
                    classpath.push(dest.to_string_lossy().to_string());
                }
            }
            if let Some(nat) = lib.get("natives").and_then(|v| v.as_object()) {
                if let Some(tmpl) = nat.get(os_name()).and_then(|v| v.as_str()) {
                    let arch = if is_64bit() { "64" } else { "32" };
                    let key = tmpl.replace("${arch}", arch);
                    if let Some(cl) = lib.pointer(&format!("/downloads/classifiers/{key}")) {
                        if let (Some(path), Some(url)) = (cl["path"].as_str(), cl["url"].as_str()) {
                            let dest = lib_dir.join(path);
                            jobs.push(DownloadJob {
                                url: url.to_string(),
                                dest: dest.clone(),
                                sha1: cl["sha1"].as_str().map(str::to_string),
                            });
                            let excludes = lib
                                .pointer("/extract/exclude")
                                .and_then(|v| v.as_array())
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|x| x.as_str().map(str::to_string))
                                        .collect()
                                })
                                .unwrap_or_default();
                            natives_jars.push((dest, excludes));
                        }
                    }
                }
            }
        }
    }

    // 3. Asset index & objects
    let ai = vj.get("assetIndex").ok_or("Missing assetIndex")?;
    let ai_id = ai["id"].as_str().ok_or("Missing assetIndex id")?;
    let ai_url = ai["url"].as_str().ok_or("Missing assetIndex url")?;
    let ai_sha = ai["sha1"].as_str();
    let idx_path = ast_dir.join("indexes").join(format!("{ai_id}.json"));
    download_file(&client, ai_url, &idx_path, ai_sha)?;

    let idx_raw =
        fs::read_to_string(&idx_path).map_err(|e| format!("Failed reading asset index: {e}"))?;
    let idx_json: serde_json::Value =
        serde_json::from_str(&idx_raw).map_err(|e| format!("Invalid asset index: {e}"))?;

    if let Some(objs) = idx_json.get("objects").and_then(|v| v.as_object()) {
        let mut seen = HashSet::new();
        for info in objs.values() {
            if let Some(h) = info.get("hash").and_then(|v| v.as_str()) {
                if seen.insert(h.to_string()) {
                    let prefix = &h[..2.min(h.len())];
                    jobs.push(DownloadJob {
                        url: format!("{ASSET_URL}{prefix}/{h}"),
                        dest: ast_dir.join("objects").join(prefix).join(h),
                        sha1: Some(h.to_string()),
                    });
                }
            }
        }
    }

    // 4. Concurrent downloads
    let total = jobs.len();
    log(&format!(
        "Verifying / downloading {total} files (cached files are skipped)..."
    ));
    progress(0, total.max(1));

    let jobs = Arc::new(jobs);
    let next_idx = Arc::new(AtomicUsize::new(0));
    let done_count = Arc::new(AtomicUsize::new(0));
    let first_err: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));

    let workers = 16.min(total.max(1));
    thread::scope(|s| {
        for _ in 0..workers {
            let jobs = Arc::clone(&jobs);
            let next_idx = Arc::clone(&next_idx);
            let done_count = Arc::clone(&done_count);
            let first_err = Arc::clone(&first_err);
            let client = client.clone();

            s.spawn(move || loop {
                if first_err.lock().unwrap().is_some() {
                    break;
                }
                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                if idx >= jobs.len() {
                    break;
                }
                let job = &jobs[idx];
                if let Err(e) =
                    download_file(&client, &job.url, &job.dest, job.sha1.as_deref())
                {
                    let mut err = first_err.lock().unwrap();
                    if err.is_none() {
                        *err = Some(e);
                    }
                    break;
                }
                let done = done_count.fetch_add(1, Ordering::Relaxed) + 1;
                if done % 25 == 0 || done == total {
                    progress(done, total);
                }
            });
        }
    });

    if let Some(err) = first_err.lock().unwrap().take() {
        return Err(err);
    }

    // 5. Extract legacy natives
    let natives_dir = vdir.join("natives");
    if !natives_jars.is_empty() {
        if natives_dir.exists() {
            let _ = fs::remove_dir_all(&natives_dir);
        }
        fs::create_dir_all(&natives_dir).map_err(|e| format!("Failed creating natives dir: {e}"))?;
        for (jar, excludes) in natives_jars {
            let f = fs::File::open(&jar)
                .map_err(|e| format!("Failed opening native jar {}: {e}", jar.display()))?;
            let mut archive =
                zip::ZipArchive::new(f).map_err(|e| format!("Invalid native jar: {e}"))?;
            for i in 0..archive.len() {
                let mut entry = archive.by_index(i).map_err(|e| format!("Zip error: {e}"))?;
                let name = entry.name().to_string();
                if name.ends_with('/') || excludes.iter().any(|ex| name.starts_with(ex)) {
                    continue;
                }
                let Some(rel) = entry.enclosed_name() else {
                    continue;
                };
                let out_path = natives_dir.join(rel);
                if let Some(parent) = out_path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let mut out_file =
                    fs::File::create(&out_path).map_err(|e| format!("Extract error: {e}"))?;
                io::copy(&mut entry, &mut out_file)
                    .map_err(|e| format!("Extract copy error: {e}"))?;
            }
        }
    } else {
        fs::create_dir_all(&natives_dir).map_err(|e| format!("mkdir failed: {e}"))?;
    }

    classpath.push(client_jar.to_string_lossy().to_string());
    let required_java_major = vj
        .pointer("/javaVersion/majorVersion")
        .and_then(|v| v.as_u64())
        .unwrap_or(8) as u32;

    Ok(InstalledVersion {
        version_json: vj,
        classpath,
        natives_dir,
        required_java_major,
    })
}

pub fn build_launch_args(
    installed: &InstalledVersion,
    version_id: &str,
    auth: &AuthProfile,
    ram_mb: u32,
    fabric: Option<&FabricProfile>,
    max_fps_jvm: bool,
) -> Result<Vec<String>, String> {
    let sep = if cfg!(windows) { ";" } else { ":" };
    let vj = &installed.version_json;
    let ast_root = assets_dir();
    let g_dir = game_dir();
    let lib_dir = libraries_dir();

    let asset_index_id = vj
        .pointer("/assetIndex/id")
        .and_then(|v| v.as_str())
        .unwrap_or("legacy");
    let version_type = vj.get("type").and_then(|v| v.as_str()).unwrap_or("release");
    let main_class = fabric
        .map(|f| f.main_class.as_str())
        .or_else(|| vj.get("mainClass").and_then(|v| v.as_str()))
        .ok_or("Missing mainClass in version JSON")?;

    let mut full_classpath = installed.classpath.clone();
    if let Some(fab) = fabric {
        for lib in &fab.libraries {
            if !full_classpath.contains(lib) {
                full_classpath.push(lib.clone());
            }
        }
    }

    let mut subs = HashMap::new();
    subs.insert("auth_player_name", auth.name.clone());
    subs.insert("version_name", version_id.to_string());
    subs.insert("game_directory", g_dir.to_string_lossy().to_string());
    subs.insert("assets_root", ast_root.to_string_lossy().to_string());
    subs.insert("game_assets", ast_root.to_string_lossy().to_string());
    subs.insert("assets_index_name", asset_index_id.to_string());
    subs.insert("auth_uuid", auth.uuid.clone());
    subs.insert("auth_access_token", auth.token.clone());
    subs.insert("auth_session", auth.token.clone());
    subs.insert("clientid", "0".to_string());
    subs.insert("auth_xuid", "0".to_string());
    subs.insert("user_type", auth.user_type.clone());
    subs.insert("user_properties", "{}".to_string());
    subs.insert("version_type", version_type.to_string());
    subs.insert(
        "natives_directory",
        installed.natives_dir.to_string_lossy().to_string(),
    );
    subs.insert("launcher_name", LAUNCHER_NAME.to_string());
    subs.insert("launcher_version", LAUNCHER_VERSION.to_string());
    subs.insert("classpath", full_classpath.join(sep));
    subs.insert("library_directory", lib_dir.to_string_lossy().to_string());
    subs.insert("classpath_separator", sep.to_string());

    let re = Regex::new(r"\$\{(\w+)\}").unwrap();
    let sub = |s: &str| -> String {
        re.replace_all(s, |caps: &regex::Captures| {
            subs.get(&caps[1]).cloned().unwrap_or_default()
        })
        .to_string()
    };

    let flatten = |arr: &[serde_json::Value]| -> Vec<String> {
        let mut out = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                out.push(sub(s));
            } else if rules_allow(item.get("rules")) {
                if let Some(val) = item.get("value") {
                    if let Some(s) = val.as_str() {
                        out.push(sub(s));
                    } else if let Some(list) = val.as_array() {
                        for x in list {
                            if let Some(s) = x.as_str() {
                                out.push(sub(s));
                            }
                        }
                    }
                }
            }
        }
        out
    };

    let (jvm_args, game_args) = if let Some(args_obj) = vj.get("arguments") {
        let jvm = args_obj
            .get("jvm")
            .and_then(|v| v.as_array())
            .map(|a| flatten(a))
            .unwrap_or_default();
        let game = args_obj
            .get("game")
            .and_then(|v| v.as_array())
            .map(|a| flatten(a))
            .unwrap_or_default();
        (jvm, game)
    } else {
        let mc_args = vj
            .get("minecraftArguments")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let jvm = vec![
            format!("-Djava.library.path={}", installed.natives_dir.display()),
            "-cp".to_string(),
            full_classpath.join(sep),
        ];
        let game = mc_args.split_whitespace().map(sub).collect();
        (jvm, game)
    };

    let mut cmd = Vec::new();
    cmd.push(format!("-Xmx{ram_mb}M"));
    cmd.push(format!("-Xms{}M", ram_mb.min(512)));
    if max_fps_jvm {
        for flag in [
            "-XX:+UseG1GC",
            "-XX:+ParallelRefProcEnabled",
            "-XX:MaxGCPauseMillis=200",
            "-XX:+UnlockExperimentalVMOptions",
            "-XX:+DisableExplicitGC",
            "-XX:+AlwaysPreTouch",
            "-XX:G1NewSizePercent=30",
            "-XX:G1MaxNewSizePercent=40",
            "-XX:G1HeapRegionSize=8M",
            "-XX:G1ReservePercent=20",
            "-XX:G1HeapWastePercent=5",
            "-XX:G1MixedGCCountTarget=4",
            "-XX:InitiatingHeapOccupancyPercent=15",
            "-XX:G1MixedGCLiveThresholdPercent=90",
            "-XX:G1RSetUpdatingPauseTimePercent=5",
            "-XX:SurvivorRatio=32",
            "-XX:+PerfDisableSharedMem",
            "-XX:MaxTenuringThreshold=1",
        ] {
            cmd.push(flag.to_string());
        }
    }
    cmd.extend(jvm_args);
    if let Some(fab) = fabric {
        for a in &fab.jvm_args {
            cmd.push(sub(a));
        }
    }
    cmd.push(main_class.to_string());
    cmd.extend(game_args);
    if let Some(fab) = fabric {
        for a in &fab.game_args {
            cmd.push(sub(a));
        }
    }
    Ok(cmd)
}
