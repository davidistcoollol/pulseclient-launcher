//! Installs and starts a profile: Mojang version files, Java from Mojang, the mod loader (Fabric, Quilt, Cleanroom or none)
//! and, for pack profiles, the PulseClient pack.
//! Everything the page sees arrives as "launch" events (one line of log, a step, progress or a state).

pub mod download;
pub mod mods;
pub mod pack;

use pack::Loader;
use crate::profiles::{self, Profile};
use crate::settings::{self, Settings};
use download::{json_cached, Job};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

const MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const JAVA_ALL: &str =
    "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";
const ASSETS: &str = "https://resources.download.minecraft.net";

/// Shared between the commands: is a game starting/running, its process id, and the stop request.
#[derive(Default)]
pub struct GameState {
    busy: AtomicBool,
    cancel: AtomicBool,
    pid: Mutex<Option<u32>>,
    /// Every event of the current run, so a reopened window can show the log again.
    history: Mutex<Vec<Ev>>,
}

impl GameState {
    pub fn busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }
}

/// The events of the last run (for a window that was closed while the game ran).
#[tauri::command]
pub fn history(app: AppHandle) -> Vec<Ev> {
    app.state::<GameState>().history.lock().unwrap().clone()
}

/// The main window again, after it was closed to save memory while the game ran.
fn reopen_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let _ = open_main_window(app);
}

/// Creates the launcher window from tauri.conf.json (it is not created automatically, see lib.rs).
pub fn open_main_window(app: &AppHandle) -> tauri::Result<()> {
    if let Some(cfg) = app.config().app.windows.first() {
        tauri::WebviewWindowBuilder::from_config(app, cfg)?.build()?;
    }
    Ok(())
}

#[derive(Serialize, Clone, Default)]
pub struct Ev {
    /// info | ok | warn | error | game
    kind: &'static str,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<f32>,
    /// running | exited | failed
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<&'static str>,
    /// short reason + what to do, for the box above the log
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<(String, String)>,
}

/// Sends events to the page and keeps a copy in logs\launch-<version>.log.
#[derive(Clone)]
struct Out {
    app: AppHandle,
    file: Arc<Mutex<Option<std::fs::File>>>,
}

impl Out {
    fn send(&self, ev: Ev) {
        if !ev.text.is_empty() {
            if let Some(f) = self.file.lock().unwrap().as_mut() {
                let _ = writeln!(f, "{}", ev.text);
            }
        }
        {
            let st = self.app.state::<GameState>();
            let mut h = st.history.lock().unwrap();
            if h.len() >= 3000 {
                h.drain(..500);
            }
            h.push(ev.clone());
        }
        let _ = self.app.emit("launch", ev);
    }
    fn line(&self, kind: &'static str, text: impl Into<String>) {
        self.send(Ev { kind, text: text.into(), ..Default::default() });
    }
    fn step(&self, step: &str, text: impl Into<String>, progress: f32) {
        self.send(Ev { kind: "info", text: text.into(), step: Some(step.into()), progress: Some(progress), ..Default::default() });
    }
    fn progress(&self, p: f32) {
        self.send(Ev { progress: Some(p), ..Default::default() });
    }
    fn state(&self, state: &'static str, reason: Option<(String, String)>) {
        self.send(Ev { state: Some(state), reason, ..Default::default() });
    }
}

/// Mojang rules: allow/disallow by operating system. Feature rules (demo, custom size, quick play) are never on.
fn allowed(rules: Option<&Value>) -> bool {
    let Some(rules) = rules.and_then(Value::as_array) else { return true };
    let mut ok = false;
    for r in rules {
        if r.get("features").is_some() {
            continue;
        }
        let mut hit = true;
        if let Some(os) = r.get("os") {
            if os["name"].as_str().is_some_and(|n| n != "windows") {
                hit = false;
            }
            if os["arch"].as_str().is_some_and(|a| a != "x86_64" && a != "amd64") {
                hit = false;
            }
        }
        if hit {
            ok = r["action"].as_str() == Some("allow");
        }
    }
    ok
}

