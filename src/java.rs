use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::config::{runtimes_dir, LAUNCHER_NAME, LAUNCHER_VERSION};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Debug, Clone)]
pub struct JavaInstall {
    pub path: PathBuf,
    pub major: u32,
    pub source: String,
}

pub fn probe_java_major(java_exe: &Path) -> Option<u32> {
    if !java_exe.exists() && java_exe != Path::new("java") && java_exe != Path::new("java.exe") {
        return None;
    }
    let mut cmd = Command::new(java_exe);
    cmd.arg("-version");
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = cmd.output().ok()?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    parse_java_major(&text)
}

fn parse_java_major(output: &str) -> Option<u32> {
    for line in output.lines() {
        if let Some(start) = line.find('"') {
            if let Some(end) = line[start + 1..].find('"') {
                let ver = &line[start + 1..start + 1 + end];
                let mut parts = ver.split(['.', '_', '-', '+']);
                let first: u32 = parts.next()?.parse().ok()?;
                if first == 1 {
                    if let Some(second) = parts.next() {
                        if let Ok(m) = second.parse::<u32>() {
                            return Some(m);
                        }
                    }
                }
                return Some(first);
            }
        }
    }
    None
}

fn add_candidate(out: &mut Vec<JavaInstall>, exe: PathBuf, source: &str) {
    if out.iter().any(|j| j.path == exe) {
        return;
    }
    if let Some(major) = probe_java_major(&exe) {
        out.push(JavaInstall {
            path: exe,
            major,
            source: source.to_string(),
        });
    }
}

pub fn find_java_installations() -> Vec<JavaInstall> {
    let mut found = Vec::new();
    let exe_name = if cfg!(windows) { "java.exe" } else { "java" };

    let rt_dir = runtimes_dir();
    if let Ok(entries) = fs::read_dir(&rt_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                add_candidate(&mut found, p.join("bin").join(exe_name), "AG's Managed Runtime");
                if let Ok(sub) = fs::read_dir(&p) {
                    for s in sub.flatten() {
                        if s.path().is_dir() {
                            add_candidate(
                                &mut found,
                                s.path().join("bin").join(exe_name),
                                "AG's Managed Runtime",
                            );
                        }
                    }
                }
            }
        }
    }

    if let Ok(jh) = std::env::var("JAVA_HOME") {
        add_candidate(&mut found, PathBuf::from(jh).join("bin").join(exe_name), "JAVA_HOME");
    }

    if let Ok(path_var) = std::env::var("PATH") {
        let sep = if cfg!(windows) { ';' } else { ':' };
        for dir in path_var.split(sep) {
            if !dir.is_empty() {
                let candidate = PathBuf::from(dir).join(exe_name);
                if candidate.exists() {
                    add_candidate(&mut found, candidate, "System PATH");
                }
            }
        }
    }

    #[cfg(windows)]
    {
        let roots = [
            r"C:\Program Files\Java",
            r"C:\Program Files\Eclipse Adoptium",
            r"C:\Program Files\Microsoft",
            r"C:\Program Files\Zulu",
            r"C:\Program Files\BellSoft",
            r"C:\Program Files\Amazon Corretto",
        ];
        for r in roots {
            if let Ok(entries) = fs::read_dir(r) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        add_candidate(&mut found, p.join("bin").join(exe_name), "System JDK");
                    }
                }
            }
        }

        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            let mc_rt = PathBuf::from(local_app)
                .join(r"Packages\Microsoft.4297127D64EC6_8wekyb3d8bbwe\LocalCache\Local\runtime");
            if let Ok(entries) = fs::read_dir(mc_rt) {
                for entry in entries.flatten() {
                    let base = entry.path();
                    let direct = base
                        .join("windows-x64")
                        .join(entry.file_name())
                        .join("bin")
                        .join(exe_name);
                    add_candidate(&mut found, direct, "Minecraft Runtime");
                }
            }
        }
    }

    found.sort_by(|a, b| b.major.cmp(&a.major));
    found
}

