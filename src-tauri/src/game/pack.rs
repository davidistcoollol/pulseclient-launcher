//! The PulseClient packs that come with the launcher (Modrinth format, built into the exe).

use super::download::{self, Job};
use super::mods;
use reqwest::Client;
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub enum Loader {
    /// Fabric version; the library list comes from meta.fabricmc.net
    Fabric(&'static str),
    /// a fixed library list inside the exe (tools/make_1122.py): replaces the libraries in Mojang's version file
    Bundled(&'static str),
}

pub struct Pack {
    pub loader: Loader,
    index: &'static str,
    /// (path inside the game folder, content, only if missing)
    overrides: &'static [(&'static str, &'static [u8], bool)],
}

/// The Modrinth project id in a download address (…/data/<id>/versions/…).
fn project_of(url: &str) -> Option<&str> {
    url.strip_prefix("https://cdn.modrinth.com/data/")?.split('/').next()
}

impl Pack {
    /// (Modrinth id if it has one, file name) of every mod in the pack
    fn mods(&self) -> Vec<(Option<String>, String)> {
        let index: Value = serde_json::from_str(self.index).unwrap_or_default();
        let list = index["files"].as_array().into_iter().flatten().filter_map(|f| {
            let id = f["downloads"][0].as_str().and_then(project_of).map(String::from);
            Some((id, f["path"].as_str()?.strip_prefix("mods/")?.to_string()))
        });
        let own = self.overrides.iter().filter_map(|o| Some((None, o.0.strip_prefix("mods/")?.to_string())));
        list.chain(own).collect()
    }
    pub fn mod_files(&self) -> HashSet<String> {
        self.mods().into_iter().map(|m| m.1).collect()
    }
    /// The pack's jar of a Modrinth project.
    pub fn file_of(&self, id: &str) -> Option<String> {
        self.mods().into_iter().find(|m| m.0.as_deref() == Some(id)).map(|m| m.1)
    }
    /// What Modrinth calls the mods that fit this pack. Cleanroom runs Forge mods.
    pub fn mod_loader(&self) -> &'static str {
        match self.loader {
            Loader::Fabric(_) => "fabric",
            Loader::Bundled(_) => "forge",
        }
    }
}

fn pack_list(inst: &Path) -> Vec<String> {
    std::fs::read_to_string(inst.join(".pulseclient-pack.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// True for a jar that came from the pack version installed right now (it may be older than the one in this launcher).
pub fn installed_by_pack(inst: &Path, jar: &str) -> bool {
    pack_list(inst).iter().any(|f| f.strip_prefix("mods/") == Some(jar))
}

static PACK_26_3: Pack = Pack {
    loader: Loader::Fabric("0.20.1"),
    index: include_str!("../../packs/26.3/modrinth.index.json"),
    overrides: &[
        ("mods/pulseclient-0.12.2.jar", include_bytes!("../../packs/26.3/overrides/mods/pulseclient-0.12.2.jar"), false),
        // the player's own options win after the first start
        ("options.txt", include_bytes!("../../packs/26.3/overrides/options.txt"), true),
    ],
};

static PACK_1_12_2: Pack = Pack {
    loader: Loader::Bundled(include_str!("../../packs/1.12.2/loader.json")),
    index: include_str!("../../packs/1.12.2/modrinth.index.json"),
    overrides: &[
        ("mods/pulseclient-1.12.2-0.1.0.jar", include_bytes!("../../packs/1.12.2/overrides/mods/pulseclient-1.12.2-0.1.0.jar"), false),
        ("options.txt", include_bytes!("../../packs/1.12.2/overrides/options.txt"), true),
        // only change to the default: no OpenGL debug output
        ("config/renderlib.cfg", include_bytes!("../../packs/1.12.2/overrides/config/renderlib.cfg"), true),
        // VintageFix cannot build its texture cache when this folder is missing
        ("resources/readme.txt", b"This folder has to exist for VintageFix.\n", true),
    ],
};

/// The FPS limit that fits the screen, in the game's steps of 10 (60 Hz -> 60, 144 Hz -> 140).
fn fps_limit() -> u32 {
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
    let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
    mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    let ok = unsafe { EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut mode) } != 0;
    // 59 Hz is how Windows reports many 60 Hz screens; 0 and 1 mean "default"
    if ok && mode.dmDisplayFrequency >= 30 { ((mode.dmDisplayFrequency + 1) / 10 * 10).min(250) } else { 60 }
}

pub fn get(version: &str) -> Option<&'static Pack> {
    match version {
        "26.3" => Some(&PACK_26_3),
        "1.12.2" => Some(&PACK_1_12_2),
        _ => None,
    }
}

/// Installs the pack into the game folder and removes pack files from older pack versions.
/// Mods the player added are never touched, switched-off mods stay off. Returns the number of mods that are on.
pub async fn install(
    client: &Client,
    pack: &Pack,
    inst: &Path,
    cancel: &AtomicBool,
    progress: impl Fn(usize, usize) + Sync,
) -> Result<usize, String> {
    let index: Value = serde_json::from_str(pack.index).map_err(|e| e.to_string())?;
    let mut files: Vec<String> = vec![];
    let mut jobs = vec![];
    let off = mods::off_list(inst);
    for f in index["files"].as_array().into_iter().flatten() {
        if f["env"]["client"].as_str() == Some("unsupported") {
            continue;
        }
        let Some(path) = f["path"].as_str() else { continue };
        // never write outside the game folder
        if path.contains("..") || path.starts_with('/') || path.contains(':') {
            continue;
        }
        files.push(path.to_string());
        let url = f["downloads"][0].as_str().unwrap_or_default();
        let on = !project_of(url).is_some_and(|id| off.iter().any(|o| o == id));
        jobs.push(Job {
            url: url.into(),
            dest: mods::place(&inst.join(path), on).map_err(|e| format!("{path}: {e}"))?,
            sha1: f["hashes"]["sha1"].as_str().map(String::from),
            size: f["fileSize"].as_u64(),
        });
    }
    download::run(client, jobs, cancel, progress).await?;
    for (path, data, only_if_missing) in pack.overrides {
        let dest = inst.join(path);
        if *only_if_missing && dest.exists() {
            continue;
        }
        if *path == "options.txt" {
            let text = String::from_utf8_lossy(data).replace("maxFps:60\n", &format!("maxFps:{}\n", fps_limit()));
            download::write_atomic(&dest, text.as_bytes())?;
        } else if std::fs::read(&dest).ok().as_deref() != Some(*data) {
            download::write_atomic(&dest, data)?;
        }
        files.push(path.to_string());
    }

    // remove files the old pack installed that the new one no longer has
    let list = inst.join(".pulseclient-pack.json");
    let old = pack_list(inst);
    let now: HashSet<&String> = files.iter().collect();
    for f in old.iter().filter(|f| !now.contains(f) && f.starts_with("mods/")) {
        let _ = std::fs::remove_file(inst.join(f));
        let _ = std::fs::remove_file(inst.join(format!("{f}.disabled")));
    }
    download::write_atomic(&list, serde_json::to_string(&files).unwrap().as_bytes())?;
    mods::apply(inst);
    let jars = std::fs::read_dir(inst.join("mods")).into_iter().flatten().flatten();
    Ok(jars.filter(|e| e.file_name().to_string_lossy().ends_with(".jar")).count())
}