/// Unpacks the .dll files of a natives jar (1.12.2 looks for them in a folder, newer versions unpack them themselves).
fn unpack_dlls(jar: &Path, to: &Path) -> Result<(), String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", jar.display());
    let mut zip = zip::ZipArchive::new(std::fs::File::open(jar).map_err(|e| err(&e))?).map_err(|e| err(&e))?;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(|e| err(&e))?;
        // only the plain file name, so nothing can land outside the folder
        let Some(name) = f.enclosed_name().and_then(|p| p.file_name().map(|n| to.join(n))) else { continue };
        if name.extension().is_none_or(|e| e != "dll") || name.metadata().is_ok_and(|m| m.len() == f.size()) {
            continue;
        }
        let mut data = vec![];
        std::io::Read::read_to_end(&mut f, &mut data).map_err(|e| err(&e))?;
        download::write_atomic(&name, &data)?;
    }
    Ok(())
}

/// "group:artifact:version[:classifier]" -> group/path/artifact/version/artifact-version[-classifier].jar
fn maven_path(name: &str) -> Option<String> {
    let p: Vec<&str> = name.split(':').collect();
    if p.len() < 3 {
        return None;
    }
    let file = match p.get(3) {
        Some(c) => format!("{}-{}-{}.jar", p[1], p[2], c),
        None => format!("{}-{}.jar", p[1], p[2]),
    };
    Some(format!("{}/{}/{}/{}", p[0].replace('.', "/"), p[1], p[2], file))
}

/// "group:artifact[:classifier]" without the version, to drop duplicate libraries.
fn lib_key(name: &str) -> String {
    let p: Vec<&str> = name.split(':').collect();
    match p.len() {
        0..=2 => name.to_string(),
        3 => format!("{}:{}", p[0], p[1]),
        _ => format!("{}:{}:{}", p[0], p[1], p[3]),
    }
}

fn args(list: Option<&Value>) -> Vec<String> {
    let mut out = vec![];
    for a in list.and_then(Value::as_array).into_iter().flatten() {
        if let Some(s) = a.as_str() {
            out.push(s.to_string());
        } else if allowed(a.get("rules")) {
            match &a["value"] {
                Value::String(s) => out.push(s.clone()),
                Value::Array(v) => out.extend(v.iter().filter_map(|x| x.as_str().map(String::from))),
                _ => {}
            }
        }
    }
    out
}

/// The player for this start.
struct Who {
    name: String,
    uuid: String,
    token: String,
}

/// The account for this start. Errors start with "Sign-in: " so the page can show the right message.
async fn account(out: &Out, client: &reqwest::Client) -> Result<Who, String> {
    match crate::auth::load() {
        Some(saved) => match crate::auth::ready(client).await {
            Ok(a) => {
                out.line("info", format!("[Launcher] Signed in as {}", a.name));
                Ok(Who { name: a.name, uuid: a.uuid, token: a.mc_token })
            }
            Err(f) if f.offline => {
                // like the official launcher: without internet the last sign-in still starts singleplayer
                out.line("warn", "[Launcher] No internet: using your last sign-in. Servers will not work until you are online.");
                Ok(Who { name: saved.name, uuid: saved.uuid, token: saved.mc_token })
            }
            Err(f) => {
                if f.relogin {
                    crate::auth::sign_out();
                }
                Err(format!("Sign-in: {}", f.msg))
            }
        },
        None => Err("Sign-in: Sign in with your Microsoft account to play.".into()),
    }
}

fn rel(p: &Path, base: &Path) -> String {
    p.strip_prefix(base).unwrap_or(p).display().to_string()
}

