//! ShiftVault Connector: reads the user's printers on their own network (same read-only code as the
//! ShiftVault Desktop app) and serves a password-protected dashboard that can be published with a
//! Cloudflare Tunnel.
//!
//! Security model
//! - Dashboard needs a username + password the user chooses (Argon2 hashed, rate limited).
//! - First-time setup, pairing and sync are accepted from the local network only: any request that
//!   carries proxy headers (i.e. arrived through the tunnel) is refused.
//! - Printer access codes live in `config.json` (file mode 0600 on Linux), never sent to browsers.
//! - Strictly read-only towards printers.

use argon2::{password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString}, Argon2};
use axum::{
    extract::{ConnectInfo, Path as AxPath, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use printer_core::{
    pairing::{self, Envelope, PairReply, SyncPayload},
    Printer, PrinterStatus,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const DASHBOARD: &str = include_str!("dashboard.html");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const SESSION_SECS: u64 = 30 * 24 * 3600;
const STATUS_EVERY: Duration = Duration::from_secs(20);
const CAMERA_EVERY: Duration = Duration::from_secs(5);
/// Cameras are only polled while someone has the dashboard open (printers allow few simultaneous viewers).
const VIEWER_WINDOW: Duration = Duration::from_secs(40);

// ------------------------------------------------------------------ config

#[derive(Serialize, Deserialize, Clone)]
struct User {
    username: String,
    hash: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct StoredPrinter {
    #[serde(flatten)]
    printer: Printer,
    #[serde(default)]
    secret: String,
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase")]
struct Config {
    user: Option<User>,
    /// Extra logins added with `shiftvault-connector add-user` (same read-only access).
    #[serde(default)]
    extra_users: Vec<User>,
    #[serde(default)]
    printers: Vec<StoredPrinter>,
    /// Long-lived token minted at first pairing; lets the desktop re-sync without a new code.
    #[serde(default)]
    sync_token: Option<String>,
}

struct PairCode {
    code: String,
    expires: Instant,
    fails: u8,
}

#[derive(Clone, Default)]
struct Live {
    status: PrinterStatus,
    status_at: Option<u64>,
    camera: Option<Arc<Vec<u8>>>,
    camera_at: Option<u64>,
    camera_error: String,
}

struct App {
    dir: PathBuf,
    cfg: Mutex<Config>,
    sessions: Mutex<HashMap<String, Instant>>,
    live: Mutex<HashMap<String, Live>>,
    pair: Mutex<Option<PairCode>>,
    login_fails: Mutex<HashMap<String, (u32, Instant)>>,
    last_view: AtomicU64,
    generation: AtomicU64,
}

type Shared = Arc<App>;
type ApiErr = (StatusCode, Json<Value>);
type Res = Result<Response, ApiErr>;

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn fail(code: StatusCode, msg: &str) -> ApiErr {
    (code, Json(json!({ "error": msg })))
}

fn config_path(dir: &std::path::Path) -> PathBuf {
    dir.join("config.json")
}

fn load_config(dir: &std::path::Path) -> Config {
    std::fs::read_to_string(config_path(dir)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_config(app: &App) -> Result<(), String> {
    let cfg = app.cfg.lock().map_err(|_| "state poisoned")?.clone();
    std::fs::create_dir_all(&app.dir).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
    let path = config_path(&app.dir);
    let tmp = app.dir.join("config.json.tmp");
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ request helpers

/// True only for requests that came straight from the local network (not through a tunnel/proxy).
fn is_lan(headers: &HeaderMap, peer: &SocketAddr) -> bool {
    for h in ["cf-connecting-ip", "cf-ray", "x-forwarded-for", "x-real-ip", "forwarded", "cf-visitor"] {
        if headers.contains_key(h) {
            return false;
        }
    }
    match peer.ip() {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00 || (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

fn client_key(headers: &HeaderMap, peer: &SocketAddr) -> String {
    headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .unwrap_or_else(|| peer.ip().to_string())
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').filter_map(|p| p.trim().split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v.to_string())
}

fn is_authed(app: &App, headers: &HeaderMap) -> bool {
    let Some(tok) = cookie_value(headers, "sv_session") else { return false };
    let mut s = app.sessions.lock().unwrap();
    s.retain(|_, t| t.elapsed().as_secs() < SESSION_SECS);
    s.contains_key(&tok)
}

fn require_auth(app: &App, headers: &HeaderMap) -> Result<(), ApiErr> {
    if is_authed(app, headers) { Ok(()) } else { Err(fail(StatusCode::UNAUTHORIZED, "Not signed in")) }
}

fn require_lan(headers: &HeaderMap, peer: &SocketAddr) -> Result<(), ApiErr> {
    if is_lan(headers, peer) {
        Ok(())
    } else {
        Err(fail(StatusCode::FORBIDDEN, "This action is only available from your home network, not through the tunnel"))
    }
}

fn session_cookie(token: &str, headers: &HeaderMap, max_age: u64) -> HeaderValue {
    let secure = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) == Some("https") || headers.contains_key("cf-visitor");
    let mut c = format!("sv_session={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}");
    if secure {
        c.push_str("; Secure");
    }
    HeaderValue::from_str(&c).unwrap()
}

fn hash_password(pw: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut rand::thread_rng());
    Argon2::default().hash_password(pw.as_bytes(), &salt).map(|h| h.to_string()).map_err(|e| e.to_string())
}

fn verify_password(hash: &str, pw: &str) -> bool {
    PasswordHash::new(hash).map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok()).unwrap_or(false)
}

fn new_session(app: &App) -> String {
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    let tok = hex::encode(b);
    app.sessions.lock().unwrap().insert(tok.clone(), Instant::now());
    tok
}

// ------------------------------------------------------------------ handlers: session

async fn index() -> Response {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], Html(DASHBOARD)).into_response()
}

async fn static_asset(path: &'static str, ctype: &'static str, body: &'static [u8]) -> Response {
    let _ = path;
    ([(header::CONTENT_TYPE, ctype), (header::CACHE_CONTROL, "no-cache")], body.to_vec()).into_response()
}

async fn api_session(State(app): State<Shared>, headers: HeaderMap, ConnectInfo(peer): ConnectInfo<SocketAddr>) -> Json<Value> {
    let setup = app.cfg.lock().unwrap().user.is_none();
    Json(json!({ "setup": setup, "loggedIn": is_authed(&app, &headers), "lan": is_lan(&headers, &peer), "version": VERSION }))
}

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

async fn api_setup(State(app): State<Shared>, headers: HeaderMap, ConnectInfo(peer): ConnectInfo<SocketAddr>, Json(c): Json<Credentials>) -> Res {
    require_lan(&headers, &peer)?;
    let username = c.username.trim().to_string();
    if username.len() < 3 || username.len() > 40 {
        return Err(fail(StatusCode::BAD_REQUEST, "Username must be 3 to 40 characters"));
    }
    if c.password.len() < 8 {
        return Err(fail(StatusCode::BAD_REQUEST, "Password must be at least 8 characters"));
    }
    if app.cfg.lock().unwrap().user.is_some() {
        return Err(fail(StatusCode::CONFLICT, "A login already exists"));
    }
    let pw = c.password.clone();
    let hash = tokio::task::spawn_blocking(move || hash_password(&pw)).await.unwrap().map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    {
        let mut cfg = app.cfg.lock().unwrap();
        if cfg.user.is_some() {
            return Err(fail(StatusCode::CONFLICT, "A login already exists"));
        }
        cfg.user = Some(User { username, hash });
    }
    save_config(&app).map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let tok = new_session(&app);
    let mut resp = Json(json!({ "ok": true })).into_response();
    resp.headers_mut().insert(header::SET_COOKIE, session_cookie(&tok, &headers, SESSION_SECS));
    Ok(resp)
}

async fn api_login(State(app): State<Shared>, headers: HeaderMap, ConnectInfo(peer): ConnectInfo<SocketAddr>, Json(c): Json<Credentials>) -> Res {
    let key = client_key(&headers, &peer);
    {
        let mut f = app.login_fails.lock().unwrap();
        f.retain(|_, (_, t)| t.elapsed() < Duration::from_secs(15 * 60));
        if f.get(&key).map(|(n, _)| *n >= 5).unwrap_or(false) {
            return Err(fail(StatusCode::TOO_MANY_REQUESTS, "Too many attempts. Try again in 15 minutes."));
        }
    }
    let candidates: Vec<User> = {
        let cfg = app.cfg.lock().unwrap();
        cfg.user.iter().chain(cfg.extra_users.iter()).filter(|u| u.username.eq_ignore_ascii_case(c.username.trim())).cloned().collect()
    };
    // Verify on a blocking thread: Argon2 is deliberately slow.
    let ok = match candidates.into_iter().next() {
        Some(u) => {
            let pw = c.password.clone();
            tokio::task::spawn_blocking(move || verify_password(&u.hash, &pw)).await.unwrap_or(false)
        }
        None => false,
    };
    if !ok {
        let mut f = app.login_fails.lock().unwrap();
        let e = f.entry(key).or_insert((0, Instant::now()));
        e.0 += 1;
        e.1 = Instant::now();
        return Err(fail(StatusCode::UNAUTHORIZED, "Wrong username or password"));
    }
    app.login_fails.lock().unwrap().remove(&key);
    let tok = new_session(&app);
    let mut resp = Json(json!({ "ok": true })).into_response();
    resp.headers_mut().insert(header::SET_COOKIE, session_cookie(&tok, &headers, SESSION_SECS));
    Ok(resp)
}

async fn api_logout(State(app): State<Shared>, headers: HeaderMap) -> Response {
    if let Some(tok) = cookie_value(&headers, "sv_session") {
        app.sessions.lock().unwrap().remove(&tok);
    }
    let mut resp = Json(json!({ "ok": true })).into_response();
    resp.headers_mut().insert(header::SET_COOKIE, session_cookie("", &headers, 0));
    resp
}

// ------------------------------------------------------------------ handlers: dashboard data

async fn api_state(State(app): State<Shared>, headers: HeaderMap) -> Res {
    require_auth(&app, &headers)?;
    app.last_view.store(now_secs(), Ordering::Relaxed);
    let cfg = app.cfg.lock().unwrap().clone();
    let live = app.live.lock().unwrap().clone();
    let now = now_secs();
    let printers: Vec<Value> = cfg
        .printers
        .iter()
        .map(|sp| {
            let l = live.get(&sp.printer.id).cloned().unwrap_or_default();
            json!({
                "id": sp.printer.id,
                "name": sp.printer.name,
                "kind": sp.printer.kind,
                "hasCamera": has_camera(&sp.printer.kind),
                "status": l.status,
                "statusAgeSec": l.status_at.map(|t| now.saturating_sub(t)),
                "cameraAgeSec": l.camera_at.map(|t| now.saturating_sub(t)),
                "cameraError": l.camera_error,
            })
        })
        .collect();
    Ok(Json(json!({ "printers": printers })).into_response())
}

fn has_camera(kind: &str) -> bool {
    printer_core::camera_supported(kind) && kind != "anycubic"
}

async fn api_camera(State(app): State<Shared>, headers: HeaderMap, AxPath(id): AxPath<String>) -> Result<Response, StatusCode> {
    if !is_authed(&app, &headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    app.last_view.store(now_secs(), Ordering::Relaxed);
    let frame = app.live.lock().unwrap().get(&id).and_then(|l| l.camera.clone()).ok_or(StatusCode::NOT_FOUND)?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "no-store")], frame.as_ref().clone()).into_response())
}

// ------------------------------------------------------------------ handlers: pairing + sync (LAN only)

async fn api_pair_start(State(app): State<Shared>, headers: HeaderMap, ConnectInfo(peer): ConnectInfo<SocketAddr>) -> Res {
    require_lan(&headers, &peer)?;
    require_auth(&app, &headers)?;
    let code = pairing::random_code();
    *app.pair.lock().unwrap() = Some(PairCode { code: code.clone(), expires: Instant::now() + Duration::from_secs(600), fails: 0 });
    let shown = format!("{}-{}", &code[..4], &code[4..]);
    Ok(Json(json!({ "code": shown, "expiresInSec": 600 })).into_response())
}

fn apply_payload(app: &Shared, payload: SyncPayload) -> Result<usize, String> {
    let mut stored = Vec::new();
    for sp in payload.printers {
        let name = sp.name.trim().to_string();
        let host = sp.host.trim().to_string();
        if name.is_empty() || !printer_core::KINDS.contains(&sp.kind.as_str()) || !printer_core::valid_host(&host) {
            continue; // skip anything malformed rather than failing the whole sync
        }
        let id: String = sp.id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(64).collect();
        if id.is_empty() {
            continue;
        }
        stored.push(StoredPrinter {
            printer: Printer { id, name, kind: sp.kind, host, serial: sp.serial.trim().to_string() },
            secret: sp.secret,
        });
    }
    let count = stored.len();
    app.cfg.lock().unwrap().printers = stored;
    save_config(app)?;
    reload_workers(app);
    Ok(count)
}

async fn api_pair(State(app): State<Shared>, headers: HeaderMap, ConnectInfo(peer): ConnectInfo<SocketAddr>, Json(env): Json<Envelope>) -> Res {
    require_lan(&headers, &peer)?;
    let code = {
        let mut guard = app.pair.lock().unwrap();
        match guard.as_mut() {
            Some(p) if p.expires > Instant::now() && p.fails < 5 => p.code.clone(),
            _ => {
                *guard = None;
                return Err(fail(StatusCode::FORBIDDEN, "No active pairing code. Open the connector dashboard and press 'Pair with desktop'."));
            }
        }
    };
    let code_for_open = code.clone();
    let opened = tokio::task::spawn_blocking(move || pairing::open(&pairing::kdf(&code_for_open), &env)).await.map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    let plain = match opened {
        Ok(p) => p,
        Err(_) => {
            let mut guard = app.pair.lock().unwrap();
            let burned = guard.as_mut().map(|p| { p.fails += 1; p.fails >= 5 }).unwrap_or(false);
            if burned {
                *guard = None;
            }
            return Err(fail(StatusCode::FORBIDDEN, if burned { "Too many wrong codes. Generate a new code." } else { "Wrong pairing code" }));
        }
    };
    let payload: SyncPayload = serde_json::from_slice(&plain).map_err(|_| fail(StatusCode::BAD_REQUEST, "Bad payload"))?;
    let count = apply_payload(&app, payload).map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let token = pairing::random_token();
    app.cfg.lock().unwrap().sync_token = Some(token.clone());
    save_config(&app).map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    *app.pair.lock().unwrap() = None; // one use
    let reply = serde_json::to_vec(&PairReply { sync_token: token }).unwrap();
    let sealed = tokio::task::spawn_blocking(move || pairing::seal(&pairing::kdf(&code), &reply)).await.unwrap().map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let mut body = serde_json::to_value(sealed).unwrap();
    body["count"] = json!(count);
    Ok(Json(body).into_response())
}

async fn api_sync(State(app): State<Shared>, headers: HeaderMap, ConnectInfo(peer): ConnectInfo<SocketAddr>, Json(env): Json<Envelope>) -> Res {
    require_lan(&headers, &peer)?;
    let token = app.cfg.lock().unwrap().sync_token.clone().ok_or_else(|| fail(StatusCode::FORBIDDEN, "Not paired yet"))?;
    let given = headers.get("x-sync-id").and_then(|v| v.to_str().ok()).unwrap_or("");
    if given != pairing::token_id(&token) {
        return Err(fail(StatusCode::FORBIDDEN, "This computer is not paired with this connector. Pair again."));
    }
    let plain = tokio::task::spawn_blocking(move || pairing::open(&pairing::kdf(&token), &env)).await.unwrap().map_err(|_| fail(StatusCode::FORBIDDEN, "Could not decrypt"))?;
    let payload: SyncPayload = serde_json::from_slice(&plain).map_err(|_| fail(StatusCode::BAD_REQUEST, "Bad payload"))?;
    let count = apply_payload(&app, payload).map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    Ok(Json(json!({ "ok": true, "count": count })).into_response())
}

/// Lets the desktop check the address really is a connector before asking for a code.
async fn api_hello(State(app): State<Shared>, headers: HeaderMap, ConnectInfo(peer): ConnectInfo<SocketAddr>) -> Res {
    require_lan(&headers, &peer)?;
    let cfg = app.cfg.lock().unwrap();
    Ok(Json(json!({ "app": "shiftvault-connector", "version": VERSION, "setup": cfg.user.is_none(), "printers": cfg.printers.len(), "paired": cfg.sync_token.is_some() })).into_response())
}

// ------------------------------------------------------------------ background polling

fn reload_workers(app: &Shared) {
    let gen = app.generation.fetch_add(1, Ordering::SeqCst) + 1;
    let printers = app.cfg.lock().unwrap().printers.clone();
    app.live.lock().unwrap().retain(|id, _| printers.iter().any(|p| &p.printer.id == id));
    for (i, sp) in printers.into_iter().enumerate() {
        let a = app.clone();
        let sp2 = sp.clone();
        let delay = Duration::from_millis(700 * i as u64);
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            status_loop(a, sp2, gen).await;
        });
        if has_camera(&sp.printer.kind) {
            let a = app.clone();
            let delay = Duration::from_millis(1500 + 900 * i as u64);
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                camera_loop(a, sp, gen).await;
            });
        }
    }
}

