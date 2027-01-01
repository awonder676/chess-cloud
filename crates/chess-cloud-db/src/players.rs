//! Which games each player is in, so that looking one up does not read every game.
//! A large database keeps this in `players.idx`, made at the first use. Games added later are
//! read at the end of `games.bin`.
use crate::categories::CategoryFlags;
use crate::format::{GameRecord, GAME_RECORD_SIZE};
use anyhow::{ensure, Context, Result};
use memmap2::Mmap;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use tracing::warn;

const FILE: &str = "players.idx";
const MAGIC: &[u8; 8] = b"TLNPLAY1";
/// Magic, then `built_at`, the number of games and the number of players.
const HEADER: usize = 32;
const ENTRY: usize = 24;
/// Smaller databases are read fast enough without a file.
const MIN_GAMES: usize = 500_000;
/// The file is made again when this many games are missing from it.
const MAX_MISSING: usize = 500_000;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct PlayerStatEntry {
    pub id: u32,
    pub white: u32,
    pub black: u32,
    pub max_elo: u16,
    pub last_elo: u16,
    pub last_year: u16,
    /// Where the player's games start in the list.
    start: u32,
    /// Games in the list. Later ones are in `Players::later`.
    count: u32,
}

impl PlayerStatEntry {
    fn add(&mut self, white: bool, elo: u16, year: u16) {
        if white {
            self.white += 1;
        } else {
            self.black += 1;
        }
        self.max_elo = self.max_elo.max(elo);
        if year >= self.last_year {
            self.last_year = year;
            if elo > 0 {
                self.last_elo = elo;
            }
        }
    }

    fn to_bytes(self) -> [u8; ENTRY] {
        let mut b = [0; ENTRY];
        for (i, n) in [self.id, self.white, self.black, self.start].into_iter().enumerate() {
            b[i * 4..i * 4 + 4].copy_from_slice(&n.to_le_bytes());
        }
        for (i, n) in [self.max_elo, self.last_elo, self.last_year].into_iter().enumerate() {
            b[16 + i * 2..18 + i * 2].copy_from_slice(&n.to_le_bytes());
        }
        b
    }

    fn from_bytes(b: &[u8]) -> Self {
        let long = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let short = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let (white, black) = (long(4), long(8));
        Self {
            id: long(0),
            white,
            black,
            start: long(12),
            max_elo: short(16),
            last_elo: short(18),
            last_year: short(20),
            count: white + black,
        }
    }
}

enum Lists {
    Memory(Vec<u32>),
    /// The file, and where the lists start in it.
    File(Mmap, usize),
}

pub(crate) struct Players {
    /// The players with the most games first.
    entries: Vec<PlayerStatEntry>,
    lists: Lists,
    later: HashMap<u32, Vec<u32>>,
}

/// Each player of a game, except in games from the FICS server.
fn sides(rec: &GameRecord) -> impl Iterator<Item = (u32, bool, u16)> {
    let used = (rec.flags & CategoryFlags::FICS) == 0;
    [(rec.white_id, true, rec.white_elo), (rec.black_id, false, rec.black_elo)]
        .into_iter()
        .filter(move |side| used && side.0 > 0)
}

fn records(games: &[u8]) -> impl Iterator<Item = (u32, GameRecord)> + '_ {
    games.chunks_exact(GAME_RECORD_SIZE).enumerate().map(|(i, b)| (i as u32, GameRecord::from_bytes(b)))
}

impl Players {
    /// `built_at` tells a rebuilt database from one that only had games added.
    pub fn open(dir: &Path, built_at: i64, games: &[u8]) -> Self {
        let total = games.len() / GAME_RECORD_SIZE;
        if total < MIN_GAMES {
            return Self::build(games);
        }
        if let Ok(players) = Self::load(dir, built_at, games) {
            return players;
        }
        let players = Self::build(games);
        // The database may be in a folder that cannot be written to.
        match players.save(dir, built_at, total).and_then(|()| Self::load(dir, built_at, games)) {
            Ok(saved) => saved,
            Err(err) => {
                warn!("Could not save the player list: {err:#}");
                players
            }
        }
    }

    fn build(games: &[u8]) -> Self {
        let mut places: HashMap<u32, u32> = HashMap::new();
        let mut entries: Vec<PlayerStatEntry> = Vec::new();
        for (_, rec) in records(games) {
            for (id, white, elo) in sides(&rec) {
                let place = *places.entry(id).or_insert_with(|| {
                    entries.push(PlayerStatEntry { id, ..Default::default() });
                    entries.len() as u32 - 1
                });
                entries[place as usize].add(white, elo, rec.year);
            }
        }
        entries.sort_unstable_by_key(|e| (std::cmp::Reverse(e.white + e.black), e.id));
        let mut start = 0;
        for (i, e) in entries.iter_mut().enumerate() {
            places.insert(e.id, i as u32);
            e.start = start;
            start += e.white + e.black;
        }
        let mut lists = vec![0u32; start as usize];
        for (game, rec) in records(games) {
            for (id, ..) in sides(&rec) {
                let e = &mut entries[places[&id] as usize];
                lists[(e.start + e.count) as usize] = game;
                e.count += 1;
            }
        }
        Self { entries, lists: Lists::Memory(lists), later: HashMap::new() }
    }

