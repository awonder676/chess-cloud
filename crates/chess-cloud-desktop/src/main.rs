#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::env;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
#[cfg(not(windows))]
use tao::window::Icon;
use tao::window::WindowBuilder;
use wry::{WebContext, WebViewBuilder};

const DEFAULT_PORT: u16 = 8787;
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod snapshot;

enum UserEvent {
    ForceClose,
    #[cfg(windows)]
    PageReady { light: bool, capture: bool },
}

#[cfg(not(windows))]
const APP_ICON_RGBA: &[u8] = include_bytes!("icon_64.rgba");

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
use tao::platform::windows::WindowExtWindows;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn show_error_dialog(title: &str, message: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(
            hwnd: isize,
            text: *const u16,
            caption: *const u16,
            utype: u32,
        ) -> i32;
    }
    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONERROR: u32 = 0x0000_0010;
    let t: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let m: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(0, m.as_ptr(), t.as_ptr(), MB_OK | MB_ICONERROR);
    }
}

#[cfg(not(windows))]
fn show_error_dialog(title: &str, message: &str) {
    eprintln!("[{title}] {message}");
}

#[cfg(windows)]
fn set_window_bg_brush(hwnd: isize, r: u8, g: u8, b: u8) {
    #[link(name = "gdi32")]
    extern "system" {
        fn CreateSolidBrush(color: u32) -> isize;
    }
    #[link(name = "user32")]
    extern "system" {
        fn SetClassLongPtrW(hwnd: isize, index: i32, new_long: isize) -> isize;
        fn InvalidateRect(hwnd: isize, rect: *const core::ffi::c_void, erase: i32) -> i32;
    }
    const GCLP_HBRBACKGROUND: i32 = -10;
    let colorref = (r as u32) | ((g as u32) << 8) | ((b as u32) << 16);
    unsafe {
        let brush = CreateSolidBrush(colorref);
        if brush != 0 {
            SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, brush);
            InvalidateRect(hwnd, core::ptr::null(), 1);
        }
    }
}

/// Makes the window fully transparent and click-through, so it vanishes at once but keeps
/// drawing. WebView2 stops drawing in hidden or cloaked windows and may never finish the picture.
#[cfg(windows)]
fn vanish_window(hwnd: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let hwnd = hwnd as windows_sys::Win32::Foundation::HWND;
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let extra = (WS_EX_LAYERED | WS_EX_TRANSPARENT) as isize;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | extra);
        SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA) != 0
    }
}

/// Held by a closing Talon until its process ends, so a quick relaunch does not attach to a
/// backend that is about to stop. The wait is bounded in case the old process hangs.
#[cfg(windows)]
fn hold_closing_lock(wait_ms: u32) -> windows_sys::Win32::Foundation::HANDLE {
    use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
    unsafe {
        let lock = CreateMutexW(std::ptr::null(), 0, windows_sys::core::w!("Local\\TalonClosing"));
        if !lock.is_null() {
            WaitForSingleObject(lock, wait_ms);
        }
        lock
    }
}

#[cfg(windows)]
fn wait_for_closing_talon() {
    use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::ReleaseMutex};
    let lock = hold_closing_lock(3000);
    if !lock.is_null() {
        unsafe {
            ReleaseMutex(lock);
            CloseHandle(lock);
        }
    }
}

fn bridge_exe_name() -> &'static str {
    if cfg!(windows) {
        "chess-cloud-bridge.exe"
    } else {
        "chess-cloud-bridge"
    }
}

/// Resolve the application directory containing packaged resources (`web/`, `chess-cloud-bridge.exe`).
///
/// - In release builds: strictly uses the directory containing `Talon.exe` so shortcuts,
///   arbitrary working directories, or unrelated development trees can never hijack resources.
/// - In debug builds: checks `TALON_DEV_ROOT`, `current_dir`, and executable ancestors for `web/index.html`.
fn resolve_app_dir() -> PathBuf {
    if let Ok(override_root) = env::var("TALON_DEV_ROOT") {
        let p = PathBuf::from(override_root);
        if p.join("web").join("index.html").is_file() {
            return p;
        }
    }

    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from));

    if !cfg!(debug_assertions) {
        if let Some(dir) = exe_dir {
            return dir;
        }
        return env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    }

    // Debug build convenience: locate repository root containing `web/index.html`.
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(ref dir) = exe_dir {
        candidates.push(dir.clone());
        for anc in dir.ancestors().skip(1).take(5) {
            candidates.push(anc.to_path_buf());
        }
    }
    if let Ok(cwd) = env::current_dir() {
        candidates.push(cwd);
    }
    for c in &candidates {
        if c.join("web").join("index.html").is_file() {
            return c.clone();
        }
    }
    exe_dir.unwrap_or_else(|| PathBuf::from("."))
}

