//! Microsoft sign-in for Minecraft: Java Edition.
//!
//! Microsoft OAuth (authorization code + PKCE, the browser comes back to http://localhost:<port>)
//! -> Xbox Live -> XSTS -> Minecraft services (token, profile, ownership).
//! Only the Microsoft refresh token and the Minecraft token are kept, encrypted with Windows DPAPI,
//! so only this Windows user on this PC can read them. No password ever reaches the launcher.

use crate::game::download;
use crate::settings;
use base64::Engine;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Azure app "PulseClient Launcher" (public client, personal Microsoft accounts only). Not a secret.
pub const CLIENT_ID: &str = "764a2929-74a7-483f-afd3-01aa9f44c532";
const AUTHORIZE: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize";
const TOKEN: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
const SCOPE: &str = "XboxLive.signin offline_access";
/// How long the launcher waits for the browser.
const WAIT: Duration = Duration::from_secs(300);

static CANCEL: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);

#[derive(Serialize, Deserialize, Clone)]
pub struct Account {
    pub name: String,
    pub uuid: String,
    pub mc_token: String,
    /// Unix time in seconds.
    pub mc_expires: u64,
    ms_refresh: String,
}

/// What the page may see: never the tokens.
#[derive(Serialize)]
pub struct Info {
    pub name: String,
    pub uuid: String,
}

impl From<&Account> for Info {
    fn from(a: &Account) -> Self {
        Info { name: a.name.clone(), uuid: a.uuid.clone() }
    }
}

/// Why signing in failed. `offline`: no connection (the last sign-in may still be used for singleplayer).
/// `relogin`: the saved sign-in is no longer valid.
pub struct Fail {
    pub msg: String,
    pub offline: bool,
    pub relogin: bool,
}

impl Fail {
    fn new(msg: impl Into<String>) -> Self {
        Fail { msg: msg.into(), offline: false, relogin: false }
    }
    fn offline() -> Self {
        Fail { msg: "No internet connection.".into(), offline: true, relogin: false }
    }
    fn relogin(msg: impl Into<String>) -> Self {
        Fail { msg: msg.into(), offline: false, relogin: true }
    }
}

