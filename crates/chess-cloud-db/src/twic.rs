use crate::builder::ImportStats;
use crate::format::DbMeta;
use crate::update::import_twic;
use anyhow::{anyhow, Context, Result};
use flate2::read::DeflateDecoder;
use std::borrow::Cow;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use tracing::info;

#[derive(Debug, Clone, Default)]
pub struct TwicUpdateStats {
    pub issues_imported: Vec<u32>,
    pub issues_skipped: Vec<u32>,
    pub games_added: u64,
    pub duplicates_skipped: u64,
    pub parse_errors: u64,
}

/// Minimal pure-Rust extractor for standard single/multi-entry ZIP archives (TWIC `twic{N}g.zip`),
/// returning the first `.pgn` entry's raw bytes.
fn extract_pgn_from_zip(zip_bytes: &[u8]) -> Result<Vec<u8>> {
    // Locate End of Central Directory (EOCD) signature 0x06054b50 from the end of the buffer.
    let eocd_sig = [0x50u8, 0x4b, 0x05, 0x06];
    let search_start = zip_bytes.len().saturating_sub(65_557);
    let eocd_pos = (search_start..=zip_bytes.len().saturating_sub(22))
        .rev()
        .find(|&i| zip_bytes[i..i + 4] == eocd_sig)
        .ok_or_else(|| anyhow!("invalid ZIP archive: missing EOCD"))?;

    let cd_entries = u16::from_le_bytes([zip_bytes[eocd_pos + 10], zip_bytes[eocd_pos + 11]]) as usize;
    let cd_offset = u32::from_le_bytes(zip_bytes[eocd_pos + 16..eocd_pos + 20].try_into().unwrap()) as usize;

    let mut pos = cd_offset;
    for _ in 0..cd_entries {
        if pos + 46 > zip_bytes.len() || zip_bytes[pos..pos + 4] != [0x50, 0x4b, 0x01, 0x02] {
            break;
        }
        let method = u16::from_le_bytes([zip_bytes[pos + 10], zip_bytes[pos + 11]]);
        let comp_size = u32::from_le_bytes(zip_bytes[pos + 20..pos + 24].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes([zip_bytes[pos + 28], zip_bytes[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([zip_bytes[pos + 30], zip_bytes[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([zip_bytes[pos + 32], zip_bytes[pos + 33]]) as usize;
        let local_off = u32::from_le_bytes(zip_bytes[pos + 42..pos + 46].try_into().unwrap()) as usize;

        let name = std::str::from_utf8(&zip_bytes[pos + 46..pos + 46 + name_len]).unwrap_or("");
        pos += 46 + name_len + extra_len + comment_len;

        if !name.to_ascii_lowercase().ends_with(".pgn") {
            continue;
        }
        if local_off + 30 > zip_bytes.len() {
            return Err(anyhow!("corrupt ZIP local header"));
        }
        let l_name_len = u16::from_le_bytes([zip_bytes[local_off + 26], zip_bytes[local_off + 27]]) as usize;
        let l_extra_len = u16::from_le_bytes([zip_bytes[local_off + 28], zip_bytes[local_off + 29]]) as usize;
        let data_start = local_off + 30 + l_name_len + l_extra_len;
        if data_start + comp_size > zip_bytes.len() {
            return Err(anyhow!("corrupt ZIP compressed payload"));
        }
        let comp_slice = &zip_bytes[data_start..data_start + comp_size];
        return match method {
            0 => Ok(comp_slice.to_vec()),
            8 => {
                let mut dec = DeflateDecoder::new(comp_slice);
                let mut out = Vec::new();
                dec.read_to_end(&mut out)?;
                Ok(out)
            }
            m => Err(anyhow!("unsupported ZIP compression method {m}")),
        };
    }

    Err(anyhow!("no .pgn file found inside TWIC zip archive"))
}

/// The PGN of one issue, from its address.
/// `progress` is told how much has arrived, from 0 to 1, if the site says how much there is.
pub async fn download(client: &reqwest::Client, url: &str, progress: impl Fn(f32)) -> Result<Vec<u8>> {
    let mut resp = client.get(url).send().await.with_context(|| format!("GET {url} failed"))?;
    if !resp.status().is_success() {
        return Err(anyhow!("{url} returned HTTP {}", resp.status()));
    }
    let size = resp.content_length();
    let mut zip = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        zip.extend_from_slice(&chunk);
        if let Some(size) = size.filter(|&s| s > 0) {
            progress(zip.len() as f32 / size as f32);
        }
    }
    extract_pgn_from_zip(&zip)
}

/// Adds one issue. If this is stopped, even by a power cut, the database stays as it was.
pub fn import_issue(
    pgn: &[u8],
    dir: &Path,
    max_ply: usize,
    issue: u32,
    cancel: Option<&AtomicBool>,
) -> Result<ImportStats> {
    // Some issues are in the older Windows encoding.
    let text = match std::str::from_utf8(pgn) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => pgn.iter().map(|&b| b as char).collect::<String>().into(),
    };
    import_twic(Cursor::new(text.as_bytes()), dir, max_ply, issue, cancel)
}

/// The highest issue number a page of the site links to.
pub fn newest_issue(page: &str) -> Option<u32> {
    page.split("/zips/twic")
        .skip(1)
        .filter_map(|rest| rest.split_once("g.zip")?.0.parse().ok())
        .max()
}

/// Download and incrementally import a single TWIC issue (e.g. 1600) with deduplication.
pub async fn update_twic_issue(
    issue: u32,
    out_dir: &Path,
    max_ply: usize,
) -> Result<Option<ImportStats>> {
    if let Ok(meta) = DbMeta::load(out_dir) {
        if meta.twic_issues.contains(&issue) {
            info!(issue, "TWIC issue already imported; skipping");
            return Ok(None);
        }
    }

    let url = format!("https://theweekinchess.com/zips/twic{issue}g.zip");
    info!(issue, %url, "Downloading TWIC archive");
    let client = reqwest::Client::builder()
        .user_agent("chess-database-client")
        .build()?;
    let pgn = download(&client, &url, |_| {}).await?;
    import_issue(&pgn, out_dir, max_ply, issue, None).map(Some)
}

/// Download and incrementally import an inclusive range of TWIC issues (e.g. `1590..=1600`).
pub async fn update_twic_range(
    from_issue: u32,
    to_issue: u32,
    out_dir: &Path,
    max_ply: usize,
) -> Result<TwicUpdateStats> {
    let mut summary = TwicUpdateStats::default();
    for issue in from_issue..=to_issue {
        match update_twic_issue(issue, out_dir, max_ply).await? {
            Some(st) => {
                summary.issues_imported.push(issue);
                summary.games_added += st.games_added;
                summary.duplicates_skipped += st.duplicates_skipped;
                summary.parse_errors += st.parse_errors;
            }
            None => {
                summary.issues_skipped.push(issue);
            }
        }
    }
    Ok(summary)
}