/// Resolve the companion `chess-cloud-bridge` executable.
///
/// - In release builds: strictly requires the packaged sibling binary in `app_dir`.
///   Never silently selects an unrelated debug/target binary based on modification time.
/// - In debug builds: checks matching profile directories in deterministic order.
fn resolve_bridge_binary(app_dir: &Path) -> Option<PathBuf> {
    let name = bridge_exe_name();

    if !cfg!(debug_assertions) {
        let packaged = app_dir.join(name);
        return packaged.is_file().then_some(packaged);
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(name));
        }
    }
    candidates.push(app_dir.join("target").join("debug").join(name));
    candidates.push(app_dir.join("target").join("release").join(name));
    candidates.push(app_dir.join(name));

    candidates.into_iter().find(|p| p.is_file())
}

fn dir_is_writable(dir: &Path) -> bool {
    if !dir.exists() {
        if std::fs::create_dir_all(dir).is_err() {
            return false;
        }
    }
    let probe = dir.join(format!(".talon_write_test_{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn default_user_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = env::var("LOCALAPPDATA") {
            if !local.is_empty() {
                return PathBuf::from(local).join("Talon").join("data");
            }
        }
        if let Ok(roaming) = env::var("APPDATA") {
            if !roaming.is_empty() {
                return PathBuf::from(roaming).join("Talon").join("data");
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = env::var("XDG_DATA_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("talon");
            }
        }
        if let Ok(home) = env::var("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home).join(".local").join("share").join("talon");
            }
        }
    }
    env::temp_dir().join("talon-data")
}

/// Resolve the writable root directory for user data (`MyWork/`, `db/`, `desktop_settings.json`).
///
/// Strategy:
/// 1. Explicit `TALON_DATA_DIR` environment override.
/// 2. Portable / existing local `data/` mode: if `<app_dir>/portable.txt` exists OR
///    `<app_dir>/data` already exists, and `<app_dir>/data` is writable, use `<app_dir>/data`.
/// 3. Standard per-user mode: `%LOCALAPPDATA%\Talon\data` (Windows) or `~/.local/share/talon` (Unix).
fn resolve_data_dir(app_dir: &Path, user_fallback: PathBuf) -> (PathBuf, bool) {
    if let Ok(explicit) = env::var("TALON_DATA_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return (PathBuf::from(trimmed), false);
        }
    }

    let portable_marker = app_dir.join("portable.txt").is_file();
    let local_data = app_dir.join("data");
    if (portable_marker || local_data.is_dir()) && dir_is_writable(&local_data) {
        return (local_data, portable_marker);
    }

    (user_fallback, false)
}

fn webview_data_dir(data_dir: &Path, portable_mode: bool) -> PathBuf {
    if portable_mode {
        let portable_wv = data_dir.join("cache").join("webview");
        if dir_is_writable(&portable_wv) {
            return portable_wv;
        }
    }
    if let Ok(local) = env::var("LOCALAPPDATA") {
        if !local.is_empty() {
            // Preserve legacy WebView2 profile (and user's localStorage) if it already exists.
            let legacy = PathBuf::from(&local).join("chess-cloud").join("webview");
            if legacy.is_dir() {
                return legacy;
            }
            return PathBuf::from(local).join("Talon").join("webview");
        }
    }
    if let Ok(home) = env::var("HOME") {
        if !home.is_empty() {
            let legacy = PathBuf::from(&home).join(".chess-cloud").join("webview");
            if legacy.is_dir() {
                return legacy;
            }
            return PathBuf::from(home).join(".talon").join("webview");
        }
    }
    env::temp_dir().join("talon-webview")
}

// --- Zero-dependency JSON helpers for desktop_settings.json & /api/talon/identity ---