impl From<String> for Fail {
    fn from(s: String) -> Self {
        Fail::new(s)
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn b64url(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn random(n: usize) -> Result<Vec<u8>, Fail> {
    let mut v = vec![0u8; n];
    getrandom::fill(&mut v).map_err(|e| Fail::new(format!("No random numbers: {e}")))?;
    Ok(v)
}

fn form(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish()
}

// ---------- HTTP ----------

async fn send(req: reqwest::RequestBuilder) -> Result<(u16, Value), Fail> {
    let res = req.header("Accept", "application/json").send().await.map_err(|_| Fail::offline())?;
    let status = res.status().as_u16();
    let body = res.bytes().await.map_err(|_| Fail::offline())?;
    Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

async fn post_form(c: &Client, url: &str, body: String) -> Result<(u16, Value), Fail> {
    send(c.post(url).header("Content-Type", "application/x-www-form-urlencoded").body(body)).await
}

async fn post_json(c: &Client, url: &str, body: &Value) -> Result<(u16, Value), Fail> {
    send(c.post(url).header("Content-Type", "application/json").body(body.to_string())).await
}

async fn get(c: &Client, url: &str, token: &str) -> Result<(u16, Value), Fail> {
    send(c.get(url).header("Authorization", format!("Bearer {token}"))).await
}

fn text(v: &Value, ptr: &str) -> Result<String, Fail> {
    v.pointer(ptr).and_then(Value::as_str).map(String::from).ok_or_else(|| Fail::new("Unexpected answer from the sign-in service."))
}

// ---------- browser sign-in ----------

/// Opens the Microsoft sign-in page in the default browser and waits until it comes back.
pub async fn sign_in() -> Result<Account, Fail> {
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err(Fail::new("Sign-in is already open in your browser."));
    }
    CANCEL.store(false, Ordering::SeqCst);
    let result = sign_in_inner().await;
    BUSY.store(false, Ordering::SeqCst);
    let acc = result?;
    let _ = std::fs::remove_file(skin_path()); // it may be another account now
    save(&acc)?;
    Ok(acc)
}

pub fn cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

async fn sign_in_inner() -> Result<Account, Fail> {
    let verifier = b64url(&random(32)?);
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
    let state = b64url(&random(16)?);
    // the browser may resolve "localhost" to IPv4 or IPv6: listen on both, same port
    let v4 = TcpListener::bind("127.0.0.1:0").map_err(|e| Fail::new(format!("Could not open a local port: {e}")))?;
    let port = v4.local_addr().map_err(|e| Fail::new(e.to_string()))?.port();
    let v6 = TcpListener::bind(("::1", port)).ok();
    let redirect = format!("http://localhost:{port}");
    let url = url::Url::parse_with_params(
        AUTHORIZE,
        &[
            ("client_id", CLIENT_ID),
            ("response_type", "code"),
            ("redirect_uri", &redirect),
            ("response_mode", "query"),
            ("scope", SCOPE),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", &state),
            ("prompt", "select_account"),
        ],
    )
    .map_err(|e| Fail::new(e.to_string()))?;
    open_browser(url.as_str())?;

    let code = tauri::async_runtime::spawn_blocking(move || wait_for_code(v4, v6, &state))
        .await
        .map_err(|e| Fail::new(e.to_string()))??;

    let c = download::client();
    let (s, v) = post_form(
        &c,
        TOKEN,
        form(&[
            ("client_id", CLIENT_ID),
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &redirect),
            ("code_verifier", &verifier),
            ("scope", SCOPE),
        ]),
    )
    .await?;
    if s != 200 {
        return Err(Fail::new(format!("Microsoft sign-in failed: {}", v["error_description"].as_str().or(v["error"].as_str()).unwrap_or("unknown error"))));
    }
    finish(&c, &text(&v, "/access_token")?, &text(&v, "/refresh_token")?).await
}

pub fn open_browser(url: &str) -> Result<(), Fail> {
    // no shell involved, so the "&" in the URL stays part of it
    std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn()
        .map(|_| ())
        .map_err(|e| Fail::new(format!("Could not open the browser: {e}")))
}

fn wait_for_code(v4: TcpListener, v6: Option<TcpListener>, state: &str) -> Result<String, Fail> {
    let listeners: Vec<TcpListener> = std::iter::once(v4).chain(v6).collect();
    for l in &listeners {
        l.set_nonblocking(true).map_err(|e| Fail::new(e.to_string()))?;
    }
    let deadline = Instant::now() + WAIT;
    loop {
        if CANCEL.load(Ordering::SeqCst) {
            return Err(Fail::new("cancelled"));
        }
        if Instant::now() > deadline {
            return Err(Fail::new("Sign-in timed out. Please try again."));
        }
        for l in &listeners {
            if let Ok((stream, _)) = l.accept() {
                if let Some(r) = answer(stream, state) {
                    return r;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Reads one browser request. Returns None for requests that are not the sign-in answer (e.g. favicon).
fn answer(mut s: TcpStream, state: &str) -> Option<Result<String, Fail>> {
    let _ = s.set_nonblocking(false);
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = vec![0u8; 8192];
    let mut len = 0;
    while len < buf.len() {
        match s.read(&mut buf[len..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                len += n;
                if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
        }
    }
    let req = String::from_utf8_lossy(&buf[..len]);
    let target = req.lines().next().and_then(|l| l.split(' ').nth(1)).unwrap_or("/");
    let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut code = None;
    let mut error = None;
    let mut got_state = None;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "error" => error = Some(v.into_owned()),
            "state" => got_state = Some(v.into_owned()),
            _ => {}
        }
    }
    if code.is_none() && error.is_none() {
        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return None;
    }
    let result = if got_state.as_deref() != Some(state) {
        Err(Fail::new("The sign-in answer did not match. Please try again."))
    } else if let Some(code) = code {
        Ok(code)
    } else if error.as_deref() == Some("access_denied") {
        Err(Fail::new("cancelled"))
    } else {
        Err(Fail::new(format!("Microsoft sign-in failed: {}", error.unwrap_or_default())))
    };
    let (title, line) = if result.is_ok() {
        ("Signed in", "You can close this tab and go back to PulseClient.")
    } else {
        ("Sign-in stopped", "Go back to PulseClient to try again.")
    };
    let page = format!(
        "<!DOCTYPE html><html lang=\"en\"><meta charset=\"utf-8\"><title>PulseClient</title>\
         <body style=\"margin:0;height:100vh;display:grid;place-items:center;background:#121316;color:#eceef1;font:16px system-ui,sans-serif\">\
         <div style=\"text-align:center\"><h1 style=\"font-size:24px;margin:0 0 8px\">{title}</h1><p style=\"color:#a0a6b0;margin:0\">{line}</p></div></body></html>"
    );
    let _ = s.write_all(
        format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len()).as_bytes(),
    );
    Some(result)
}

// ---------- Xbox Live and Minecraft ----------

async fn finish(c: &Client, ms_access: &str, ms_refresh: &str) -> Result<Account, Fail> {
    let (s, v) = post_json(
        c,
        "https://user.auth.xboxlive.com/user/authenticate",
        &json!({
            "Properties": {"AuthMethod": "RPS", "SiteName": "user.auth.xboxlive.com", "RpsTicket": format!("d={ms_access}")},
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT"
        }),
    )
    .await?;
    if s != 200 {
        return Err(Fail::new(format!("Xbox Live sign-in failed (error {s}).")));
    }
    let xbl = text(&v, "/Token")?;
    let uhs = text(&v, "/DisplayClaims/xui/0/uhs")?;

    let (s, v) = post_json(
        c,
        "https://xsts.auth.xboxlive.com/xsts/authorize",
        &json!({
            "Properties": {"SandboxId": "RETAIL", "UserTokens": [xbl]},
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT"
        }),
    )
    .await?;
    if s == 401 {
        let msg = match v["XErr"].as_u64().unwrap_or(0) {
            2148916233 => "This Microsoft account has no Xbox profile yet. Sign in once at xbox.com, then try again.".to_string(),
            2148916235 => "Xbox Live is not available in your country.".to_string(),
            2148916236 | 2148916237 => "This account needs an adult verification on xbox.com first.".to_string(),
            2148916238 => "This is a child account. An adult has to add it to a Microsoft family group first.".to_string(),
            n => format!("Xbox Live refused the sign-in (code {n})."),
        };
        return Err(Fail::new(msg));
    }
    if s != 200 {
        return Err(Fail::new(format!("Xbox Live sign-in failed (error {s}).")));
    }
    let xsts = text(&v, "/Token")?;

    let (s, v) = post_json(
        c,
        "https://api.minecraftservices.com/authentication/login_with_xbox",
        &json!({"identityToken": format!("XBL3.0 x={uhs};{xsts}")}),
    )
    .await?;
    match s {
        200 => {}
        403 => {
            return Err(Fail::new(
                "Microsoft and Xbox sign-in worked, but Minecraft refused it (error 403). Please try again later.",
            ))
        }
        429 => return Err(Fail::new("Too many sign-ins. Please wait a few minutes.")),
        _ => return Err(Fail::new(format!("Minecraft sign-in failed (error {s})."))),
    }
    let mc_token = text(&v, "/access_token")?;
    let mc_expires = now() + v["expires_in"].as_u64().unwrap_or(86_400);

    let (s, p) = get(c, "https://api.minecraftservices.com/minecraft/profile", &mc_token).await?;
    if s == 404 {
        let (_, e) = get(c, "https://api.minecraftservices.com/entitlements/mcstore", &mc_token).await?;
        let owned = e["items"].as_array().is_some_and(|a| !a.is_empty());
        return Err(Fail::new(if owned {
            "Choose your Minecraft name at minecraft.net first, then sign in again."
        } else {
            "This Microsoft account does not own Minecraft: Java Edition."
        }));
    }
    if s != 200 {
        return Err(Fail::new(format!("Could not load your Minecraft profile (error {s}).")));
    }
    Ok(Account { name: text(&p, "/name")?, uuid: text(&p, "/id")?, mc_token, mc_expires, ms_refresh: ms_refresh.to_string() })
}

/// The saved account with a Minecraft token that is valid for at least 10 more minutes.
pub async fn ready(c: &Client) -> Result<Account, Fail> {
    let acc = load().ok_or_else(|| Fail::relogin("Sign in first."))?;
    if acc.mc_expires > now() + 600 {
        return Ok(acc);
    }
    let (s, v) = post_form(
        c,
        TOKEN,
        form(&[("client_id", CLIENT_ID), ("grant_type", "refresh_token"), ("refresh_token", &acc.ms_refresh), ("scope", SCOPE)]),
    )
    .await?;
    if s != 200 {
        return Err(Fail::relogin("Your Microsoft sign-in has expired. Please sign in again."));
    }
    // Microsoft may hand out a new refresh token; the old one then stops working
    let refresh = v["refresh_token"].as_str().map(String::from).unwrap_or(acc.ms_refresh.clone());
    let new = finish(c, &text(&v, "/access_token")?, &refresh).await?;
    save(&new)?;
    Ok(new)
}

// ---------- skin (public, needs no sign-in) ----------

fn skin_path() -> PathBuf {
    settings::data_dir().join("skin.png")
}

/// The skin of a player as PNG. None if there is no own skin or no connection.
async fn fetch_skin(c: &Client, uuid: &str) -> Option<Vec<u8>> {
    let (s, v) = send(c.get(format!("https://sessionserver.mojang.com/session/minecraft/profile/{uuid}"))).await.ok()?;
    if s != 200 {
        return None;
    }
    let packed = v["properties"].as_array()?.iter().find(|p| p["name"] == "textures")?["value"].as_str()?;
    let v: Value = serde_json::from_slice(&base64::engine::general_purpose::STANDARD.decode(packed).ok()?).ok()?;
    // Mojang writes http:// here; only its own texture server is accepted
    let file = v.pointer("/textures/SKIN/url")?.as_str()?.split_once("://textures.minecraft.net/")?.1;
    let res = c.get(format!("https://textures.minecraft.net/{file}")).send().await.ok()?;
    if !res.status().is_success() {
        return None;
    }
    let png = res.bytes().await.ok()?;
    (png.starts_with(b"\x89PNG") && png.len() < 200_000).then(|| png.to_vec())
}

/// The skin of the signed-in player as a data URL for the page. Without internet the last one is used.
pub async fn skin() -> Option<String> {
    let acc = load()?;
    let png = match fetch_skin(&download::client(), &acc.uuid).await {
        Some(p) => {
            let _ = download::write_atomic(&skin_path(), &p);
            p
        }
        None => std::fs::read(skin_path()).ok()?,
    };
    Some(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png)))
}

// ---------- storage (Windows DPAPI) ----------

fn path() -> PathBuf {
    settings::data_dir().join("account.dat")
}

pub fn load() -> Option<Account> {
    let raw = std::fs::read(path()).ok()?;
    serde_json::from_slice(&dpapi(&raw, false).ok()?).ok()
}

fn save(a: &Account) -> Result<(), Fail> {
    let plain = serde_json::to_vec(a).map_err(|e| Fail::new(e.to_string()))?;
    let _ = std::fs::create_dir_all(settings::data_dir());
    download::write_atomic(&path(), &dpapi(&plain, true)?)?;
    Ok(())
}

pub fn sign_out() {
    let _ = std::fs::remove_file(skin_path());
    let _ = std::fs::remove_file(path());
}

fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>, Fail> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: input points to `data` for the whole call; out is filled by Windows and freed with LocalFree below.
    let ok = unsafe {
        if protect {
            CryptProtectData(&input, std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        }
    };
    if ok == 0 || out.pbData.is_null() {
        return Err(Fail::new("Could not read or save the sign-in on this PC."));
    }
    // SAFETY: Windows returned cbData bytes at pbData.
    let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
    unsafe { LocalFree(out.pbData as _) };
    Ok(v)
}
