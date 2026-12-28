use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const NUM_SHARDS: usize = 256;

pub const RESULT_UNKNOWN: u8 = 0;
pub const RESULT_WHITE_WIN: u8 = 1;
pub const RESULT_DRAW: u8 = 2;
pub const RESULT_BLACK_WIN: u8 = 3;

pub const SOURCE_CBH: u8 = 0;
pub const SOURCE_PGN: u8 = 1;

pub const GAME_RECORD_SIZE: usize = 40;
pub const DIR_ENTRY_SIZE: usize = 20;
pub const POSTING_SIZE: usize = 6;
pub const RAW_POSTING_SIZE: usize = 14;
pub const STRING_IDX_SIZE: usize = 12;

/// Fixed-size 40-byte game metadata record stored in `games.bin`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GameRecord {
    pub white_id: u32,
    pub black_id: u32,
    pub event_id: u32,
    pub site_id: u32,
    pub moves_offset: u64,
    pub white_elo: u16,
    pub black_elo: u16,
    pub year: u16,
    pub moves_len: u16,
    pub flags: u8,
    pub result: u8,
    pub eco: [u8; 3],
    pub source_kind: u8,
    pub month: u8,
    pub day: u8,
}

impl GameRecord {
    #[inline]
    pub fn to_bytes(&self) -> [u8; GAME_RECORD_SIZE] {
        let mut b = [0u8; GAME_RECORD_SIZE];
        b[0..4].copy_from_slice(&self.white_id.to_le_bytes());
        b[4..8].copy_from_slice(&self.black_id.to_le_bytes());
        b[8..12].copy_from_slice(&self.event_id.to_le_bytes());
        b[12..16].copy_from_slice(&self.site_id.to_le_bytes());
        b[16..24].copy_from_slice(&self.moves_offset.to_le_bytes());
        b[24..26].copy_from_slice(&self.white_elo.to_le_bytes());
        b[26..28].copy_from_slice(&self.black_elo.to_le_bytes());
        b[28..30].copy_from_slice(&self.year.to_le_bytes());
        b[30..32].copy_from_slice(&self.moves_len.to_le_bytes());
        b[32] = self.flags;
        b[33] = self.result;
        b[34..37].copy_from_slice(&self.eco);
        b[37] = self.source_kind;
        b[38] = self.month;
        b[39] = self.day;
        b
    }

    #[inline]
    pub fn from_bytes(b: &[u8]) -> Self {
        Self {
            white_id: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            black_id: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            event_id: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            site_id: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
            moves_offset: u64::from_le_bytes([
                b[16], b[17], b[18], b[19], b[20], b[21], b[22], b[23],
            ]),
            white_elo: u16::from_le_bytes([b[24], b[25]]),
            black_elo: u16::from_le_bytes([b[26], b[27]]),
            year: u16::from_le_bytes([b[28], b[29]]),
            moves_len: u16::from_le_bytes([b[30], b[31]]),
            flags: b[32],
            result: b[33],
            eco: [b[34], b[35], b[36]],
            source_kind: b[37],
            month: b[38],
            day: b[39],
        }
    }

    pub fn result_str(&self) -> &'static str {
        match self.result {
            RESULT_WHITE_WIN => "1-0",
            RESULT_DRAW => "1/2-1/2",
            RESULT_BLACK_WIN => "0-1",
            _ => "*",
        }
    }

    pub fn eco_string(&self) -> String {
        if self.eco[0] == 0 {
            return String::new();
        }
        String::from_utf8_lossy(&self.eco)
            .trim_end_matches('\0')
            .to_string()
    }
}

pub fn parse_result_str(s: &str) -> u8 {
    match s.trim() {
        "1-0" => RESULT_WHITE_WIN,
        "0-1" => RESULT_BLACK_WIN,
        "1/2-1/2" | "1/2" => RESULT_DRAW,
        _ => RESULT_UNKNOWN,
    }
}

