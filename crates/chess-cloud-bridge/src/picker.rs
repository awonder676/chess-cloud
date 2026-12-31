//! The Windows window for choosing files or a folder.
use anyhow::Result;

/// Returns the chosen paths, or none if the user cancels. `over_active` keeps the picker in front
/// of the window in use, which is Talon's when the desktop program runs this bridge.
#[cfg(windows)]
pub fn open(mode: &str, over_active: bool) -> Result<Vec<String>> {
    let mode = mode.to_string();
    // The picker needs a thread of its own type. The usual worker threads are shared.
    std::thread::spawn(move || unsafe { show(&mode, over_active) })
        .join()
        .map_err(|_| anyhow::anyhow!("The file picker stopped unexpectedly"))?
}

#[cfg(windows)]
unsafe fn show(mode: &str, over_active: bool) -> Result<Vec<String>> {
    use windows::core::{w, HRESULT};
    use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::HiDpi::{
        SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::Shell::{Common::COMDLG_FILTERSPEC, *};
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let all = COMDLG_FILTERSPEC { pszName: w!("All Files (*.*)"), pszSpec: w!("*.*") };
    let (title, filter, options) = match mode {
        "cbh_file" => (
            w!("Select ChessBase Database (.cbh / .2cbh)"),
            Some((w!("ChessBase Databases (*.cbh;*.2cbh)"), w!("*.cbh;*.2cbh"))),
            FOS_ALLOWMULTISELECT,
        ),
        "pgn_files" => (
            w!("Select PGN File(s)"),
            Some((w!("PGN Files (*.pgn)"), w!("*.pgn"))),
            FOS_ALLOWMULTISELECT,
        ),
        "engine_exe" => (
            w!("Select UCI Engine Executable"),
            Some((w!("UCI Engine Executables (*.exe)"), w!("*.exe"))),
            FOS_FILEMUSTEXIST,
        ),
        "nnue_file" => (
            w!("Select NNUE / Neural Network Weights File"),
            Some((w!("NNUE & Weights (*.nnue;*.pb.gz;*.pb;*.bin)"), w!("*.nnue;*.pb.gz;*.pb;*.bin"))),
            FOS_FILEMUSTEXIST,
        ),
        _ => (w!("Select Folder"), None, FOS_PICKFOLDERS),
    };

    let owner = if over_active { GetForegroundWindow() } else { HWND::default() };
    // Without this Windows draws the picker small and stretches it, which looks blurry.
    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
    // Every COM object is released before the matching call below.
    let result = (|| -> windows::core::Result<Vec<String>> {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(title)?;
        dialog.SetOptions(dialog.GetOptions()? | options | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR)?;
        if let Some((name, spec)) = filter {
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: name, pszSpec: spec }, all])?;
        }
        if let Err(err) = dialog.Show(owner) {
            let cancelled = err.code() == HRESULT::from_win32(ERROR_CANCELLED.0);
            return if cancelled { Ok(Vec::new()) } else { Err(err) };
        }
        let items = dialog.GetResults()?;
        (0..items.GetCount()?)
            .map(|i| {
                let name = items.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
                let path = String::from_utf16_lossy(name.as_wide());
                CoTaskMemFree(Some(name.0 as *const _));
                Ok(path)
            })
            .collect()
    })();
    CoUninitialize();
    Ok(result?)
}

#[cfg(not(windows))]
pub fn open(_mode: &str, _over_active: bool) -> Result<Vec<String>> {
    anyhow::bail!(
        "Native dialog picker is currently Windows-only; enter or paste the folder/file path directly."
    )
}
