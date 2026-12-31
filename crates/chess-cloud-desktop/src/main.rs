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
/// In the data folder.
const BACKEND_ERRORS: &str = "backend-errors.log";

mod starter;
#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod snapshot;
#[cfg(windows)]
mod instance;
#[cfg(windows)]
mod session_end;

enum UserEvent {
    ForceClose,
    #[cfg(windows)]
    PageReady { light: bool, capture: bool },
    #[cfg(windows)]
    PreviewGone,
    #[cfg(windows)]
    ThemeChanged { light: bool },
}

#[cfg(not(windows))]
const APP_ICON_RGBA: &[u8] = include_bytes!("icon_64.rgba");

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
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

/// Remembers light or dark for the next start, which paints before the page can load.
#[cfg(windows)]
fn save_theme_marker(marker: &Path, light: bool) {
    if light != marker.is_file() {
        let _ = if light { std::fs::write(marker, b"") } else { std::fs::remove_file(marker) };
    }
}

/// Test copies set TALON_TEST_DIR to an absolute folder, so they can run beside a real Talon.
/// Data, browser files, startup picture, window title and port are then all separate.
fn test_dir() -> Option<PathBuf> {
    env::var_os("TALON_TEST_DIR").map(PathBuf::from).filter(|dir| dir.is_absolute())
}

fn default_port() -> u16 {
    if test_dir().is_some() { 18787 } else { DEFAULT_PORT }
}

/// The window title, which also identifies the copy that is already open.
fn app_title() -> String {
    test_dir().map_or("Talon".into(), |dir| {
        let mut hash = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(&normalize_path_for_compare(&dir), &mut hash);
        format!("Talon Test {:08x}", std::hash::Hasher::finish(&hash) as u32)
    })
}

/// Lets a stuck Talon's backend end any cloud rental before the program is closed by force.
#[cfg(windows)]
fn stop_stuck_backend(data_dir: &Path) {
    let Some((port, pid)) = find_running_bridge(data_dir) else {
        return;
    };
    if let Some(_request) = request_bridge_shutdown(port, None) {
        instance::has_ended_within(pid, BRIDGE_CLOSE_LIMIT);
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

/// Set for a Talon that was started again by `restart_if_browser_dies`, so that it happens once.
#[cfg(windows)]
const RESTARTED: &str = "TALON_RESTARTED";

/// Starts Talon again if WebView2's browser process ends before the page is created. WebView2 then
/// never answers, and Talon would wait forever. This can follow a power cut or "End task".
/// Set the returned flag once the page exists.
#[cfg(windows)]
fn restart_if_browser_dies(hwnd: isize, webview_dir: &Path) -> Arc<AtomicBool> {
    let created = Arc::new(AtomicBool::new(false));
    if std::env::var_os(RESTARTED).is_some() {
        return created;
    }
    let done = created.clone();
    // The browser process keeps this file open, so that nothing else can open it.
    let lock = webview_dir.join("EBWebView").join("lockfile");
    std::thread::spawn(move || {
        let mut last_seen = Instant::now();
        while last_seen.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(250));
            if done.load(Ordering::Relaxed) {
                return;
            }
            if std::fs::File::open(&lock).is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound) {
                last_seen = Instant::now();
            }
        }
        // The new copy waits for this one to end, then takes over its backend.
        instance::mark_closing(hwnd);
        let again = std::env::current_exe()
            .and_then(|exe| Command::new(exe).env(RESTARTED, "1").spawn());
        if again.is_ok() {
            std::process::exit(0);
        }
    });
    created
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

/// Sends one short request to the local bridge. Returns the status code and body.
fn ask_bridge(port: u16, method: &str, path: &str, body: &str) -> Option<(u16, String)> {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(150)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(150)));
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).ok()?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).ok()?;
    let status = reply.split(' ').nth(1)?.parse().ok()?;
    Some((status, reply.split("\r\n\r\n").nth(1).unwrap_or("").to_string()))
}

