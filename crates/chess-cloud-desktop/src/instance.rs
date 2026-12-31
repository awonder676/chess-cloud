//! One Talon at a time. Opening it again brings the open window forward instead.
//!
//! Two copies would share browser files, and WebView2 hangs while starting if they use them
//! with different Low-RAM settings.
use std::{
    os::windows::process::CommandExt,
    path::Path,
    process::Command,
    ptr::{null, null_mut},
    thread::sleep,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::{
    core::{w, BOOL, PCWSTR},
    Win32::{
        Foundation::*,
        System::Threading::*,
        UI::WindowsAndMessaging::*,
    },
};

/// Set on the window until the page has loaded once. Holds the start time in seconds.
const STARTING: PCWSTR = w!("TalonStarting");
/// Set when the user asks to close, with the time in seconds. The page answers a moment later,
/// or shows its unsaved changes question.
const CLOSE_ASKED: PCWSTR = w!("TalonCloseAsked");
/// Set on the window from the moment it starts to close.
const CLOSING: PCWSTR = w!("TalonClosing");
/// A start this old that never finished is stuck.
const STUCK_AFTER_SECS: isize = 15;
/// Closing can take 32 seconds while it ends a cloud rental.
const CLOSE_LIMIT: Duration = Duration::from_secs(34);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn now_secs() -> isize {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |t| t.as_secs() as isize)
}

/// Returns true if this process should start. The lock is then held until the process ends,
/// so Windows frees it even after a crash. `before_kill` runs before a stuck copy is ended.
pub fn claim(title: &str, before_kill: impl Fn()) -> bool {
    let name = wide(&format!("Local\\{title} is open"));
    let lock = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    let mut owned = lock.is_null();
    let mut waiting_since = Instant::now();
    loop {
        owned = owned
            || matches!(unsafe { WaitForSingleObject(lock, 0) }, WAIT_OBJECT_0 | WAIT_ABANDONED);
        let open = find_window(title);
        let timed_out = waiting_since.elapsed() >= CLOSE_LIMIT;
        match open {
            Some(window) if timed_out || !(window.is_closing() || window.may_close()) => {
                if !timed_out && !window.is_stuck() {
                    window.bring_forward();
                    if window.stays_open() {
                        return false;
                    }
                    continue;
                }
                if !ask_to_restart() {
                    return false;
                }
                before_kill();
                window.kill();
                waiting_since = Instant::now();
            }
            None if owned || timed_out => return true,
            // Another copy is closing, or has not opened its window yet.
            _ => {}
        }
        sleep(Duration::from_millis(20));
    }
}

pub fn mark_starting(hwnd: isize) {
    unsafe { SetPropW(hwnd as HWND, STARTING, now_secs() as HANDLE) };
}

pub fn mark_ready(hwnd: isize) {
    unsafe { RemovePropW(hwnd as HWND, STARTING) };
}

pub fn mark_close_asked(hwnd: isize) {
    unsafe { SetPropW(hwnd as HWND, CLOSE_ASKED, now_secs() as HANDLE) };
}

pub fn mark_closing(hwnd: isize) {
    unsafe { SetPropW(hwnd as HWND, CLOSING, 1 as HANDLE) };
}

struct Open {
    hwnd: HWND,
    pid: u32,
}

impl Open {
    fn is_closing(&self) -> bool {
        unsafe {
            // Versions before this check hide their window, or make it click-through, to close.
            !GetPropW(self.hwnd, CLOSING).is_null()
                || IsWindowVisible(self.hwnd) == 0
                || GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) & WS_EX_TRANSPARENT as isize != 0
        }
    }

    fn may_close(&self) -> bool {
        now_secs() - unsafe { GetPropW(self.hwnd, CLOSE_ASKED) } as isize <= 2
    }

    /// A busy window can take a moment to notice that it was just closed. Leaving at once would
    /// then leave no Talon open at all.
    fn stays_open(&self) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(1) {
            if self.is_closing() || self.may_close() {
                return false;
            }
            sleep(Duration::from_millis(20));
        }
        true
    }

    fn is_stuck(&self) -> bool {
        unsafe {
            let started = GetPropW(self.hwnd, STARTING) as isize;
            // Any answer will do. A working window replies at once.
            SendMessageTimeoutW(self.hwnd, WM_NULL, 0, 0, SMTO_BLOCK, 3000, null_mut()) == 0
                || (started != 0 && now_secs() - started >= STUCK_AFTER_SECS)
        }
    }

    fn bring_forward(&self) {
        unsafe {
            if IsIconic(self.hwnd) != 0 {
                ShowWindowAsync(self.hwnd, SW_RESTORE);
            }
            SetForegroundWindow(self.hwnd);
        }
    }

    /// Ends the copy with its backend and browser processes, and waits until it is gone.
    fn kill(&self) {
        kill_tree(self.pid);
        has_ended_within(self.pid, Duration::from_secs(3));
    }
}

pub fn kill_tree(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

pub fn has_ended_within(pid: u32, limit: Duration) -> bool {
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return true;
        }
        let result = WaitForSingleObject(process, limit.as_millis() as u32);
        CloseHandle(process);
        result == WAIT_OBJECT_0
    }
}

/// The browser process that uses this folder. Chromium finds it by this same window.
pub fn browser_pid(profile: &Path) -> Option<u32> {
    let title = wide(&profile.to_string_lossy());
    let mut pid = 0;
    unsafe {
        let class = w!("Chrome_MessageWindow");
        let window = FindWindowExW(HWND_MESSAGE, null_mut(), class, title.as_ptr());
        if !window.is_null() {
            GetWindowThreadProcessId(window, &mut pid);
        }
    }
    (pid != 0).then_some(pid)
}

/// Finds another process's Talon window. The program name must match too, because a folder
/// window can also be titled "Talon".
fn find_window(title: &str) -> Option<Open> {
    struct Search {
        title: Vec<u16>,
        found: Option<Open>,
    }
    unsafe extern "system" fn check(hwnd: HWND, search: LPARAM) -> BOOL {
        let search = &mut *(search as *mut Search);
        let mut text = [0u16; 64];
        let len = GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32) as usize;
        if text[..len] != search.title[..] {
            return 1;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == GetCurrentProcessId() || !runs_this_program(pid) {
            return 1;
        }
        search.found = Some(Open { hwnd, pid });
        0
    }
    let mut search = Search { title: title.encode_utf16().collect(), found: None };
    unsafe { EnumWindows(Some(check), &mut search as *mut Search as LPARAM) };
    search.found
}

fn runs_this_program(pid: u32) -> bool {
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
        CloseHandle(process);
        if ok == 0 {
            return false;
        }
    }
    let theirs = String::from_utf16_lossy(&path[..len as usize]);
    let ours = std::env::current_exe().unwrap_or_default();
    match (Path::new(&theirs).file_name(), ours.file_name()) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

fn ask_to_restart() -> bool {
    ask(
        "Talon",
        "Talon is already open but is not responding.\n\nClose it and start again? Unsaved changes in that window will be lost.",
    )
}

pub fn ask(title: &str, text: &str) -> bool {
    let style = MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND;
    unsafe { MessageBoxW(null_mut(), wide(text).as_ptr(), wide(title).as_ptr(), style) == IDYES }
}