/// Turns the last lines of the game into a short reason for the error box.
fn reason_from(lines: &[String], code: Option<i32>) -> (String, String) {
    let has = |s: &str| lines.iter().any(|l| l.contains(s));
    if has("OutOfMemoryError") {
        ("Minecraft ran out of memory.".into(), "Give it at least 2 GB in Settings, then try again.".into())
    } else if has("Incompatible mods found") || has("Mod resolution failed") || has("ModResolutionException") {
        ("A mod does not fit this version.".into(), "Turn off the mod named in the log, then try again.".into())
    } else if has("UnsupportedClassVersionError") {
        ("Wrong Java version.".into(), "Delete the java folder in the game folder, then try again.".into())
    } else {
        (
            format!("Minecraft closed with an error (code {}).", code.map(|c| c.to_string()).unwrap_or("?".into())),
            "Copy the log and send it to us.".into(),
        )
    }
}

#[tauri::command]
pub async fn launch(app: AppHandle, profile: String) -> Result<(), String> {
    let profile = profiles::get(&profile)?;
    let state = app.state::<GameState>();
    if state.busy.swap(true, Ordering::SeqCst) {
        return Err("Minecraft is already starting or running.".into());
    }
    state.cancel.store(false, Ordering::SeqCst);
    state.history.lock().unwrap().clear();
    let dir = settings::data_dir();
    let logs = dir.join("logs");
    let _ = std::fs::create_dir_all(&logs);
    let file = std::fs::File::create(logs.join(format!("launch-{}.log", profile.id))).ok();
    let out = Out { app: app.clone(), file: Arc::new(Mutex::new(file)) };
    let cfg = settings::load();
    let out2 = out.clone();
    tauri::async_runtime::spawn(async move {
        let st = app.state::<GameState>();
        if let Err(e) = prepare_and_start(&app, &out2, &cfg, &profile).await {
            if e == "cancelled" {
                out2.line("info", "[Launcher] Stopped");
                out2.state("exited", None);
            } else {
                out2.line("error", format!("[Launcher] {e}"));
                let reason = if let Some(msg) = e.strip_prefix("Sign-in: ") {
                    ("Please sign in again.".to_string(), msg.to_string())
                } else if e.starts_with("No internet") {
                    ("No internet.".to_string(), "The first start needs internet to download the game.".to_string())
                } else {
                    ("Minecraft could not be installed.".to_string(), "Check your internet and free disk space, then try again.".to_string())
                };
                out2.state("failed", Some(reason));
            }
            st.busy.store(false, Ordering::SeqCst);
        }
    });
    Ok(())
}

#[tauri::command]
pub fn stop_game(app: AppHandle) {
    let st = app.state::<GameState>();
    st.cancel.store(true, Ordering::SeqCst);
    let pid = *st.pid.lock().unwrap();
    if let Some(pid) = pid {
        let mut kill = Command::new("taskkill");
        kill.args(["/PID", &pid.to_string(), "/T", "/F"]);
        hide_console(&mut kill);
        let _ = kill.status();
    }
}

fn hide_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
}

/// Log4j before 2.17 (Minecraft 1.14 to 1.18.1) runs code from chat messages ("Log4Shell"). The official launcher
/// fixes it with a log config; this one does the same, and keeps the plain log lines the page shows.
const SAFE_LOG4J: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Configuration status="WARN">
  <Appenders>
    <Console name="SysOut" target="SYSTEM_OUT"><PatternLayout pattern="[%d{HH:mm:ss}] [%t/%level]: %msg{nolookups}%n"/></Console>
    <RollingRandomAccessFile name="File" fileName="logs/latest.log" filePattern="logs/%d{yyyy-MM-dd}-%i.log.gz">
      <PatternLayout pattern="[%d{HH:mm:ss}] [%t/%level]: %msg{nolookups}%n"/>
      <Policies><TimeBasedTriggeringPolicy/><OnStartupTriggeringPolicy/></Policies>
    </RollingRandomAccessFile>
  </Appenders>
  <Loggers><Root level="info"><AppenderRef ref="SysOut"/><AppenderRef ref="File"/></Root></Loggers>