/// 20-byte sorted directory entry in `shards/shard_XX.dir`.
#[derive(Debug, Clone, Copy)]
pub struct DirEntry {
    pub zobrist: u64,
    pub postings_offset: u64,
    pub count: u32,
}

impl DirEntry {
    #[inline]
    pub fn to_bytes(&self) -> [u8; DIR_ENTRY_SIZE] {
        let mut b = [0u8; DIR_ENTRY_SIZE];
        b[0..8].copy_from_slice(&self.zobrist.to_le_bytes());
        b[8..16].copy_from_slice(&self.postings_offset.to_le_bytes());
        b[16..20].copy_from_slice(&self.count.to_le_bytes());
        b
    }

    #[inline]
    pub fn from_bytes(b: &[u8]) -> Self {
        Self {
            zobrist: u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
            postings_offset: u64::from_le_bytes([
                b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15],
            ]),
            count: u32::from_le_bytes([b[16], b[17], b[18], b[19]]),
        }
    }
}

/// 6-byte posting entry in `shards/shard_XX.post`.
#[derive(Debug, Clone, Copy)]
pub struct Posting {
    pub game_id: u32,
    pub move_word: u16,
}

impl Posting {
    #[inline]
    pub fn to_bytes(&self) -> [u8; POSTING_SIZE] {
        let mut b = [0u8; POSTING_SIZE];
        b[0..4].copy_from_slice(&self.game_id.to_le_bytes());
        b[4..6].copy_from_slice(&self.move_word.to_le_bytes());
        b
    }

    #[inline]
    pub fn from_bytes(b: &[u8]) -> Self {
        Self {
            game_id: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            move_word: u16::from_le_bytes([b[4], b[5]]),
        }
    }
}

/// 14-byte unsorted posting written to `shards/shard_XX.raw` during ingestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RawPosting {
    pub zobrist: u64,
    pub game_id: u32,
    pub move_word: u16,
}

impl RawPosting {
    #[inline]
    pub fn to_bytes(&self) -> [u8; RAW_POSTING_SIZE] {
        let mut b = [0u8; RAW_POSTING_SIZE];
        b[0..8].copy_from_slice(&self.zobrist.to_le_bytes());
        b[8..12].copy_from_slice(&self.game_id.to_le_bytes());
        b[12..14].copy_from_slice(&self.move_word.to_le_bytes());
        b
    }

    #[inline]
    pub fn from_bytes(b: &[u8]) -> Self {
        Self {
            zobrist: u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
            game_id: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            move_word: u16::from_le_bytes([b[12], b[13]]),
        }
    }
}

#[inline]
pub fn shard_for_hash(zobrist: u64) -> usize {
    (zobrist >> 56) as usize
}

/// Database metadata persisted in `meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbMeta {
    pub version: u32,
    pub total_games: u64,
    pub max_ply: usize,
    pub shards: usize,
    pub built_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub twic_issues: Vec<u32>,
    pub sources: Vec<String>,
}

impl DbMeta {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("meta.json");
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        let path = dir.join("meta.json");
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(&path, text)?;
        Ok(())
    }
}

/// Append-only string interner backed by `strings.bin` + `strings.idx`.
pub struct StringInterner {
    map: HashMap<String, u32>,
    data: BufWriter<File>,
    idx: BufWriter<File>,
    next_id: u32,
    data_offset: u64,
}

impl StringInterner {
    pub fn create(dir: &Path) -> Result<Self> {
        let data = BufWriter::with_capacity(256 * 1024, File::create(dir.join("strings.bin"))?);
        let idx = BufWriter::with_capacity(64 * 1024, File::create(dir.join("strings.idx"))?);
        let mut s = Self {
            map: HashMap::with_capacity(250_000),
            data,
            idx,
            next_id: 0,
            data_offset: 0,
        };
        // Reserve id 0 as empty string.
        s.intern("")?;
        Ok(s)
    }