async fn status_loop(app: Shared, sp: StoredPrinter, gen: u64) {
    while app.generation.load(Ordering::SeqCst) == gen {
        let st = printer_core::status_or_offline(&sp.printer, &sp.secret).await;
        if app.generation.load(Ordering::SeqCst) != gen {
            return;
        }
        {
            let mut live = app.live.lock().unwrap();
            let l = live.entry(sp.printer.id.clone()).or_default();
            l.status = st;
            l.status_at = Some(now_secs());
        }
        tokio::time::sleep(STATUS_EVERY).await;
    }
}

async fn camera_loop(app: Shared, sp: StoredPrinter, gen: u64) {
    while app.generation.load(Ordering::SeqCst) == gen {
        let watched = now_secs().saturating_sub(app.last_view.load(Ordering::Relaxed)) < VIEWER_WINDOW.as_secs();
        if watched {
            let r = printer_core::camera_for(&sp.printer, &sp.secret).await;
            if app.generation.load(Ordering::SeqCst) != gen {
                return;
            }
            let mut live = app.live.lock().unwrap();
            let l = live.entry(sp.printer.id.clone()).or_default();
            match r {
                Ok(bytes) => {
                    l.camera = Some(Arc::new(bytes));
                    l.camera_at = Some(now_secs());
                    l.camera_error.clear();
                }
                Err(e) => l.camera_error = e,
            }
        }
        tokio::time::sleep(CAMERA_EVERY).await;
    }
}