    fn save(&self, dir: &Path, built_at: i64, total: usize) -> Result<()> {
        let Lists::Memory(lists) = &self.lists else { return Ok(()) };
        let tmp = dir.join(format!("players-{}.tmp", std::process::id()));
        let write = || -> Result<()> {
            let mut out = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
            out.write_all(MAGIC)?;
            out.write_all(&built_at.to_le_bytes())?;
            out.write_all(&(total as u64).to_le_bytes())?;
            out.write_all(&(self.entries.len() as u64).to_le_bytes())?;
            for e in &self.entries {
                out.write_all(&e.to_bytes())?;
            }
            for game in lists {
                out.write_all(&game.to_le_bytes())?;
            }
            out.into_inner()?.sync_all()?;
            std::fs::rename(&tmp, dir.join(FILE))?;
            Ok(())
        };
        write().inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    fn load(dir: &Path, built_at: i64, games: &[u8]) -> Result<Self> {
        let file = File::open(dir.join(FILE))?;
        // SAFETY: the file is only ever replaced as a whole.
        let map = unsafe { Mmap::map(&file)? };
        let long = |at: usize| -> Result<u64> {
            let b = map.get(at..at + 8).context("the player list is cut off")?;
            Ok(u64::from_le_bytes(b.try_into()?))
        };
        ensure!(map.get(..8) == Some(MAGIC.as_slice()) && long(8)? == built_at as u64, "another database");
        let covered = long(16)? as usize;
        let total = games.len() / GAME_RECORD_SIZE;
        ensure!(covered <= total && total - covered <= MAX_MISSING, "too old");
        let at = HEADER + long(24)? as usize * ENTRY;
        let mut entries: Vec<PlayerStatEntry> =
            map.get(HEADER..at).context("the player list is cut off")?.chunks_exact(ENTRY).map(PlayerStatEntry::from_bytes).collect();
        let listed: usize = entries.iter().map(|e| e.count as usize).sum();
        ensure!(map.len() == at + listed * 4, "the player list has the wrong size");
        let mut later: HashMap<u32, Vec<u32>> = HashMap::new();
        let newer = &games[covered * GAME_RECORD_SIZE..];
        // Only needed to add games, and not small.
        let mut places: HashMap<u32, u32> = match newer.len() {
            0 => HashMap::new(),
            _ => entries.iter().enumerate().map(|(i, e)| (e.id, i as u32)).collect(),
        };
        for (i, rec) in records(newer) {
            for (id, white, elo) in sides(&rec) {
                let place = *places.entry(id).or_insert_with(|| {
                    entries.push(PlayerStatEntry { id, ..Default::default() });
                    entries.len() as u32 - 1
                });
                entries[place as usize].add(white, elo, rec.year);
                later.entry(id).or_default().push(covered as u32 + i);
            }
        }
        if !later.is_empty() {
            entries.sort_unstable_by_key(|e| (std::cmp::Reverse(e.white + e.black), e.id));
        }
        Ok(Self { entries, lists: Lists::File(map, at), later })
    }

    pub fn list(&self) -> &[PlayerStatEntry] {
        &self.entries
    }

    pub fn get(&self, id: u32) -> Option<&PlayerStatEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Ids of the player's games, oldest entry in the database first.
    pub fn games_of(&self, id: u32) -> Vec<u32> {
        let Some(e) = self.get(id) else { return Vec::new() };
        let (from, to) = (e.start as usize, (e.start + e.count) as usize);
        let mut games: Vec<u32> = match &self.lists {
            Lists::Memory(lists) => lists[from..to].to_vec(),
            Lists::File(map, at) => map[at + from * 4..at + to * 4]
                .chunks_exact(4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect(),
        };
        games.extend(self.later.get(&id).into_iter().flatten());
        games
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(white_id: u32, black_id: u32, elo: u16, year: u16) -> Vec<u8> {
        GameRecord { white_id, black_id, white_elo: elo, year, ..Default::default() }.to_bytes().to_vec()
    }

    #[test]
    fn saved_list_with_later_games_equals_a_fresh_one() {
        let dir = std::env::temp_dir().join(format!("talon-players-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = [game(1, 2, 2500, 2020), game(3, 1, 2400, 2021), game(0, 2, 0, 2021)].concat();
        Players::build(&first).save(&dir, 7, 3).unwrap();
        let all = [first.clone(), game(2, 1, 2600, 2022), game(4, 1, 2300, 2022)].concat();
        let (loaded, fresh) = (Players::load(&dir, 7, &all).unwrap(), Players::build(&all));
        assert_eq!(loaded.games_of(1), [0, 1, 3, 4]);
        for id in 0..6 {
            assert_eq!(loaded.games_of(id), fresh.games_of(id), "player {id}");
            let stats = |p: &Players| p.get(id).map(|e| (e.white, e.black, e.max_elo, e.last_elo, e.last_year));
            assert_eq!(stats(&loaded), stats(&fresh), "player {id}");
        }
        assert!(Players::load(&dir, 8, &all).is_err(), "a rebuilt database needs a new list");
        assert!(Players::load(&dir, 7, &first[..80]).is_err(), "the list knows games that are gone");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