    pub fn open_append(dir: &Path) -> Result<Self> {
        let bin_path = dir.join("strings.bin");
        let idx_path = dir.join("strings.idx");
        let mut map = HashMap::new();
        let mut next_id = 0u32;

        if bin_path.exists() && idx_path.exists() {
            let data_bytes = std::fs::read(&bin_path)?;
            let idx_bytes = std::fs::read(&idx_path)?;
            let count = idx_bytes.len() / STRING_IDX_SIZE;
            map.reserve(count);
            for i in 0..count {
                let off = i * STRING_IDX_SIZE;
                let s_off = u64::from_le_bytes(idx_bytes[off..off + 8].try_into().unwrap()) as usize;
                let s_len =
                    u32::from_le_bytes(idx_bytes[off + 8..off + 12].try_into().unwrap()) as usize;
                if s_off + s_len <= data_bytes.len() {
                    let s = String::from_utf8_lossy(&data_bytes[s_off..s_off + s_len]).into_owned();
                    map.insert(s, i as u32);
                }
            }
            next_id = count as u32;
        }

        let mut data_file = OpenOptions::new().create(true).append(true).open(&bin_path)?;
        let data_offset = data_file.seek(SeekFrom::End(0))?;
        let idx_file = OpenOptions::new().create(true).append(true).open(&idx_path)?;

        let mut s = Self {
            map,
            data: BufWriter::with_capacity(256 * 1024, data_file),
            idx: BufWriter::with_capacity(64 * 1024, idx_file),
            next_id,
            data_offset,
        };
        if s.next_id == 0 {
            s.intern("")?;
        }
        Ok(s)
    }

    pub fn intern(&mut self, s: &str) -> Result<u32> {
        if let Some(&id) = self.map.get(s) {
            return Ok(id);
        }
        let id = self.next_id;
        let bytes = s.as_bytes();
        let len = bytes.len() as u32;
        self.data.write_all(bytes)?;
        let mut entry = [0u8; STRING_IDX_SIZE];
        entry[0..8].copy_from_slice(&self.data_offset.to_le_bytes());
        entry[8..12].copy_from_slice(&len.to_le_bytes());
        self.idx.write_all(&entry)?;
        self.data_offset += bytes.len() as u64;
        self.next_id += 1;
        self.map.insert(s.to_owned(), id);
        Ok(id)
    }

    pub fn flush(&mut self) -> Result<()> {
        self.data.flush()?;
        self.idx.flush()?;
        Ok(())
    }
}

/// Fast 64-bit FNV-1a signature for game deduplication (TWIC / PGN incremental updates).
pub fn game_dedup_hash(
    white: &str,
    black: &str,
    year: u16,
    result: u8,
    moves: &[u16],
) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut h = FNV_OFFSET;
    let mix = |h: &mut u64, byte: u8| {
        *h ^= byte as u64;
        *h = h.wrapping_mul(FNV_PRIME);
    };

    // Normalize player surnames (up to comma, lowercase ASCII letters only).
    for name in [white, black] {
        let surname = name.split(',').next().unwrap_or(name);
        for b in surname.bytes() {
            if b.is_ascii_alphabetic() {
                mix(&mut h, b.to_ascii_lowercase());
            }
        }
        mix(&mut h, 0xff);
    }

    for b in year.to_le_bytes() {
        mix(&mut h, b);
    }
    mix(&mut h, result);

    // Hash first 24 plies of the game (distinguishes different games between same players in same year).
    let take = moves.len().min(24);
    for &w in &moves[..take] {
        for b in w.to_le_bytes() {
            mix(&mut h, b);
        }
    }
    h
}

pub fn load_dedup_set(dir: &Path) -> Result<std::collections::HashSet<u64>> {
    let path = dir.join("dedup.bin");
    let mut set = std::collections::HashSet::new();
    if !path.exists() {
        return Ok(set);
    }
    let meta = std::fs::metadata(&path)?;
    set.reserve((meta.len() / 8) as usize);
    let mut reader = BufReader::with_capacity(256 * 1024, File::open(&path)?);
    let mut buf = [0u8; 8];
    while reader.read_exact(&mut buf).is_ok() {
        set.insert(u64::from_le_bytes(buf));
    }
    Ok(set)
}
