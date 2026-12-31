//! Ends cloud rentals when Windows shuts down, restarts or signs out while Talon is open.
use crate::{instance::has_ended_within, request_bridge_shutdown, BRIDGE_CLOSE_LIMIT};
use std::path::PathBuf;
use windows_sys::{
    core::{w, BOOL, PCWSTR},
    Win32::{
        Foundation::*,
        UI::{Shell::*, WindowsAndMessaging::*},
    },
};

#[link(name = "user32")]
extern "system" {
    fn ShutdownBlockReasonCreate(hwnd: HWND, reason: PCWSTR) -> BOOL;
}

/// The backend that this Talon has to stop.
pub struct Backend {
    pub port: u16,
    pub token: Option<String>,
    pub pid: u32,
    pub data_dir: PathBuf,
}

impl Backend {
    fn has_rental(&self) -> bool {
        let ledger = std::fs::read_to_string(self.data_dir.join("vast_lifecycle.json"));
        ledger.is_ok_and(|text| text.contains(r#""mode": "auto""#) || text.contains(r#""mode": "manual""#))
    }

    /// Windows gives a program about five seconds, then shows the reason and lets the user
    /// choose to wait. What is left undone is on record and is finished by the next start.
    fn stop(&self, hwnd: HWND) {
        if self.has_rental() {
            unsafe { ShutdownBlockReasonCreate(hwnd, w!("Ending your cloud rental, so it stops costing money.")) };
        }
        if let Some(_request) = request_bridge_shutdown(self.port, self.token.as_deref()) {
            has_ended_within(self.pid, BRIDGE_CLOSE_LIMIT);
        }
    }
}

pub fn watch(hwnd: isize, backend: Backend) {
    // Lives as long as the window, which is as long as the process.
    let backend = Box::into_raw(Box::new(backend));
    unsafe { SetWindowSubclass(hwnd as HWND, Some(handler), 2, backend as usize) };
}

unsafe extern "system" fn handler(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    backend: usize,
) -> LRESULT {
    // Only once it is certain: another program can still cancel after WM_QUERYENDSESSION.
    if msg == WM_ENDSESSION && wp != 0 {
        (*(backend as *const Backend)).stop(hwnd);
        std::process::exit(0);
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}