// ------------------------------------------------------------------ main

#[tokio::main]
async fn main() {
    let dir = PathBuf::from(std::env::var("SV_DATA_DIR").unwrap_or_else(|_| "./data".into()));
    let port: u16 = std::env::var("SV_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8787);

    let app = Arc::new(App {
        cfg: Mutex::new(load_config(&dir)),
        dir,
        sessions: Mutex::new(HashMap::new()),
        live: Mutex::new(HashMap::new()),
        pair: Mutex::new(None),
        login_fails: Mutex::new(HashMap::new()),
        last_view: AtomicU64::new(0),
        generation: AtomicU64::new(0),
    });

    // `shiftvault-connector reset-login` forgets the username/password so setup can be run again.
    match std::env::args().nth(1).as_deref() {
        Some("reset-login") => {
            app.cfg.lock().unwrap().user = None;
            match save_config(&app) {
                Ok(()) => println!("Login cleared. Open the connector on your home network to choose a new username and password."),
                Err(e) => eprintln!("Could not save: {e}"),
            }
            return;
        }
        Some("add-user") => {
            let (Some(name), Some(pw)) = (std::env::args().nth(2), std::env::args().nth(3)) else {
                eprintln!("Usage: shiftvault-connector add-user <username> <password>");
                return;
            };
            if name.trim().len() < 3 || pw.len() < 8 {
                eprintln!("Username needs 3+ characters and password 8+.");
                return;
            }
            let hash = match hash_password(&pw) {
                Ok(h) => h,
                Err(e) => return eprintln!("Could not hash password: {e}"),
            };
            {
                let mut cfg = app.cfg.lock().unwrap();
                let name = name.trim().to_string();
                cfg.extra_users.retain(|u| !u.username.eq_ignore_ascii_case(&name));
                cfg.extra_users.push(User { username: name, hash });
            }
            match save_config(&app) {
                Ok(()) => println!("User added. Restart the connector for it to take effect."),
                Err(e) => eprintln!("Could not save: {e}"),
            }
            return;
        }
        Some("--version") => {
            println!("shiftvault-connector {VERSION}");
            return;
        }
        _ => {}
    }

    reload_workers(&app);

    let router = Router::new()
        .route("/", get(index))
        .route("/manifest.webmanifest", get(|| static_asset("manifest", "application/manifest+json", include_bytes!("../assets/manifest.webmanifest"))))
        .route("/sw.js", get(|| static_asset("sw", "text/javascript; charset=utf-8", include_bytes!("../assets/sw.js"))))
        .route("/icon-192.png", get(|| static_asset("i192", "image/png", include_bytes!("../assets/icon-192.png"))))
        .route("/icon-512.png", get(|| static_asset("i512", "image/png", include_bytes!("../assets/icon-512.png"))))
        .route("/apple-touch-icon.png", get(|| static_asset("apple", "image/png", include_bytes!("../assets/apple-touch-icon.png"))))
        .route("/api/session", get(api_session))
        .route("/api/setup", post(api_setup))
        .route("/api/login", post(api_login))
        .route("/api/logout", post(api_logout))
        .route("/api/state", get(api_state))
        .route("/api/camera/:id", get(api_camera))
        .route("/api/pair/start", post(api_pair_start))
        .route("/api/pair", post(api_pair))
        .route("/api/sync", post(api_sync))
        .route("/api/hello", get(api_hello))
        .with_state(app.clone());

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Could not listen on port {port}: {e}");
            std::process::exit(1);
        }
    };
    println!("ShiftVault Connector {VERSION} listening on http://0.0.0.0:{port}  (data: {})", app.dir.display());
    let _ = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await;
}