pub fn download_temurin_jre(major: u32, log: &dyn Fn(&str)) -> Result<PathBuf, String> {
    let os = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "mac"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x64"
    };

    let url = format!(
        "https://api.adoptium.net/v3/binary/latest/{major}/ga/{os}/{arch}/jre/hotspot/normal/eclipse"
    );

    log(&format!(
        "Downloading Eclipse Temurin Java {major} runtime from Adoptium..."
    ));

    let client = reqwest::blocking::Client::builder()
        .user_agent(format!("{LAUNCHER_NAME}/{LAUNCHER_VERSION}"))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let mut resp = client
        .get(&url)
        .send()
        .map_err(|e| format!("Failed to download Java {major}: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!(
            "Adoptium returned HTTP {} for Java {major}.",
            resp.status()
        ));
    }

    let rt_base = runtimes_dir();
    let target_dir = rt_base.join(format!("temurin-{major}"));
    if target_dir.exists() {
        let _ = fs::remove_dir_all(&target_dir);
    }
    fs::create_dir_all(&target_dir).map_err(|e| format!("Failed to create runtime dir: {e}"))?;

    let zip_path = rt_base.join(format!("temurin-{major}.zip"));
    {
        let mut out =
            fs::File::create(&zip_path).map_err(|e| format!("Failed to create zip file: {e}"))?;
        io::copy(&mut resp, &mut out).map_err(|e| format!("Failed saving Java archive: {e}"))?;
    }

    log(&format!("Extracting Java {major} runtime..."));
    {
        let file =
            fs::File::open(&zip_path).map_err(|e| format!("Failed to open Java zip: {e}"))?;
        let mut archive =
            zip::ZipArchive::new(file).map_err(|e| format!("Invalid Java zip archive: {e}"))?;
        for i in 0..archive.len() {
            let mut entry = archive
                .by_index(i)
                .map_err(|e| format!("Zip entry error: {e}"))?;
            let Some(rel) = entry.enclosed_name() else {
                continue;
            };
            let dest = target_dir.join(rel);
            if entry.is_dir() {
                fs::create_dir_all(&dest).map_err(|e| format!("Dir create error: {e}"))?;
            } else {
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(|e| format!("Dir create error: {e}"))?;
                }
                let mut outfile =
                    fs::File::create(&dest).map_err(|e| format!("File create error: {e}"))?;
                io::copy(&mut entry, &mut outfile)
                    .map_err(|e| format!("Extract error: {e}"))?;
            }
        }
    }
    let _ = fs::remove_file(&zip_path);

    let exe_name = if cfg!(windows) { "java.exe" } else { "java" };
    let direct = target_dir.join("bin").join(exe_name);
    if direct.exists() {
        log(&format!("Java {major} ready at {}", direct.display()));
        return Ok(direct);
    }
    if let Ok(entries) = fs::read_dir(&target_dir) {
        for entry in entries.flatten() {
            let nested = entry.path().join("bin").join(exe_name);
            if nested.exists() {
                log(&format!("Java {major} ready at {}", nested.display()));
                return Ok(nested);
            }
        }
    }

    Err(format!(
        "Extracted Java {major}, but could not locate {exe_name}."
    ))
}

pub fn resolve_java_for_launch(
    configured_java: &str,
    required_major: u32,
    auto_download: bool,
    log: &dyn Fn(&str),
) -> Result<PathBuf, String> {
    let req_major = if required_major == 0 { 21 } else { required_major };

    // Exact version first: old Minecraft (Java 8) crashes on newer Java.
    let trimmed = configured_java.trim();
    let configured = (!trimmed.is_empty())
        .then(|| PathBuf::from(trimmed))
        .and_then(|p| probe_java_major(&p).map(|m| (p, m)));
    if let Some((p, _)) = configured.as_ref().filter(|(_, m)| *m == req_major) {
        return Ok(p.clone());
    }

    let installs = find_java_installations();
    if let Some(exact) = installs.iter().find(|j| j.major == req_major) {
        log(&format!("Using Java {}: {}", exact.major, exact.path.display()));
        return Ok(exact.path.clone());
    }
    if req_major > 8 {
        if let Some((p, _)) = configured.filter(|(_, m)| *m >= req_major) {
            return Ok(p);
        }
        // Lowest version that is new enough.
        if let Some(j) = installs.iter().rev().find(|j| j.major >= req_major) {
            log(&format!("Using Java {}: {}", j.major, j.path.display()));
            return Ok(j.path.clone());
        }
    }

    if auto_download {
        // Adoptium has no Java 16 runtime; 17 runs those versions.
        let major = if req_major == 16 { 17 } else { req_major };
        return download_temurin_jre(major, log);
    }

    Err(format!(
        "Java {req_major}+ was not found. Enable Auto-Download JDK or install Java {req_major}."
    ))
}