/// Finds a bridge already serving this workspace. Returns its process id.
fn probe_existing_talon_bridge(port: u16, expected_data_dir: &Path) -> Option<u32> {
    let (status, body) = ask_bridge(port, "GET", "/api/talon/identity", "")?;
    if status != 200 || !identity_matches_workspace(&body, APP_VERSION, expected_data_dir) {
        return None;
    }
    parse_json_u32(&body, "pid")
}

/// Holds the port of a bridge that could not use the usual one, so that the next start can find
/// it after a crash.
fn other_port_file(data_dir: &Path) -> PathBuf {
    data_dir.join("bridge_port")
}

/// Finds the bridge that already serves this workspace. Returns its port and process id.
fn find_running_bridge(data_dir: &Path) -> Option<(u16, u32)> {
    let other = std::fs::read_to_string(other_port_file(data_dir)).ok().and_then(|p| p.parse().ok());
    [Some(default_port()), other]
        .into_iter()
        .flatten()
        // Connecting to an unused port is slow on Windows.
        .filter(|port| !port_is_free(*port))
        .find_map(|port| Some((port, probe_existing_talon_bridge(port, data_dir)?)))
}

enum Bridge {
    Started(Child),
    /// Left running by a Talon that crashed, and taken over by this one. Holds the process id.
    #[cfg(windows)]
    TakenOver(u32),
}

impl Bridge {
    fn has_ended_within(&mut self, limit: Duration) -> bool {
        match self {
            Self::Started(child) => {
                let deadline = Instant::now() + limit;
                while Instant::now() < deadline {
                    match child.try_wait() {
                        Ok(Some(_)) => return true,
                        Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                        Err(_) => break,
                    }
                }
                false
            }
            #[cfg(windows)]
            Self::TakenOver(pid) => instance::has_ended_within(*pid, limit),
        }
    }

    fn kill(&mut self) {
        match self {
            Self::Started(child) => kill_process_tree_async(child),
            #[cfg(windows)]
            Self::TakenOver(pid) => instance::kill_tree(*pid),
        }
    }
}

struct BridgeLaunch {
    port: u16,
    /// None when attached to a bridge that someone else runs.
    child: Option<Bridge>,
    instance_token: Option<String>,
}

fn start_or_attach_bridge(
    app_dir: &Path,
    bridge_bin: &Path,
    data_dir: &Path,
    settings_txt: &str,
    skip_usual_port: bool,
) -> Result<BridgeLaunch, String> {
    if let Some((port, pid)) = find_running_bridge(data_dir) {
        // A Talon bridge for this same workspace is already running. Take it over if a crash left
        // it behind. One that was started by hand refuses, and is used but never stopped.
        let me = format!(r#"{{"pid":{}}}"#, std::process::id());
        let reply = ask_bridge(port, "POST", "/api/talon/owner", &me).map(|r| r.0);
        #[cfg(windows)]
        let (child, stopping) = (
            (reply == Some(204)).then_some(Bridge::TakenOver(pid)),
            reply == Some(410) && instance::has_ended_within(pid, BRIDGE_CLOSE_LIMIT),
        );
        #[cfg(not(windows))]
        let (child, stopping) = { let _ = (pid, reply); (None, false) };
        if !stopping {
            return Ok(BridgeLaunch { port, child, instance_token: None });
        }
    }
    let preferred = default_port();
    let port = if !skip_usual_port && port_is_free(preferred) {
        let _ = std::fs::remove_file(other_port_file(data_dir));
        preferred
    } else {
        // The usual port is occupied by an unrelated app, another version, or a different workspace.
        pick_ephemeral_port().ok_or_else(|| {
            "Could not allocate a free local TCP port on 127.0.0.1 for Talon's backend.".to_string()
        })?
    };
    if port != preferred {
        let _ = std::fs::write(other_port_file(data_dir), port.to_string());
    }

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
        .unwrap_or_else(|| {
            let (own, samples) = (data_dir.join("db"), data_dir.join(starter::DB));
            if !own.join("meta.json").is_file() && samples.join("meta.json").is_file() {
                samples
            } else {
                own
            }
        });

    let mut cmd = Command::new(bridge_bin);
    cmd.current_dir(app_dir)
        .env("BRIDGE_BIND", format!("127.0.0.1:{port}"))
        .env("WEB_DIR", app_dir.join("web"))
        .env("TALON_DATA_DIR", data_dir)
        .env("MYWORK_DIR", &mywork_dir)
        .env("TALON_INSTANCE_TOKEN", &token)
        .env("TALON_OWNER_PID", std::process::id().to_string())
        .env("AUTO_SHUTDOWN_MINUTES", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // The reason for a failed start ends up here. Each start begins a new file.
        .stderr(std::fs::File::create(data_dir.join(BACKEND_ERRORS)).map_or(Stdio::null(), Stdio::from));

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
        child: Some(Bridge::Started(child)),
        instance_token: Some(token),
    })
}