fn find_json_value<'a>(txt: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let pos = txt.find(&needle)?;
    let rest = &txt[pos + needle.len()..];
    let colon = rest.find(':')?;
    Some(rest[colon + 1..].trim_start())
}

fn parse_json_bool(txt: &str, key: &str) -> Option<bool> {
    let v = find_json_value(txt, key)?;
    if v.starts_with("true") {
        Some(true)
    } else if v.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn parse_json_u32(txt: &str, key: &str) -> Option<u32> {
    let v = find_json_value(txt, key)?;
    let digits: String = v.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

fn parse_json_str(txt: &str, key: &str) -> Option<String> {
    let v = find_json_value(txt, key)?;
    if !v.starts_with('"') {
        return None;
    }
    let mut out = String::new();
    let mut chars = v[1..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                }
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

fn read_settings_text(data_dir: &Path) -> String {
    std::fs::read_to_string(data_dir.join("desktop_settings.json")).unwrap_or_default()
}

// --- Clean, User-Agnostic Engine Detection ---

fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn find_matching_file_in_dir(dir: &Path, prefix_lower: &str, ext_lower: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut matches: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            if !p.is_file() {
                return false;
            }
            let fname = p
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            fname.starts_with(prefix_lower) && (ext_lower.is_empty() || fname.ends_with(ext_lower))
        })
        .collect();
    matches.sort();
    matches.into_iter().next()
}

fn detect_local_stockfish(app_dir: &Path, data_dir: &Path, settings_txt: &str) -> Option<String> {
    if let Ok(v) = env::var("STOCKFISH_BIN") {
        let trimmed = v.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_file() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(cfg_bin) = parse_json_str(settings_txt, "stockfish_bin") {
        let trimmed = cfg_bin.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_file() {
            return Some(trimmed.to_string());
        }
    }

    let exe_ext = if cfg!(windows) { ".exe" } else { "" };
    let search_dirs = [
        app_dir.join("engines"),
        data_dir.join("engines"),
        app_dir.to_path_buf(),
    ];
    for dir in &search_dirs {
        let exact = dir.join(format!("stockfish{exe_ext}"));
        if exact.is_file() {
            return Some(exact.to_string_lossy().into_owned());
        }
        if let Some(found) = find_matching_file_in_dir(dir, "stockfish", exe_ext) {
            return Some(found.to_string_lossy().into_owned());
        }
    }

    let path_names: &[&str] = if cfg!(windows) {
        &["stockfish.exe"]
    } else {
        &["stockfish"]
    };
    if let Some(found) = find_in_path(path_names) {
        return Some(found.to_string_lossy().into_owned());
    }
    None
}

fn detect_local_lc0(app_dir: &Path, data_dir: &Path, settings_txt: &str) -> Option<(String, String)> {
    let exe_ext = if cfg!(windows) { ".exe" } else { "" };
    let bin = env::var("LC0_BIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && Path::new(s).is_file())
        .or_else(|| {
            parse_json_str(settings_txt, "lc0_bin")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && Path::new(s).is_file())
        })
        .or_else(|| {
            for dir in [app_dir.join("engines"), data_dir.join("engines")] {
                let exact = dir.join(format!("lc0{exe_ext}"));
                if exact.is_file() {
                    return Some(exact.to_string_lossy().into_owned());
                }
            }
            None
        })
        .or_else(|| {
            let names: &[&str] = if cfg!(windows) { &["lc0.exe"] } else { &["lc0"] };
            find_in_path(names).map(|p| p.to_string_lossy().into_owned())
        })?;

    let weights = env::var("LC0_WEIGHTS")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && Path::new(s).is_file())
        .or_else(|| {
            parse_json_str(settings_txt, "lc0_weights")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && Path::new(s).is_file())
        })
        .or_else(|| {
            let mut dirs = vec![app_dir.join("engines"), data_dir.join("engines")];
            if let Some(parent) = Path::new(&bin).parent() {
                dirs.push(parent.to_path_buf());
            }
            for dir in dirs {
                if let Some(w) = find_matching_file_in_dir(&dir, "", ".pb.gz") {
                    return Some(w.to_string_lossy().into_owned());
                }
            }
            None
        })
        .unwrap_or_default();

    Some((bin, weights))
}

// --- Safe Port & Instance Discovery ---

