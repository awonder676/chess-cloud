//! One local PNG of the startup library, refreshed after startup and again while
//! closing. Capture uses WebView2's own
//! surface, never the screen or other windows. Decoded pixels live only until handoff.
use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::Read,
    path::{Path, PathBuf},
    ptr::null,
};
use webview2_com::{
    CapturePreviewCompletedHandler, ExecuteScriptCompletedHandler,
    Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
};
use windows::{
    core::HSTRING,
    Win32::{Graphics::Imaging::*, System::Com::*, UI::Shell::SHCreateMemStream},
};
use wry::{WebView, WebViewExtWindows};

const LIMIT: usize = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct Cache {
    path: PathBuf,
    key: [u8; 8],
}

impl Cache {
    pub fn new(data: &Path, settings: &str, dpi: u32, port: u16) -> Option<Self> {
        let root = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        if !root.is_absolute() || std::env::var_os("TALON_NO_STARTUP_SNAPSHOT").is_some() {
            return None;
        }
        let mut hash = DefaultHasher::new();
        (
            data,
            dpi,
            port,
            crate::parse_json_str(settings, "mywork_dir"),
            crate::parse_json_str(settings, "db_dir"),
            std::env::var_os("MYWORK_DIR"),
            std::env::var_os("CHESS_CLOUD_DB_DIR"),
        )
            .hash(&mut hash);
        Some(Self {
            path: root.join("Talon/cache/library-preview.bin"),
            key: hash.finish().to_le_bytes(),
        })
    }

    pub fn load(&self, width: i32, height: i32) -> Option<Vec<u8>> {
        let mut file = fs::File::open(&self.path).ok()?;
        let mut key = [0; 8];
        file.read_exact(&mut key).ok()?;
        if key != self.key {
            return None;
        }
        let mut png = Vec::new();
        file.take(LIMIT as u64 + 1).read_to_end(&mut png).ok()?;
        if !matches_size(&png, width, height) {
            return None;
        }
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().ok()?;
            let pixels = decode(&png, width as u32, height as u32);
            CoUninitialize();
            pixels.ok()
        }
    }

    /// Forgets the saved picture, because it no longer looks like the app.
    pub fn discard(&self) {
        let _ = fs::remove_file(&self.path);
    }

    fn save(&self, png: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        let tmp = self
            .path
            .with_extension(format!("{}.tmp", std::process::id()));
        fs::create_dir_all(self.path.parent().unwrap())?;
        let mut file = fs::File::create(&tmp)?;
        file.write_all(&self.key)?;
        file.write_all(png)?;
        drop(file);
        fs::rename(tmp, &self.path)
    }

    /// `done` runs once the attempt to write the picture has finished.
    pub fn capture(
        self,
        view: &WebView,
        origin: &str,
        done: impl Fn() + 'static,
    ) -> windows::core::Result<()> {
        // Keep the PNG in memory until the page confirms that it is still the
        // untouched library. Do not delay the handoff for compression or I/O.
        unsafe {
            let core = view.controller().CoreWebView2()?;
            let Some(stream) = SHCreateMemStream(None) else {
                return Ok(());
            };
            let output = stream.clone();
            let page = core.clone();
            let check = HSTRING::from(format!(
                "location.origin === '{origin}' && window.__talonCanSavePreview?.() === true"
            ));
            core.CapturePreview(
                COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                &stream,
                &CapturePreviewCompletedHandler::create(Box::new(move |result| {
                    result?;
                    let mut size = 0;
                    output.Seek(0, STREAM_SEEK_END, Some(&mut size))?;
                    if size < 24 || size > LIMIT as u64 {
                        return Ok(());
                    }
                    output.Seek(0, STREAM_SEEK_SET, None)?;
                    let mut bytes = vec![0; size as usize];
                    let mut count = 0;
                    output
                        .Read(bytes.as_mut_ptr().cast(), size as u32, Some(&mut count))
                        .ok()?;
                    if count as u64 != size {
                        return Ok(());
                    }
                    page.ExecuteScript(
                        &check,
                        &ExecuteScriptCompletedHandler::create(Box::new(move |result, value| {
                            if result.is_ok() && value == "true" {
                                let _ = self.save(&bytes);
                            }
                            done();
                            Ok(())
                        })),
                    )
                })),
            )
        }
    }
}

fn matches_size(png: &[u8], width: i32, height: i32) -> bool {
    (24..=LIMIT).contains(&png.len())
        && png.starts_with(b"\x89PNG\r\n\x1a\n")
        && width > 0
        && height > 0
        && i64::from(width) * i64::from(height) <= 10_000_000
        // WebView2 rounds CSS bounds independently at fractional display scales.
        && i32::from_be_bytes(png[16..20].try_into().unwrap()).abs_diff(width) <= 1
        && i32::from_be_bytes(png[20..24].try_into().unwrap()).abs_diff(height) <= 1
}

unsafe fn decode(png: &[u8], width: u32, height: u32) -> windows::core::Result<Vec<u8>> {
    let factory: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    let stream = SHCreateMemStream(Some(png)).ok_or_else(windows::core::Error::from_win32)?;
    let decoder =
        factory.CreateDecoderFromStream(&stream, null(), WICDecodeMetadataCacheOnDemand)?;
    let frame = decoder.GetFrame(0)?;
    let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGR, &frame)?;
    let mut pixels = vec![0; (width * height * 4) as usize];
    let (mut w, mut h) = (0, 0);
    source.GetSize(&mut w, &mut h)?;
    let rect = WICRect {
        X: 0,
        Y: 0,
        Width: w.min(width) as i32,
        Height: h.min(height) as i32,
    };
    source.CopyPixels(&rect, width * 4, &mut pixels)?;
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fractional_dpi_rounding_is_allowed_but_other_sizes_are_rejected() {
        let mut header = [0; 24];
        header[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        header[16..20].copy_from_slice(&1920i32.to_be_bytes());
        header[20..24].copy_from_slice(&1112i32.to_be_bytes());
        assert!(matches_size(&header, 1920, 1111));
        assert!(!matches_size(&header, 1280, 720));
        assert!(!matches_size(&header[..20], 1920, 1112));
    }
}
