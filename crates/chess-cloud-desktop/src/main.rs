#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::env;
use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
#[cfg(not(windows))]
use tao::window::Icon;
use tao::window::WindowBuilder;
use wry::{WebContext, WebViewBuilder};

enum UserEvent {
    ForceClose,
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

fn find_project_root() -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = env::current_dir() {
        candidates.push(cwd);
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.to_path_buf());
            for anc in dir.ancestors().skip(1).take(5) {
                candidates.push(anc.to_path_buf());
            }
        }
    }
    for c in &candidates {
        if c.join("web").join("index.html").is_file() {
            return c.clone();
        }
    }
    candidates.into_iter().next().unwrap_or_else(|| PathBuf::from("."))
}

fn find_bridge_binary(root: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "chess-cloud-bridge.exe"
    } else {
        "chess-cloud-bridge"
    };

    // Prefer newest of debug or release build, or sibling binary next to chess-cloud.exe
    let mut options: Vec<PathBuf> = vec![
        root.join("target").join("debug").join(name),
        root.join("target").join("release").join(name),
        root.join(name),
    ];
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            options.push(dir.join(name));
        }
    }

    let mut existing: Vec<(PathBuf, std::time::SystemTime)> = options
        .into_iter()
        .filter(|p| p.is_file())
        .map(|p| {
            let mtime = p
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (p, mtime)
        })
        .collect();
    existing.sort_by(|a, b| b.1.cmp(&a.1));
    existing.into_iter().next().map(|(p, _)| p)
}

fn port_is_open(port: u16) -> bool {
    // Binding fails immediately (<0.1ms) with AddrInUse if a bridge is already listening.
    TcpListener::bind(("127.0.0.1", port)).is_err()
}