fn pick_ephemeral_port() -> Option<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
    listener.local_addr().ok().map(|a| a.port())
}

fn port_is_free(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

fn generate_instance_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    format!("talon-{pid}-{nanos:x}")
}

fn normalize_path_for_compare(p: &Path) -> String {
    let canon = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = canon.to_string_lossy().replace('/', "\\");
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    if cfg!(windows) {
        stripped.trim_end_matches('\\').to_ascii_lowercase()
    } else {
        stripped.trim_end_matches('/').to_string()
    }
}

fn identity_matches_workspace(body: &str, expected_version: &str, expected_data_dir: &Path) -> bool {
    if parse_json_str(body, "app").as_deref() != Some("talon") {
        return false;
    }
    if parse_json_str(body, "version").as_deref() != Some(expected_version) {
        return false;
    }
    let Some(remote_data_dir) = parse_json_str(body, "data_dir") else {
        return false;
    };
    normalize_path_for_compare(Path::new(&remote_data_dir))
        == normalize_path_for_compare(expected_data_dir)
}

fn probe_existing_talon_bridge(port: u16, expected_data_dir: &Path) -> bool {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(150)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(150)));
    let req = format!(
        "GET /api/talon/identity HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = String::new();
    if stream.read_to_string(&mut buf).is_err() {
        return false;
    }
    if !buf.starts_with("HTTP/1.1 200") && !buf.starts_with("HTTP/1.0 200") {
        return false;
    }
    let body = buf.split("\r\n\r\n").nth(1).unwrap_or("");
    identity_matches_workspace(body, APP_VERSION, expected_data_dir)
}

struct BridgeLaunch {
    port: u16,
    child: Option<Child>,
    instance_token: Option<String>,
}

fn start_or_attach_bridge(
    app_dir: &Path,
    bridge_bin: &Path,
    data_dir: &Path,
    settings_txt: &str,
) -> Result<BridgeLaunch, String> {
    // 1. Check preferred port 8787 first.
    let port = if port_is_free(DEFAULT_PORT) {
        DEFAULT_PORT
    } else if probe_existing_talon_bridge(DEFAULT_PORT, data_dir) {
        // Compatible Talon bridge for the exact same workspace is already running; attach safely
        // without taking ownership of its lifecycle.
        return Ok(BridgeLaunch {
            port: DEFAULT_PORT,
            child: None,
            instance_token: None,
        });
    } else {
        // Port 8787 is occupied by an unrelated app, another version, or a different workspace.
        pick_ephemeral_port().ok_or_else(|| {
            "Could not allocate a free local TCP port on 127.0.0.1 for Talon's backend.".to_string()
        })?
    };

    let token = generate_instance_token();

    // Resolve MyWork and Reference DB locations cleanly (env > settings > data_dir defaults).
    let (mywork_dir, mywork_is_custom) = if let Ok(v) = env::var("MYWORK_DIR") {
        let t = v.trim();
        if !t.is_empty() {
            (PathBuf::from(t), true)
        } else {
            (data_dir.join("MyWork"), false)
        }
    } else if let Some(v) = parse_json_str(settings_txt, "mywork_dir") {
        let t = v.trim();
        if !t.is_empty() {
            (PathBuf::from(t), true)
        } else {
            (data_dir.join("MyWork"), false)
        }
    } else {
        (data_dir.join("MyWork"), false)
    };

    let db_dir = env::var("CHESS_CLOUD_DB_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            parse_json_str(settings_txt, "db_dir")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| data_dir.join("db"));

    let mut cmd = Command::new(bridge_bin);
    cmd.current_dir(app_dir)
        .env("BRIDGE_BIND", format!("127.0.0.1:{port}"))
        .env("WEB_DIR", app_dir.join("web"))
        .env("TALON_DATA_DIR", data_dir)
        .env("MYWORK_DIR", &mywork_dir)
        .env("TALON_INSTANCE_TOKEN", &token)
        .env("AUTO_SHUTDOWN_MINUTES", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    if mywork_is_custom {
        cmd.env("MYWORK_DIR_CUSTOM", "1");
    }

    if db_dir.join("meta.json").is_file() {
        cmd.env("CHESS_CLOUD_DB_DIR", &db_dir);
    } else {
        cmd.env("CHESS_CLOUD_DB_DIR", "");
    }

    if let Some(sf) = detect_local_stockfish(app_dir, data_dir, settings_txt) {
        cmd.env("STOCKFISH_BIN", sf);
        if env::var("STOCKFISH_THREADS").is_err() {
            if let Some(threads) = parse_json_u32(settings_txt, "stockfish_threads") {
                if threads > 0 {
                    cmd.env("STOCKFISH_THREADS", threads.clamp(1, 512).to_string());
                }
            }
        }
        if env::var("STOCKFISH_HASH_MB").is_err() {
            let hash = parse_json_u32(settings_txt, "stockfish_hash_mb")
                .unwrap_or(128)
                .clamp(16, 4096);
            cmd.env("STOCKFISH_HASH_MB", hash.to_string());
        }
    } else {
        cmd.env("STOCKFISH_BIN", "");
    }

    if let Some((lc0_bin, lc0_weights)) = detect_local_lc0(app_dir, data_dir, settings_txt) {
        cmd.env("LC0_BIN", lc0_bin);
        cmd.env("LC0_WEIGHTS", lc0_weights);
        if env::var("LC0_BACKEND").is_err() {
            let backend = parse_json_str(settings_txt, "lc0_backend").unwrap_or_default();
            cmd.env("LC0_BACKEND", backend.trim());
        }
    } else {
        cmd.env("LC0_BIN", "");
        cmd.env("LC0_WEIGHTS", "");
        cmd.env("LC0_BACKEND", "");
    }

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let child = cmd.spawn().map_err(|e| {
        format!(
            "Failed to launch Talon's local backend ({}): {e}",
            bridge_bin.display()
        )
    })?;

    Ok(BridgeLaunch {
        port,
        child: Some(child),
        instance_token: Some(token),
    })
}

fn wait_for_bridge_ready(child: &mut Child, port: u16, timeout: Duration) -> Result<(), String> {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "Talon's local backend exited unexpectedly during startup (status: {status})."
            ));
        }
        if TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    Err(format!(
        "Talon's local backend did not respond on 127.0.0.1:{port} within {} ms.",
        timeout.as_millis()
    ))
}

