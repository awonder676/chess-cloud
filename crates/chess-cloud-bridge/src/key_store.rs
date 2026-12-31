//! Small secrets saved on this PC: the Vast key and the Lichess sign-in.
//!
//! Windows' own protection (DPAPI) encrypts them, so only the same Windows account can read them.
use anyhow::{ensure, Context, Result};
use std::path::Path;

pub const PREFIX: &str = "dpapi:";

/// `None` if there is nothing saved, or another person or PC saved it.
pub fn load(path: &Path) -> Option<String> {
    read_back(&std::fs::read_to_string(path).ok()?).filter(|s| !s.is_empty())
}

fn read_back(text: &str) -> Option<String> {
    match text.trim().strip_prefix(PREFIX) {
        Some(sealed) => open(sealed),
        None => Some(text.trim().to_string()),
    }
}

/// Replaces the old file only once the new one reads back correctly.
pub fn save(path: &Path, secret: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    let text = seal(secret).context("Windows could not encrypt the key")?;
    let written = std::fs::write(&tmp, text).map_err(anyhow::Error::from).and_then(|()| {
        let back = read_back(&std::fs::read_to_string(&tmp)?);
        ensure!(back.as_deref() == Some(secret), "the saved key did not read back");
        Ok(std::fs::rename(&tmp, path)?)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

#[cfg(windows)]
fn dpapi(data: &[u8], encrypt: bool) -> Option<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    let quiet = CRYPTPROTECT_UI_FORBIDDEN;
    unsafe {
        let ok = if encrypt {
            CryptProtectData(&input, null(), null(), null(), null(), quiet, &mut out)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), quiet, &mut out)
        };
        if ok == 0 {
            return None;
        }
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Some(bytes)
    }
}

#[cfg(windows)]
fn seal(secret: &str) -> Option<String> {
    let bytes = dpapi(secret.as_bytes(), true)?;
    Some(PREFIX.to_string() + &bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

#[cfg(windows)]
fn open(sealed: &str) -> Option<String> {
    let bytes: Option<Vec<u8>> = (0..sealed.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(sealed.get(i..i + 2)?, 16).ok())
        .collect();
    String::from_utf8(dpapi(&bytes?, false)?).ok()
}

/// Other systems have no such protection built in, so the key stays plain text there.
#[cfg(not(windows))]
fn seal(secret: &str) -> Option<String> {
    Some(secret.to_string())
}

#[cfg(not(windows))]
fn open(_: &str) -> Option<String> {
    None
}