enum NotReady {
    /// The backend ended, usually because another program took its port first.
    Exited(String),
    TimedOut(String),
}

/// Waits until our own backend answers. Another program could be listening on the port instead.
fn wait_for_bridge_ready(
    child: &mut Child,
    port: u16,
    data_dir: &Path,
    timeout: Duration,
) -> Result<(), NotReady> {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let log = std::fs::read_to_string(data_dir.join(BACKEND_ERRORS)).unwrap_or_default();
            return Err(NotReady::Exited(format!(
                "Talon's local backend stopped while starting ({status}, port {port}).\n\n{}",
                log.trim().chars().take(600).collect::<String>()
            )));
        }
        if TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_ok()
            && probe_existing_talon_bridge(port, data_dir) == Some(child.id())
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    Err(NotReady::TimedOut(format!(
        "Talon's local backend did not respond on 127.0.0.1:{port} within {} seconds.",
        timeout.as_secs()
    )))
}

/// Asks the local bridge to shut down cleanly so it can destroy any managed Vast.ai instances
/// before exiting (~15ms when idle, ~0.5-1.5s when tearing down a cloud rental).
/// Keep the returned connection open while waiting: the bridge drops the request if it closes.
fn request_bridge_shutdown(port: u16, instance_token: Option<&str>) -> Option<TcpStream> {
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
        stream.write_all(req.as_bytes()).ok()?;
        stream.flush().ok()?;
        return Some(stream);
    }
    None
}

/// How long the backend may take to end cloud rentals. It gives up sooner by itself: the provider
/// gets at most 28 seconds.
const BRIDGE_CLOSE_LIMIT: Duration = Duration::from_secs(32);

/// The backend writes this down before it asks the provider, and clears it once that worked.
fn cloud_rental_not_ended(data_dir: &Path) -> bool {
    let ledger = std::fs::read_to_string(data_dir.join("vast_lifecycle.json")).unwrap_or_default();
    ["pending_destroy", "pending_stop"]
        .iter()
        .any(|key| ledger.contains(&format!("\"{key}\": true")))
}

/// Set for a separate Talon process that only shows the message, so the closed one can end and
/// a new one can start meanwhile.
const CLOUD_NOTICE: &str = "TALON_CLOUD_NOTICE";

#[cfg(windows)]
fn show_cloud_notice() {
    if instance::ask(
        "Talon cloud rental",
        "Talon could not confirm that your cloud rental was ended, so it may still be costing money.\n\nTalon tries again the next time it opens. Open the Vast.ai website now to end it there?",
    ) {
        let _ = Command::new("explorer").arg("https://cloud.vast.ai/instances/").spawn();
    }
}

#[cfg(windows)]
fn browser_link(message: &str, port: u16) -> Option<String> {
    match message {
        "open-link:guide" => Some("https://github.com/awonder676/Talon/blob/main/GUIDE.md".into()),
        "open-link:issues" => Some("https://github.com/awonder676/Talon/issues".into()),
        // Leads on to Lichess, if a sign-in was started.
        "open-link:lichess-sign-in" => Some(format!("http://127.0.0.1:{port}/lichess-sign-in")),
        _ => None,
    }
}