fn graceful_shutdown_bridge(child: &mut Child, port: u16, instance_token: Option<&str>) {
    // Ask the local bridge to shut down cleanly so it can destroy any managed Vast.ai instances
    // before exiting (~15ms when idle, ~0.5-1.5s when tearing down a cloud rental).
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    if let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(400)) {
        let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));
        let body = r#"{"destroy_vast_instance":true}"#;
        let token_hdr = instance_token
            .map(|t| format!("X-Talon-Instance-Token: {t}\r\n"))
            .unwrap_or_default();
        let req = format!(
            "POST /shutdown HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{token_hdr}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        if stream.write_all(req.as_bytes()).is_ok() {
            let _ = stream.flush();
            // Window is already hidden (<1ms perceived close); allow up to 15s for bounded cloud
            // cleanup retries while idle local bridges still exit in ~15ms.
            let deadline = Instant::now() + Duration::from_millis(15_000);
            while Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                    Err(_) => break,
                }
            }
        }
    }
    kill_process_tree_async(child);
}

fn kill_process_tree_async(child: &mut Child) {
    #[cfg(windows)]
    {
        // Spawn detached taskkill /F /T so any child Stockfish/Lc0 processes die immediately
        // without blocking the UI thread on close.
        let pid = child.id().to_string();
        let mut tk = Command::new("taskkill");
        tk.args(["/F", "/T", "/PID", &pid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let _ = tk.spawn();
    }
    let _ = child.kill();
}

fn main() {
    let app_dir = resolve_app_dir();
    let web_index = app_dir.join("web").join("index.html");
    let bridge_bin = match resolve_bridge_binary(&app_dir) {
        Some(p) => p,
        None => {
            show_error_dialog(
                "Talon — Missing Application Component",
                &format!(
                    "Could not find {} next to Talon.\n\nExpected location:\n{}\n\nPlease extract the complete Talon release archive into one folder and launch Talon.exe from there.",
                    bridge_exe_name(),
                    app_dir.join(bridge_exe_name()).display()
                ),
            );
            return;
        }
    };
    if !web_index.is_file() {
        show_error_dialog(
            "Talon — Missing Interface Assets",
            &format!(
                "Could not find Talon's web interface files.\n\nExpected location:\n{}\n\nPlease make sure the 'web' folder is kept next to Talon.exe.",
                web_index.display()
            ),
        );
        return;
    }

    let (data_dir, portable_mode) = resolve_data_dir(&app_dir, default_user_data_dir());
    let _ = std::fs::create_dir_all(&data_dir);
    let settings_txt = read_settings_text(&data_dir);

    // Apply optional Low-RAM WebView2 GPU disable flag BEFORE WebContext/WebView2 initializes.
    if parse_json_bool(&settings_txt, "disable_gpu").unwrap_or(false) {
        env::set_var(
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
            "--disable-gpu --disable-gpu-compositing",
        );
    }

    #[cfg(windows)]
    wait_for_closing_talon();

    // Kick off bridge startup immediately in parallel with window + WebView2 creation.
    let mut launch = match start_or_attach_bridge(&app_dir, &bridge_bin, &data_dir, &settings_txt) {
        Ok(l) => l,
        Err(msg) => {
            show_error_dialog("Talon — Startup Error", &msg);
            return;
        }
    };

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let wb = WindowBuilder::new()
        .with_title("Talon")
        .with_inner_size(LogicalSize::new(1440.0, 900.0))
        .with_maximized(true);
    #[cfg(not(windows))]
    let wb = {
        if let Ok(app_icon) = Icon::from_rgba(APP_ICON_RGBA.to_vec(), 64, 64) {
            wb.with_window_icon(Some(app_icon))
        } else {
            wb
        }
    };
    let window = wb
        .build(&event_loop)
        .expect("failed to create Talon window");

    let wv_dir = webview_data_dir(&data_dir, portable_mode);
    let _ = std::fs::create_dir_all(&wv_dir);
    #[cfg(windows)]
    let theme_marker = wv_dir.join("talon-light");
    #[cfg(windows)]
    let light = theme_marker.is_file();
    #[cfg(windows)]
    let background = if light { (255, 255, 255, 255) } else { (27, 27, 27, 255) };
    #[cfg(not(windows))]
    let background = (221, 226, 235, 255);
    #[cfg(windows)]
    let cache = snapshot::Cache::new(
        &data_dir,
        &settings_txt,
        (window.scale_factor() * 96.0).round() as u32,
        launch.port,
    );
    #[cfg(windows)]
    let mut preview = {
        set_window_bg_brush(window.hwnd(), background.0, background.1, background.2);
        startup::Preview::show(window.hwnd(), window.scale_factor(), light, cache.as_ref())
    };
    #[cfg(windows)]
    let startup_size = window.inner_size();
    let mut web_context = WebContext::new(Some(wv_dir));

    // Confirm our spawned bridge is listening before navigating WebView2 (typically ~15ms).
    if let Some(ref mut child) = launch.child {
        if let Err(err) = wait_for_bridge_ready(child, launch.port, Duration::from_millis(2500)) {
            if let Some(mut c) = launch.child.take() {
                kill_process_tree_async(&mut c);
            }
            show_error_dialog("Talon — Backend Startup Failed", &err);
            return;
        }
    }

    let url = format!("http://127.0.0.1:{}", launch.port);
    #[cfg(windows)]
    let close_proxy = event_loop.create_proxy();
    let builder = WebViewBuilder::with_web_context(&mut web_context);
    #[cfg(windows)]
    let builder = builder
        .with_visible(preview.is_none())
        .with_initialization_script(include_str!("startup.js"));
    let webview = match builder
        .with_background_color(background)
        .with_url(&url)
        // Talon opens boards in tabs. Suppress browser windows requested by web content.
        .with_new_window_req_handler(|_| false)
        .with_devtools(cfg!(debug_assertions))
        .with_ipc_handler(move |req| {
            #[cfg(windows)]
            if let Some(("library-ready" | "library-snapshot", "light" | "dark")) =
                req.body().split_once(':')
            {
                let _ = proxy.send_event(UserEvent::PageReady {
                    light: req.body().ends_with(":light"),
                    capture: req.body().starts_with("library-snapshot:"),
                });
            }
            if req.body().trim() == "app-close-confirm" {
                let _ = proxy.send_event(UserEvent::ForceClose);
            }
        })
        .build(&window)
    {
        Ok(wv) => wv,
        Err(err) => {
            if let Some(mut c) = launch.child.take() {
                graceful_shutdown_bridge(&mut c, launch.port, launch.instance_token.as_deref());
            }
            show_error_dialog(
                "Talon — WebView2 Runtime Required",
                &format!(
                    "Talon could not initialize its desktop view:\n{err}\n\nOn Windows, please install Microsoft Edge WebView2 Runtime (Evergreen Standalone Installer) from:\nhttps://developer.microsoft.com/en-us/microsoft-edge/webview2/"
                ),
            );
            return;
        }
    };

    // Wry creates its child above existing siblings. Let it render behind the
    // preview while the page loads, including requestAnimationFrame callbacks.
    #[cfg(windows)]
    if let Some(cover) = &preview {
        cover.raise();
        if let Err(err) = webview.set_visible(true) {
            if let Some(mut child) = launch.child.take() {
                graceful_shutdown_bridge(&mut child, launch.port, launch.instance_token.as_deref());
            }
            show_error_dialog(
                "Talon — Startup Error",
                &format!("Could not show the interface: {err}"),
            );
            return;
        }
        cover.repaint();
    }

    let bridge_port = launch.port;
    let instance_token = launch.instance_token;
    let mut bridge_child = launch.child;

    #[cfg(windows)]
    let deadline = Instant::now() + Duration::from_secs(2);
    #[cfg(windows)]
    let mut startup_captured = false;
    // Set while the hidden window takes the picture for the next startup.
    #[cfg(windows)]
    let mut closing_until: Option<Instant> = None;
    #[cfg(windows)]
    let mut close_timed_out = false;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        #[cfg(windows)]
        if preview.is_some() {
            if Instant::now() >= deadline {
                preview.take();
            } else {
                *control_flow = ControlFlow::WaitUntil(deadline);
            }
        }
        #[cfg(windows)]
        if let Some(limit) = closing_until {
            *control_flow = ControlFlow::WaitUntil(limit);
            if Instant::now() >= limit && !close_timed_out {
                // Sent once: repeating it from every event would keep the loop from ending.
                close_timed_out = true;
                let _ = close_proxy.send_event(UserEvent::ForceClose);
            }
        }
        match event {
            #[cfg(windows)]
            Event::UserEvent(UserEvent::PageReady { light: is_light, capture }) => {
                preview.take();
                if closing_until.is_some() {
                    let proxy = close_proxy.clone();
                    let started = capture
                        && cache.clone().is_some_and(|target| {
                            target
                                .capture(&webview, &url, move || {
                                    let _ = proxy.send_event(UserEvent::ForceClose);
                                })
                                .is_ok()
                        });
                    if !started {
                        let _ = close_proxy.send_event(UserEvent::ForceClose);
                    }
                    return;
                }
                if capture && !startup_captured {
                    if let Some(target) = cache.clone() {
                        let _ = target.capture(&webview, &url, || {});
                    }
                }
                startup_captured = true;
                if is_light != theme_marker.is_file() {
                    if is_light {
                        let _ = std::fs::write(&theme_marker, b"");
                    } else {
                        let _ = std::fs::remove_file(&theme_marker);
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                // Ask the UI to cycle through any unsaved boards (Save / OK / Cancel).
                // If no boards are dirty, JS immediately posts `app-close-confirm` (<2ms).
                let script = "if (typeof window.__talonRequestAppClose === 'function') { window.__talonRequestAppClose(); } else if (window.ipc) { window.ipc.postMessage('app-close-confirm'); }";
                if webview.evaluate_script(script).is_err() {
                    window.set_visible(false);
                    if let Some(mut child) = bridge_child.take() {
                        graceful_shutdown_bridge(&mut child, bridge_port, instance_token.as_deref());
                    }
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(UserEvent::ForceClose) => {
                // The window vanishes immediately (<1ms perceived close), before any cleanup.
                // First refresh the startup picture out of sight. The next launch opens at the
                // startup size, so a picture of any other size would not be used.
                #[cfg(windows)]
                if closing_until.is_none() {
                    let limit = Instant::now() + Duration::from_millis(1500);
                    closing_until = Some(limit);
                    if cache.is_some()
                        && window.inner_size() == startup_size
                        && vanish_window(window.hwnd())
                        && webview
                            .evaluate_script("window.name = 'talon-closing'; location.reload();")
                            .is_ok()
                    {
                        let _ = window.set_skip_taskbar(true);
                        hold_closing_lock(0);
                        *control_flow = ControlFlow::WaitUntil(limit);
                        return;
                    }
                }
                // Hidden before graceful bridge & Vast cleanup, which can take longer.
                window.set_visible(false);
                if let Some(mut child) = bridge_child.take() {
                    graceful_shutdown_bridge(&mut child, bridge_port, instance_token.as_deref());
                }
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                if let Some(mut child) = bridge_child.take() {
                    graceful_shutdown_bridge(&mut child, bridge_port, instance_token.as_deref());
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_parsers_handle_booleans_numbers_and_escaped_unicode_paths() {
        let json = r#"{
            "disable_gpu": true,
            "stockfish_hash_mb": 256,
            "stockfish_threads": 6,
            "mywork_dir": "C:\\Users\\José María\\Chess Prep\\MyWork",
            "lc0_backend": "cuda-auto"
        }"#;
        assert_eq!(parse_json_bool(json, "disable_gpu"), Some(true));
        assert_eq!(parse_json_u32(json, "stockfish_hash_mb"), Some(256));
        assert_eq!(parse_json_u32(json, "stockfish_threads"), Some(6));
        assert_eq!(
            parse_json_str(json, "mywork_dir").as_deref(),
            Some(r"C:\Users\José María\Chess Prep\MyWork")
        );
        assert_eq!(parse_json_str(json, "lc0_backend").as_deref(), Some("cuda-auto"));
        assert_eq!(parse_json_str(json, "missing_key"), None);
    }

    #[test]
    fn identity_check_rejects_unrelated_or_mismatched_servers() {
        let tmp = env::temp_dir().join(format!("talon_id_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let escaped = tmp.to_string_lossy().replace('\\', "\\\\");
        let good = format!(
            r#"{{"app":"talon","version":"{}","data_dir":"{}"}}"#,
            APP_VERSION, escaped
        );
        assert!(identity_matches_workspace(&good, APP_VERSION, &tmp));

        let wrong_app = format!(
            r#"{{"app":"other","version":"{}","data_dir":"{}"}}"#,
            APP_VERSION, escaped
        );
        assert!(!identity_matches_workspace(&wrong_app, APP_VERSION, &tmp));

        let wrong_ver = format!(
            r#"{{"app":"talon","version":"9.9.9","data_dir":"{}"}}"#,
            escaped
        );
        assert!(!identity_matches_workspace(&wrong_ver, APP_VERSION, &tmp));

        let other_dir = env::temp_dir().join("talon_other_workspace");
        let other_escaped = other_dir.to_string_lossy().replace('\\', "\\\\");
        let wrong_ws = format!(
            r#"{{"app":"talon","version":"{}","data_dir":"{}"}}"#,
            APP_VERSION, other_escaped
        );
        assert!(!identity_matches_workspace(&wrong_ws, APP_VERSION, &tmp));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_data_dir_respects_portable_and_existing_local_data() {
        let base = env::temp_dir().join(format!("talon_data_test_{}", std::process::id()));
        let app_empty = base.join("app_empty");
        let app_portable = base.join("app_portable");
        let app_existing = base.join("app_existing");
        let fallback = base.join("user_fallback");
        let _ = std::fs::create_dir_all(&app_empty);
        let _ = std::fs::create_dir_all(&app_portable);
        let _ = std::fs::create_dir_all(app_existing.join("data"));
        let _ = std::fs::write(app_portable.join("portable.txt"), "portable");

        // Empty app dir without portable.txt or data/ falls back to per-user dir
        let (d1, p1) = resolve_data_dir(&app_empty, fallback.clone());
        assert_eq!(d1, fallback);
        assert!(!p1);

        // portable.txt selects local data/ in portable mode
        let (d2, p2) = resolve_data_dir(&app_portable, fallback.clone());
        assert_eq!(d2, app_portable.join("data"));
        assert!(p2);

        // Existing data/ preserves backward compatibility
        let (d3, p3) = resolve_data_dir(&app_existing, fallback.clone());
        assert_eq!(d3, app_existing.join("data"));
        assert!(!p3);

        let _ = std::fs::remove_dir_all(&base);
    }
}