</Configuration>
"#;

/// True for a log4j-core older than 2.17 among the libraries.
fn old_log4j(names: &[String]) -> bool {
    names.iter().filter_map(|n| n.strip_prefix("org.apache.logging.log4j:log4j-core:")).any(|v| {
        let n: Vec<u32> = v.split(|c: char| !c.is_ascii_digit()).filter_map(|x| x.parse().ok()).collect();
        n.first().copied().unwrap_or(0) == 2 && n.get(1).copied().unwrap_or(0) < 17
    })
}

/// How the game is started: without a loader, with a loader profile from a meta server (Fabric, Quilt),
/// or with a fixed library list from the exe (Cleanroom).
enum Start {
    Vanilla,
    Meta { profile: Value, fabric: bool },
    Bundled(Value),
}

async fn prepare_and_start(app: &AppHandle, out: &Out, cfg: &Settings, profile: &Profile) -> Result<(), String> {
    let st = app.state::<GameState>();
    let cancel = &st.cancel;
    let version = profile.mc.as_str();
    let pack = match &profile.pack {
        Some(p) => Some(pack::get(p).ok_or("This PulseClient pack is not in this launcher version.")?),
        None => None,
    };
    let dir = settings::data_dir();
    let (libdir, assetdir, verdir) = (dir.join("libraries"), dir.join("assets"), dir.join("versions").join(version));
    let inst = profile.dir();
    let client = download::client();

    // 0. account: a Microsoft account that owns Minecraft; nothing starts without one
    let who = account(out, &client).await?;

    // 1. version files
    let loader_name = match profile.loader.as_str() { "fabric" => "Fabric", "quilt" => "Quilt", "cleanroom" => "Cleanroom", _ => "no mod loader" };
    out.step("Checking files", format!("[Launcher] Starting {} (Minecraft {version}, {loader_name})", profile.name), 0.01);
    let (manifest, online) = json_cached(&client, MANIFEST, &dir.join("versions").join("version_manifest_v2.json")).await?;
    if !online {
        out.line("warn", "[Launcher] No internet. Using the files already on this PC.");
    }
    let entry = manifest["versions"].as_array().into_iter().flatten().find(|v| v["id"] == version)
        .ok_or(format!("Minecraft {version} was not found."))?;
    let (vj, _) = json_cached(&client, entry["url"].as_str().unwrap_or_default(), &verdir.join(format!("{version}.json"))).await?;
    let fabric_meta = |v: &str| (format!("https://meta.fabricmc.net/v2/versions/loader/{version}/{v}/profile/json"), verdir.join(format!("fabric-{v}.json")));
    let start = match (pack.map(|p| &p.loader), profile.loader.as_str()) {
        (Some(Loader::Fabric(v)), _) => {
            let (url, cache) = fabric_meta(v);
            Start::Meta { profile: json_cached(&client, &url, &cache).await?.0, fabric: true }
        }
        (Some(Loader::Bundled(json)), _) => Start::Bundled(serde_json::from_str(json).map_err(|e| e.to_string())?),
        (None, "fabric") => {
            let (url, cache) = fabric_meta(&profile.loader_version);
            Start::Meta { profile: json_cached(&client, &url, &cache).await?.0, fabric: true }
        }
        (None, "quilt") => {
            let v = &profile.loader_version;
            let url = format!("https://meta.quiltmc.org/v3/versions/loader/{version}/{v}/profile/json");
            Start::Meta { profile: json_cached(&client, &url, &verdir.join(format!("quilt-{v}.json"))).await?.0, fabric: false }
        }
        (None, "vanilla") => Start::Vanilla,
        _ => return Err("This profile has an unknown mod loader.".into()),
    };
    let (loader, bundled, is_fabric) = match &start {
        Start::Vanilla => (Value::Null, false, false),
        Start::Meta { profile, fabric } => (profile.clone(), false, *fabric),
        Start::Bundled(v) => (v.clone(), true, false),
    };

    // 2. Java from Mojang (the version the game asks for; Cleanroom runs 1.12.2 on a newer one)
    // versions without this entry are older than 1.14 and run on Java 8
    let component = loader["java"].as_str().or(vj["javaVersion"]["component"].as_str()).unwrap_or("jre-legacy").to_string();
    let major = loader["javaMajor"].as_u64().or(vj["javaVersion"]["majorVersion"].as_u64()).unwrap_or(8);
    let javadir = dir.join("java").join(&component);
    out.step("Preparing Java", format!("[Launcher] Checking Java {major}"), 0.04);
    let (all, _) = json_cached(&client, JAVA_ALL, &dir.join("java").join("all.json")).await?;
    let jurl = all["windows-x64"][&component][0]["manifest"]["url"].as_str().ok_or(format!("No Java {major} for Windows."))?;
    let (jman, _) = json_cached(&client, jurl, &dir.join("java").join(format!("{component}.json"))).await?;
    let mut jobs = vec![];
    for (path, f) in jman["files"].as_object().into_iter().flatten() {
        let dest = javadir.join(path);
        match f["type"].as_str() {
            Some("directory") => { let _ = std::fs::create_dir_all(&dest); }
            Some("file") => {
                let raw = &f["downloads"]["raw"];
                jobs.push(Job { url: raw["url"].as_str().unwrap_or_default().into(), dest, sha1: raw["sha1"].as_str().map(String::from), size: raw["size"].as_u64() });
            }
            _ => {}
        }
    }
    let n = download::run(&client, jobs, cancel, |d, t| out.progress(0.04 + 0.16 * d as f32 / t as f32)).await?;
    if n > 0 { out.line("ok", format!("[Launcher] Downloaded Java {major} ({n} files)")); }
    let javaw = javadir.join("bin").join("javaw.exe");
    out.line("info", format!("[Launcher] Using Java {major}"));

    // 3. libraries + client
    out.step("Checking files", "[Launcher] Checking game files", 0.2);
    let mut jobs = vec![];
    let mut cp: Vec<PathBuf> = vec![];
    let mut seen = HashSet::new();
    let natives = verdir.join("natives");
    let mut native_jars: Vec<PathBuf> = vec![];
    let mut names: Vec<String> = vec![];
    for (lib, native) in loader["libraries"].as_array().into_iter().flatten().map(|l| (l, false))
        .chain(loader["natives"].as_array().into_iter().flatten().map(|l| (l, true)))
        .filter(|_| bundled)
    {
        let Some(path) = lib["path"].as_str() else { continue };
        let dest = libdir.join(path);
        jobs.push(Job { url: lib["url"].as_str().unwrap_or_default().into(), dest: dest.clone(), sha1: lib["sha1"].as_str().map(String::from), size: lib["size"].as_u64() });
        names.extend(lib["name"].as_str().map(String::from));
        if native { native_jars.push(dest) } else if seen.insert(path.to_string()) { cp.push(dest) }
    }
    let fabric = if bundled { &Value::Null } else { &loader };
    for lib in fabric["libraries"].as_array().into_iter().flatten() {
        let name = lib["name"].as_str().unwrap_or_default();
        let Some(path) = maven_path(name) else { continue };
        let base = lib["url"].as_str().unwrap_or("https://maven.fabricmc.net/");
        let dest = libdir.join(&path);
        jobs.push(Job { url: format!("{}{}", base.trim_end_matches('/').to_string() + "/", path), dest: dest.clone(), sha1: lib["sha1"].as_str().map(String::from), size: lib["size"].as_u64() });
        if seen.insert(lib_key(name)) { cp.push(dest); }
    }
    // Fabric intermediary mappings, as Prism adds them (the meta profile for 26.x leaves them out)
    let inter = format!("net.fabricmc:intermediary:{version}");
    if is_fabric && seen.insert(lib_key(&inter)) {
        let path = maven_path(&inter).unwrap();
        let dest = libdir.join(&path);
        jobs.push(Job { url: format!("https://maven.fabricmc.net/{path}"), dest: dest.clone(), sha1: None, size: None });
        cp.push(dest);
    }
    for lib in vj["libraries"].as_array().into_iter().flatten().filter(|_| !bundled) {
        if !allowed(lib.get("rules")) { continue; }
        // up to 1.18 the .dll files come as a second download of the same library
        if let Some(classifier) = lib["natives"]["windows"].as_str() {
            let n = &lib["downloads"]["classifiers"][classifier.replace("${arch}", "64")];
            if let Some(path) = n["path"].as_str() {
                let dest = libdir.join(path);
                jobs.push(Job { url: n["url"].as_str().unwrap_or_default().into(), dest: dest.clone(), sha1: n["sha1"].as_str().map(String::from), size: n["size"].as_u64() });
                native_jars.push(dest);
            }
        }
        let a = &lib["downloads"]["artifact"];
        let Some(path) = a["path"].as_str() else { continue };
        let dest = libdir.join(path);
        jobs.push(Job { url: a["url"].as_str().unwrap_or_default().into(), dest: dest.clone(), sha1: a["sha1"].as_str().map(String::from), size: a["size"].as_u64() });
        names.extend(lib["name"].as_str().map(String::from));
        if seen.insert(lib_key(lib["name"].as_str().unwrap_or(path))) { cp.push(dest); }
    }
    let client_jar = verdir.join(format!("{version}.jar"));
    let c = &vj["downloads"]["client"];
    jobs.push(Job { url: c["url"].as_str().unwrap_or_default().into(), dest: client_jar.clone(), sha1: c["sha1"].as_str().map(String::from), size: c["size"].as_u64() });
    cp.push(client_jar);
    let n = download::run(&client, jobs, cancel, |d, t| out.progress(0.2 + 0.15 * d as f32 / t as f32)).await?;
    if n > 0 { out.line("ok", format!("[Launcher] Downloaded {n} game files")); }
    let _ = std::fs::create_dir_all(&natives);
    for jar in &native_jars { unpack_dlls(jar, &natives)?; }

    // 4. assets (sounds, languages, textures)
    let ai = &vj["assetIndex"];
    let index_id = ai["id"].as_str().unwrap_or("legacy").to_string();
    let (index, _) = json_cached(&client, ai["url"].as_str().unwrap_or_default(), &assetdir.join("indexes").join(format!("{index_id}.json"))).await?;
    let mut jobs = vec![];
    for (_, o) in index["objects"].as_object().into_iter().flatten() {
        let Some(hash) = o["hash"].as_str() else { continue };
        jobs.push(Job { url: format!("{ASSETS}/{}/{hash}", &hash[..2]), dest: assetdir.join("objects").join(&hash[..2]).join(hash), sha1: Some(hash.into()), size: o["size"].as_u64() });
    }
    let total_assets = jobs.len();
    let n = download::run(&client, jobs, cancel, |d, t| {
        out.progress(0.35 + 0.4 * d as f32 / t as f32);
    }).await?;
    if n > 0 { out.line("ok", format!("[Launcher] Downloaded {n} of {total_assets} sounds and textures")); }
    else { out.line("ok", format!("[Launcher] {} files OK, nothing to download", total_assets + seen.len() + 1)); }

    // 5. mods: the PulseClient pack, or only what the player added
    std::fs::create_dir_all(&inst).map_err(|e| format!("{}: {e}", inst.display()))?;
    out.step("Loading mods", "[Launcher] Checking mods", 0.75);
    let enabled = match pack {
        Some(pack) => pack::install(&client, pack, &inst, cancel, |d, t| out.progress(0.75 + 0.15 * d as f32 / t as f32)).await?,
        None => {
            mods::apply(&inst);
            let jars = std::fs::read_dir(inst.join("mods")).into_iter().flatten().flatten();
            jars.filter(|e| e.file_name().to_string_lossy().ends_with(".jar")).count()
        }
    };
    out.line("info", format!("[Launcher] Memory: {} GB", cfg.memory_gb));
    if matches!(start, Start::Vanilla) {
        out.line("info", "[Launcher] No mod loader (vanilla)");
    } else {
        out.line("info", format!("[Launcher] Enabled mods: {enabled}"));
    }
    if cancel.load(Ordering::SeqCst) { return Err("cancelled".into()); }

    // 6. command line
    let name = who.name.as_str();
    let sep = ";";
    let classpath = cp.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(sep);
    let vars: Vec<(&str, String)> = vec![
        ("${auth_player_name}", name.into()),
        ("${version_name}", version.into()),
        ("${game_directory}", inst.display().to_string()),
        ("${assets_root}", assetdir.display().to_string()),
        ("${assets_index_name}", index_id.clone()),
        ("${auth_uuid}", who.uuid.clone()),
        ("${auth_access_token}", who.token.clone()),
        ("${clientid}", String::new()),
        ("${auth_xuid}", String::new()),
        ("${user_type}", "msa".into()),
        ("${version_type}", "release".into()),
        ("${natives_directory}", natives.display().to_string()),
        ("${launcher_name}", "pulseclient".into()),
        ("${launcher_version}", env!("CARGO_PKG_VERSION").into()),
        ("${classpath_separator}", sep.into()),
        ("${library_directory}", libdir.display().to_string()),
        ("${classpath}", classpath),
    ];
    let fill = |s: String| vars.iter().fold(s, |acc, (k, v)| acc.replace(k, v));
    let mb = (cfg.memory_gb * 1024.0) as u32;
    // same tuning as the tested Prism setup (2026-12): G1 with short pauses, smaller objects on Java 25+
    let mut jvm: Vec<String> = vec![
        format!("-Xmx{mb}M"),
        format!("-Xms{}M", mb.min(1024)),
        "-XX:+UseG1GC".into(),
        "-XX:MaxGCPauseMillis=50".into(),
        "-XX:+UseStringDeduplication".into(),
    ];
    if major >= 25 {
        jvm.push("-XX:+UseCompactObjectHeaders".into());
    }
    if old_log4j(&names) {
        let conf = dir.join("log_configs").join("pulseclient-log4j2.xml");
        download::write_atomic(&conf, SAFE_LOG4J.as_bytes())?;
        jvm.push(format!("-Dlog4j.configurationFile={}", conf.display()));
        jvm.push("-Dlog4j2.formatMsgNoLookups=true".into());
        out.line("info", "[Launcher] Old Log4j: using the safe log settings (Log4Shell fix)");
    }
    let mut game: Vec<String>;
    if let Some(old) = vj["minecraftArguments"].as_str() {
        // before 1.13: one string for the game, nothing for Java
        jvm.extend([
            "-Djava.library.path=${natives_directory}", "-Djna.library.path=${natives_directory}",
            "-Dminecraft.launcher.brand=${launcher_name}", "-Dminecraft.launcher.version=${launcher_version}",
            "-cp", "${classpath}",
        ].map(|a| fill(a.into())));
        game = old.split_whitespace().map(|a| fill(a.into())).collect();
        game.extend(args(loader.get("gameArgs")));
    } else {
        jvm.extend(args(vj["arguments"].get("jvm")).into_iter().map(&fill));
        jvm.extend(args(fabric["arguments"].get("jvm")).into_iter().map(&fill));
        game = args(vj["arguments"].get("game")).into_iter().map(&fill).collect();
        game.extend(args(fabric["arguments"].get("game")).into_iter().map(&fill));
    }
    // for testing: `--world <name>` opens that singleplayer world right away (26.3 only)
    let argv: Vec<String> = std::env::args().collect();
    if let Some(i) = argv.iter().position(|a| a == "--world").filter(|_| !bundled) {
        if let Some(w) = argv.get(i + 1) {
            game.extend(["--quickPlaySingleplayer".to_string(), w.clone()]);
        }
    }
    let main = loader["mainClass"].as_str().or(vj["mainClass"].as_str()).ok_or("No main class.")?.to_string();

    // 7. start and stream the log
    out.line("info", format!("[Launcher] Java options: {}", jvm.iter().filter(|a| !a.contains(';')).cloned().collect::<Vec<_>>().join(" ")));
    out.step("Starting the game", format!("[Launcher] Starting with {}", rel(&javaw, &dir)), 0.92);
    let mut cmd = Command::new(&javaw);
    cmd.args(&jvm).arg(&main).args(&game).current_dir(&inst).stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null());
    hide_console(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("Could not start Java: {e}"))?;
    *st.pid.lock().unwrap() = Some(child.id());

    let tail = Arc::new(Mutex::new(Vec::<String>::new()));
    let running = Arc::new(AtomicBool::new(false));
    let mut readers = vec![];
    for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>), child.stderr.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>)].into_iter().flatten() {
        let (out, tail, running, app, close) = (out.clone(), tail.clone(), running.clone(), app.clone(), cfg.close_on_start);
        readers.push(std::thread::spawn(move || {
            let mut r = BufReader::new(pipe);
            let mut buf = vec![];
            while r.read_until(b'\n', &mut buf).map(|n| n > 0).unwrap_or(false) {
                let raw = String::from_utf8_lossy(&buf).trim_end().to_string();
                buf.clear();
                // drop the game's own "[12:34:56] " time, the page shows its own
                let line = match raw.strip_prefix('[') { Some(r) if r.get(8..10) == Some("] ") => r[10..].to_string(), _ => raw };
                let kind = if line.contains("/ERROR]") || line.contains("/FATAL]") || line.starts_with("Exception") || line.starts_with("\tat ") { "error" } else if line.contains("/WARN]") { "warn" } else { "game" };
                if !running.load(Ordering::SeqCst) && line.contains("Sound engine started") {
                    running.store(true, Ordering::SeqCst);
                    out.send(Ev { step: Some("Minecraft is running".into()), progress: Some(1.0), state: Some("running"), kind: "ok", text: "[Launcher] Minecraft is running".into(), ..Default::default() });
                    if close {
                        // closing (not hiding) frees ~150 MB of WebView2 memory for the game
                        if let Some(w) = app.get_webview_window("main") { let _ = w.destroy(); }
                    }
                }
                {
                    let mut t = tail.lock().unwrap();
                    t.push(line.clone());
                    if t.len() > 400 { t.drain(..100); }
                }
                out.line(kind, line);
            }
        }));
    }

    // wait in a thread, so the async runtime stays free
    let (app2, out2, close) = (app.clone(), out.clone(), cfg.close_on_start);
    std::thread::spawn(move || {
        let status = child.wait();
        for r in readers { let _ = r.join(); }
        let st = app2.state::<GameState>();
        *st.pid.lock().unwrap() = None;
        let stopped = st.cancel.load(Ordering::SeqCst);
        st.busy.store(false, Ordering::SeqCst);
        let code = status.ok().and_then(|s| s.code());
        let has_window = app2.get_webview_window("main").is_some();
        if code == Some(0) || stopped {
            out2.line("info", if stopped { "[Launcher] Stopped" } else { "[Launcher] Minecraft closed" });
            out2.state("exited", None);
            if !has_window {
                // the window was closed for the game: nothing left to show
                let _ = close;
                app2.exit(0);
                return;
            }
        } else {
            out2.line("error", format!("[Launcher] Minecraft closed with exit code {}", code.map(|c| c.to_string()).unwrap_or("?".into())));
            let reason = reason_from(&tail.lock().unwrap(), code);
            out2.state("failed", Some(reason));
        }
        reopen_window(&app2);
    });
    Ok(())
}