fn graceful_shutdown_bridge(bridge: &mut Bridge, port: u16, instance_token: Option<&str>, data_dir: &Path) {
    stop_bridge(bridge, port, instance_token);
    #[cfg(windows)]
    if cloud_rental_not_ended(data_dir) {
        if let Ok(exe) = env::current_exe() {
            let _ = Command::new(exe).env(CLOUD_NOTICE, "1").spawn();
        }
    }
    #[cfg(not(windows))]
    let _ = data_dir;
}

fn stop_bridge(bridge: &mut Bridge, port: u16, instance_token: Option<&str>) {
    if let Some(_request) = request_bridge_shutdown(port, instance_token) {
        // The window is already hidden. Without a cloud rental this takes about 15 ms.
        if bridge.has_ended_within(BRIDGE_CLOSE_LIMIT) {
            return;
        }
    }
    bridge.kill();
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
    #[cfg(windows)]
    if env::var_os(CLOUD_NOTICE).is_some() {
        return show_cloud_notice();
    }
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

    let title = app_title();
    if let Some(dir) = test_dir() {
        env::set_var("TALON_DATA_DIR", dir.join("data"));
        env::set_var("LOCALAPPDATA", dir.join("local"));
    }
    let (data_dir, portable_mode) = resolve_data_dir(&app_dir, default_user_data_dir());
    let new_library = starter::is_new(&data_dir);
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
    {
        let old_browser = std::cell::Cell::new(None);
        let before_kill = || {
            let profile = webview_data_dir(&data_dir, portable_mode).join("EBWebView");
            old_browser.set(instance::browser_pid(&profile));
            stop_stuck_backend(&data_dir);
        };
        if !instance::claim(&title, before_kill) {
            return;
        }
        // A new window that connects to a browser process that is still ending never loads. On a
        // busy PC that takes seconds. `restart_if_browser_dies` covers what is left.
        if let Some(pid) = old_browser.get() {
            instance::has_ended_within(pid, Duration::from_secs(10));
        }
    }

    if new_library {
        let _ = starter::add(&app_dir, &data_dir);
    }

    // Kick off bridge startup immediately in parallel with window + WebView2 creation.
    let mut launch = match start_or_attach_bridge(&app_dir, &bridge_bin, &data_dir, &settings_txt, false) {
        Ok(l) => l,
        Err(msg) => {
            show_error_dialog("Talon — Startup Error", &msg);
            return;
        }
    };

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let wb = WindowBuilder::new()
        .with_title(&title)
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
    #[cfg(windows)]
    instance::mark_starting(window.hwnd());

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
    let mut attempts = 1;
    while let Some(Bridge::Started(child)) = &mut launch.child {
        // The first start on a slow PC can take seconds while antivirus checks the new program.
        let failure = match wait_for_bridge_ready(child, launch.port, &data_dir, Duration::from_secs(10)) {
            Ok(()) => break,
            // Another program can take the port just after we found it free. Use a different one.
            Err(NotReady::Exited(_)) if attempts < 4 => {
                attempts += 1;
                match start_or_attach_bridge(&app_dir, &bridge_bin, &data_dir, &settings_txt, true) {
                    Ok(again) => {
                        launch = again;
                        continue;
                    }
                    Err(msg) => msg,
                }
            }
            Err(NotReady::Exited(msg) | NotReady::TimedOut(msg)) => msg,
        };
        if let Some(mut c) = launch.child.take() {
            c.kill();
        }
        show_error_dialog("Talon — Backend Startup Failed", &failure);
        return;
    }

    #[cfg(windows)]
    let page_created = restart_if_browser_dies(window.hwnd(), &webview_data_dir(&data_dir, portable_mode));
    // Before the page starts loading, which can take seconds on a busy PC.
    #[cfg(windows)]
    if let Some(bridge) = &launch.child {
        session_end::watch(
            window.hwnd(),
            session_end::Backend {
                port: launch.port,
                token: launch.instance_token.clone(),
                pid: match bridge {
                    Bridge::Started(child) => child.id(),
                    Bridge::TakenOver(pid) => *pid,
                },
                data_dir: data_dir.clone(),
            },
        );
    }

    let port = launch.port;
    let url = format!("http://127.0.0.1:{port}");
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
            #[cfg(windows)]
            if let Some(("theme-changed", theme @ ("light" | "dark"))) = req.body().split_once(':') {
                let _ = proxy.send_event(UserEvent::ThemeChanged { light: theme == "light" });
            }
            // Fixed pages only, so that nothing on a page can choose what is opened.
            #[cfg(windows)]
            if let Some(url) = browser_link(req.body(), port) {
                let _ = Command::new("explorer").arg(url).spawn();
            }
            if req.body().trim() == "app-close-confirm" {
                let _ = proxy.send_event(UserEvent::ForceClose);
            }
        })
        .build(&window)
    {
        Ok(wv) => wv,
        Err(err) => {
            #[cfg(windows)]
            page_created.store(true, Ordering::Relaxed);
            if let Some(mut c) = launch.child.take() {
                graceful_shutdown_bridge(&mut c, launch.port, launch.instance_token.as_deref(), &data_dir);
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
    #[cfg(windows)]
    page_created.store(true, Ordering::Relaxed);

    // Wry creates its child above existing siblings. Let it render behind the
    // preview while the page loads, including requestAnimationFrame callbacks.
    #[cfg(windows)]
    if let Some(cover) = &preview {
        cover.raise();
        if let Err(err) = webview.set_visible(true) {
            if let Some(mut child) = launch.child.take() {
                graceful_shutdown_bridge(&mut child, launch.port, launch.instance_token.as_deref(), &data_dir);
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
                let proxy = close_proxy.clone();
                let fading = closing_until.is_none()
                    && preview.as_ref().is_some_and(|cover| {
                        cover.fade_out(move || {
                            let _ = proxy.send_event(UserEvent::PreviewGone);
                        })
                    });
                if !fading {
                    preview.take();
                }
                instance::mark_ready(window.hwnd());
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
                save_theme_marker(&theme_marker, is_light);
            }
            #[cfg(windows)]
            Event::UserEvent(UserEvent::PreviewGone) => {
                preview.take();
            }
            #[cfg(windows)]
            Event::UserEvent(UserEvent::ThemeChanged { light: is_light }) => {
                // Closing takes a new picture. If that fails, the next start draws its plain
                // placeholder in the right theme instead of showing the old picture.
                save_theme_marker(&theme_marker, is_light);
                if let Some(cache) = &cache {
                    cache.discard();
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                #[cfg(windows)]
                instance::mark_close_asked(window.hwnd());
                // Ask the UI to cycle through any unsaved boards (Save / OK / Cancel).
                // If no boards are dirty, JS immediately posts `app-close-confirm` (<2ms).
                let script = "if (typeof window.__talonRequestAppClose === 'function') { window.__talonRequestAppClose(); } else if (window.ipc) { window.ipc.postMessage('app-close-confirm'); }";
                if webview.evaluate_script(script).is_err() {
                    window.set_visible(false);
                    if let Some(mut child) = bridge_child.take() {
                        graceful_shutdown_bridge(&mut child, bridge_port, instance_token.as_deref(), &data_dir);
                    }
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(UserEvent::ForceClose) => {
                // The window vanishes immediately (<1ms perceived close), before any cleanup.
                // First refresh the startup picture out of sight. The next launch opens at the
                // startup size, so a picture of any other size would not be used.
                #[cfg(windows)]
                instance::mark_closing(window.hwnd());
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
                        *control_flow = ControlFlow::WaitUntil(limit);
                        return;
                    }
                }
                // Hidden before graceful bridge & Vast cleanup, which can take longer.
                window.set_visible(false);
                if let Some(mut child) = bridge_child.take() {
                    graceful_shutdown_bridge(&mut child, bridge_port, instance_token.as_deref(), &data_dir);
                }
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                if let Some(mut child) = bridge_child.take() {
                    graceful_shutdown_bridge(&mut child, bridge_port, instance_token.as_deref(), &data_dir);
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