fn detect_local_stockfish(root: &Path) -> Option<String> {
    if let Ok(v) = env::var("STOCKFISH_BIN") {
        if !v.is_empty() && Path::new(&v).is_file() {
            return Some(v);
        }
    }
    // 1. Prefer bundled engine next to chess-cloud.exe or in <root>/engines/
    let bundled = [
        root.join("engines").join("stockfish.exe"),
        root.join("engines").join("stockfish"),
        root.join("stockfish.exe"),
        root.join("stockfish"),
    ];
    for p in bundled {
        if p.is_file() {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    // 2. Fallback to common system / user Downloads locations
    let home = env::var("USERPROFILE")
        .or_else(|_| env::var("HOME"))
        .unwrap_or_default();
    let candidates = [
        format!("{home}\\Downloads\\stockfish-windows-x86-64-avx2\\stockfish\\stockfish-windows-x86-64-avx2.exe"),
        "/opt/homebrew/bin/stockfish".to_string(),
        "/usr/local/bin/stockfish".to_string(),
        "/usr/games/stockfish".to_string(),
    ];
    for c in candidates {
        if Path::new(&c).is_file() {
            return Some(c);
        }
    }
    None
}

fn detect_local_lc0() -> Option<(String, String)> {
    let home = env::var("USERPROFILE")
        .or_else(|_| env::var("HOME"))
        .unwrap_or_default();
    let bin = env::var("LC0_BIN").ok().filter(|s| Path::new(s).is_file()).or_else(|| {
        let p = format!("{home}\\Downloads\\lc0-v0.32.0-windows-onnx-dml\\lc0.exe");
        Path::new(&p).is_file().then_some(p)
    })?;
    let weights = env::var("LC0_WEIGHTS")
        .ok()
        .filter(|s| Path::new(s).is_file())
        .or_else(|| {
            let p = format!("{home}\\Downloads\\lc0-v0.32.0-windows-onnx-dml\\791556.pb.gz");
            Path::new(&p).is_file().then_some(p)
        })
        .unwrap_or_default();
    Some((bin, weights))
}

fn read_desktop_flag(root: &Path, key: &str) -> bool {
    let p = root.join("data").join("desktop_settings.json");
    let Ok(txt) = std::fs::read_to_string(p) else {
        return false;
    };
    // Lightweight zero-dep check for `"key": true`
    let needle = format!("\"{key}\"");
    if let Some(pos) = txt.find(&needle) {
        let rest = &txt[pos + needle.len()..];
        if let Some(colon) = rest.find(':') {
            return rest[colon + 1..].trim_start().starts_with("true");
        }
    }
    false
}

fn read_desktop_u32(root: &Path, key: &str) -> Option<u32> {
    let p = root.join("data").join("desktop_settings.json");
    let txt = std::fs::read_to_string(p).ok()?;
    let needle = format!("\"{key}\"");
    let pos = txt.find(&needle)?;
    let rest = &txt[pos + needle.len()..];
    let colon = rest.find(':')?;
    let digits: String = rest[colon + 1..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

fn spawn_bridge_nowait(root: &Path) -> Option<Child> {
    if port_is_open(8787) {
        return None;
    }
    let bridge = find_bridge_binary(root)?;
    let mut cmd = Command::new(&bridge);
    cmd.current_dir(root)
        .env("BRIDGE_BIND", "127.0.0.1:8787")
        .env("WEB_DIR", root.join("web"))
        .env("MYWORK_DIR", root.join("data").join("MyWork"))
        .env("AUTO_SHUTDOWN_MINUTES", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    if root.join("data").join("db").join("meta.json").is_file() {
        cmd.env("CHESS_CLOUD_DB_DIR", root.join("data").join("db"));
    }
    if let Some(sf) = detect_local_stockfish(root) {
        cmd.env("STOCKFISH_BIN", sf);
        if env::var("STOCKFISH_THREADS").is_err() {
            cmd.env("STOCKFISH_THREADS", "8");
        }
        if env::var("STOCKFISH_HASH_MB").is_err() {
            let hash = read_desktop_u32(root, "stockfish_hash_mb").unwrap_or(128).clamp(16, 4096);
            cmd.env("STOCKFISH_HASH_MB", hash.to_string());
        }
    } else {
        cmd.env("STOCKFISH_BIN", "");
    }
    if let Some((lc0_bin, lc0_weights)) = detect_local_lc0() {
        cmd.env("LC0_BIN", lc0_bin);
        cmd.env("LC0_WEIGHTS", lc0_weights);
        cmd.env("LC0_BACKEND", "onnx-dml");
    } else {
        cmd.env("LC0_BIN", "");
        cmd.env("LC0_WEIGHTS", "");
    }

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    cmd.spawn().ok()
}

fn webview_data_dir() -> PathBuf {
    if let Ok(local) = env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("chess-cloud").join("webview");
    }
    if let Ok(home) = env::var("HOME") {
        return PathBuf::from(home).join(".chess-cloud").join("webview");
    }
    env::temp_dir().join("chess-cloud-webview")
}

fn graceful_shutdown_bridge(child: &mut Child) {
    // Ask the local bridge to shut down cleanly so it can destroy any managed Vast.ai instances
    // before exiting (~15ms when idle, ~0.5-1.5s when tearing down a cloud rental).
    let addr: SocketAddr = ([127, 0, 0, 1], 8787).into();
    if let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(400)) {
        let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));
        let body = r#"{"destroy_vast_instance":true}"#;
        let req = format!(
            "POST /shutdown HTTP/1.1\r\nHost: 127.0.0.1:8787\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        if stream.write_all(req.as_bytes()).is_ok() {
            let _ = stream.flush();
            let deadline = Instant::now() + Duration::from_millis(4500);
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

fn main() -> wry::Result<()> {
    let root = find_project_root();
    // Apply optional Low-RAM WebView2 GPU disable flag BEFORE WebContext/WebView2 initializes
    if read_desktop_flag(&root, "disable_gpu") {
        env::set_var(
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
            "--disable-gpu --disable-gpu-compositing",
        );
    }
    // Kick off bridge startup immediately in parallel with window + WebView2 creation
    let mut bridge_child = spawn_bridge_nowait(&root);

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

    // Replace Win32's default bright-white (#ffffff) window class brush with a calm muted slate
    // (#dde2eb) so not even a single bright-white frame flashes while WebView2 attaches.
    #[cfg(windows)]
    set_window_bg_brush(window.hwnd(), 221, 226, 235);

    let data_dir = webview_data_dir();
    let _ = std::fs::create_dir_all(&data_dir);
    let mut web_context = WebContext::new(Some(data_dir));

    // Release bridge binds 127.0.0.1:8787 in ~15ms while WebView2 initializes in parallel.
    let webview = WebViewBuilder::with_web_context(&mut web_context)
        .with_background_color((221, 226, 235, 255))
        .with_url("http://127.0.0.1:8787")
        .with_devtools(true)
        .with_ipc_handler(move |req| {
            if req.body().trim() == "app-close-confirm" {
                let _ = proxy.send_event(UserEvent::ForceClose);
            }
        })
        .build(&window)?;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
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
                        graceful_shutdown_bridge(&mut child);
                    }
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(UserEvent::ForceClose) => {
                // Hide window immediately (<1ms perceived close) before graceful bridge & Vast cleanup
                window.set_visible(false);
                if let Some(mut child) = bridge_child.take() {
                    graceful_shutdown_bridge(&mut child);
                }
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                if let Some(mut child) = bridge_child.take() {
                    graceful_shutdown_bridge(&mut child);
                }
            }
            _ => {}
        }
    });
}
