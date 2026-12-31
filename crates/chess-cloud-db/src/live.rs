//! Small, separate store for the latest broadcast games.
//!
//! Adding even one game to the reference index rewrites its shard files, so new games are kept
//! here instead: a few megabytes in memory, saved as one file that is replaced atomically.
//! Ids start at `LIVE_ID_BASE` and never change or get reused, so a result list that is already
//! on screen keeps pointing at the right games while new ones arrive.

use crate::builder::{eco_bytes, parse_header_line, parse_pgn_date};
use crate::categories::{classify_game, CategoryFilter, CategoryFlags};
use crate::format::{
    parse_result_str, GameRecord, GAME_RECORD_SIZE, RESULT_UNKNOWN, SOURCE_PGN,
};
pub use crate::format::write_atomically;
use crate::reader::{contains_ascii_ignore_case, next_move_from, DbReader, LookupGame};
use anyhow::{anyhow, bail, Context, Result};
use gigachess::database::{moves2_to_san_movetext, parse_movetext_to_moves2};
use gigachess::fen::parse_fen;
use gigachess::san::move_to_san;
use gigachess::{Board, Move};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;

pub const LIVE_ID_BASE: u32 = 0xF000_0000;
/// Oldest games are dropped past this, so the store stays small.
const MAX_GAMES: usize = 50_000;
const MAGIC: &[u8; 8] = b"TLNLIVE1";
const START_FEN: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
/// Two copies of a game must share this many opening plies (or all of them, if shorter).
const MATCH_PLIES: usize = 20;

pub struct LiveGame {
    pub id: u32,
    /// Id of the game on Lichess.
    pub key: Box<str>,
    pub round_id: Arc<str>,
    pub round: Box<str>,
    pub white: Box<str>,
    pub black: Box<str>,
    pub event: Arc<str>,
    pub site: Arc<str>,
    /// Ratings, date, result, ECO and flags. String ids and offsets are unused here.
    pub rec: GameRecord,
    pub moves: Box<[u8]>,
    /// The reference database holds this game too, so this copy is hidden.
    pub official: bool,
}

impl LiveGame {
    pub fn day(&self) -> u32 {
        self.rec.year as u32 * 10_000 + self.rec.month as u32 * 100 + self.rec.day as u32
    }

    pub fn finished(&self) -> bool {
        self.rec.result != RESULT_UNKNOWN
    }

    fn avg_elo(&self) -> u32 {
        match (self.rec.white_elo as u32, self.rec.black_elo as u32) {
            (w, 0) => w,
            (0, b) => b,
            (w, b) => (w + b) / 2,
        }
    }

    fn words(&self) -> impl Iterator<Item = u16> + '_ {
        self.moves
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
    }

    fn next_move_from(&self, target: u64) -> Option<Option<u16>> {
        next_move_from(&self.moves, target)
    }

    pub(crate) fn to_lookup(&self) -> LookupGame {
        LookupGame {
            id: self.id,
            white: self.white.to_string(),
            black: self.black.to_string(),
            white_elo: self.rec.white_elo,
            black_elo: self.rec.black_elo,
            result: self.rec.result_str().to_string(),
            event: self.event.to_string(),
            site: self.site.to_string(),
            year: self.rec.year,
            eco: self.rec.eco_string(),
            moves: self.rec.moves_len.div_ceil(2),
            category: CategoryFlags::primary_label(self.rec.flags).to_string(),
        }
    }
}

/// What the download already covered, saved together with the games so the two always agree.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncState {
    pub last_updated: Option<i64>,
    pub next_serial: u32,
    /// Version of the reference database that `official` was worked out against.
    pub reference_stamp: String,
    pub tours: HashMap<String, TourState>,
    pub rounds: HashMap<String, RoundState>,
    /// Sections of one event, by event name.
    pub groups: HashMap<String, Vec<String>>,
    /// Rounds of tournaments that the user asked for by name. Their games are never dropped.
    pub asked_for: std::collections::HashSet<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TourState {
    pub key: String,
    /// No player reaches the rating limit, so the event is skipped from then on.
    pub skip: bool,
    /// Nothing can change before this time (seconds).
    pub next_check: i64,
    pub seen: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RoundState {
    pub last_modified: String,
    pub done: bool,
    /// Downloaded without a rating limit.
    pub all: bool,
    pub seen: i64,
}

/// Event facts that the PGN itself lacks or gets wrong.
#[derive(Debug, Clone, Default)]
pub struct EventInfo {
    pub name: String,
    pub location: String,
    /// "standard", "rapid" or "blitz" when Lichess knows it.
    pub speed: String,
    /// Start of the round, `yyyymmdd`. Zero when unknown.
    pub start_day: (u16, u8, u8),
    pub round_id: String,
    /// One player must have this rating. Zero keeps every game.
    pub min_elo: u16,
}

#[derive(Debug, Clone, Default)]
pub struct LiveQuery {
    pub filter: CategoryFilter,
    pub white: String,
    pub black: String,
    pub event: String,
    pub eco: String,
    pub result: String,
    pub sort: String,
    pub fen: String,
    pub ignore_colors: bool,
    /// Also games that the reference database has by now.
    pub official: bool,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveRow {
    #[serde(flatten)]
    pub game: LookupGame,
    pub date: String,
    pub round: String,
    pub live: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveSearchResponse {
    pub total_games: usize,
    pub matched_games: usize,
    pub elapsed_ms: f64,
    pub games: Vec<LiveRow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upsert {
    Added,
    Updated,
    Unchanged,
    /// Below the rating limit, no moves yet, Chess960, an engine, or unreadable.
    Ignored,
}

#[derive(Default)]
pub struct LiveDb {
    pub state: SyncState,
    games: Vec<LiveGame>,
    by_key: HashMap<Box<str>, usize>,
    names: HashSet<Arc<str>>,
}

fn share(names: &mut HashSet<Arc<str>>, s: &str) -> Arc<str> {
    if let Some(found) = names.get(s) {
        return found.clone();
    }
    let new: Arc<str> = s.into();
    names.insert(new.clone());
    new
}

/// Blitz, rapid or classical from a PGN `TimeControl` such as `3+2`, `900+10` or `90'/40 + 30`.
fn speed_flag(tc: &str) -> u8 {
    let mut parts = tc.split('+').map(|p| {
        let digits: String = p.trim().chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    });
    let Some(Some(mut base)) = parts.next() else {
        return 0;
    };
    if base >= 180 {
        base /= 60; // Seconds, as the PGN standard asks. Broadcasts mostly use minutes.
    }
    match base + parts.next().flatten().unwrap_or(0) {
        0 => 0,
        1..=10 => CategoryFlags::BLITZ,
        11..=59 => CategoryFlags::RAPID,
        _ => 0,
    }
}

fn live_flags(info: &EventInfo, site: &str, time_control: &str) -> u8 {
    // Only the speed is taken from the usual name matching. Its online test also matches
    // "International", and broadcast links would mark over-the-board games as online.
    let speeds = CategoryFlags::BLITZ | CategoryFlags::RAPID;
    let speed = match info.speed.as_str() {
        "blitz" | "bullet" => CategoryFlags::BLITZ,
        "rapid" => CategoryFlags::RAPID,
        "standard" => 0,
        _ => match classify_game("", "", &info.name, "", "") & speeds {
            0 => speed_flag(time_control),
            named => named,
        },
    };
    let online = [site, info.location.as_str()].iter().any(|place| {
        !place.contains("://")
            && ["online", "internet", "chess.com", "lichess"]
                .iter()
                .any(|m| contains_ascii_ignore_case(place, m))
    });
    CategoryFlags::HUMAN | speed | if online { CategoryFlags::ONLINE } else { 0 }
}

fn day_number(d: (u16, u8, u8)) -> Option<i64> {
    chrono::NaiveDate::from_ymd_opt(d.0 as i32, d.1 as u32, d.2 as u32)
        .map(|d| d.signed_duration_since(chrono::NaiveDate::default()).num_days())
}

/// Lichess fills in the day the board was set up when an organiser sends no date, which can be
/// a week early. Trust the PGN only when it is within a day of the round.
fn pick_date(pgn: (u16, u8, u8), round: (u16, u8, u8)) -> (u16, u8, u8) {
    match (day_number(pgn), day_number(round)) {
        (Some(p), Some(r)) if (p - r).abs() <= 1 => pgn,
        (_, Some(_)) => round,
        _ => pgn,
    }
}

fn opening_hash(moves: &[u8]) -> u64 {
    moves[..moves.len().min(MATCH_PLIES * 2)]
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |h, &b| {
            (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
        })
}

/// "Wei, Yi", "Wei Yi" and "Wei,Y" share a word; two different players rarely do.
fn same_player(a: &str, b: &str) -> bool {
    let words = |s: &str| -> Vec<String> {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() >= 2)
            .map(str::to_lowercase)
            .collect()
    };
    let b = words(b);
    words(a).iter().any(|w| b.contains(w))
}

impl LiveDb {
    pub fn len(&self) -> usize {
        self.games.len()
    }

    pub fn is_empty(&self) -> bool {
        self.games.is_empty()
    }

    pub fn games(&self) -> &[LiveGame] {
        &self.games
    }

    fn visible(&self) -> impl Iterator<Item = &LiveGame> {
        self.games.iter().filter(|g| !g.official)
    }

    pub fn visible_len(&self) -> usize {
        self.visible().count()
    }

    pub fn get(&self, id: u32) -> Option<&LiveGame> {
        // Ids only grow, and the list keeps insertion order.
        self.games
            .binary_search_by_key(&id, |g| g.id)
            .ok()
            .map(|i| &self.games[i])
    }

    /// Adds one downloaded game, or brings the saved copy up to date.
    pub fn upsert_pgn(&mut self, pgn: &str, info: &EventInfo) -> Upsert {
        let mut tags: HashMap<&str, String> = HashMap::with_capacity(24);
        let mut movetext = String::with_capacity(pgn.len());
        for line in pgn.lines() {
            match parse_header_line(line) {
                Some((k, v)) if movetext.trim().is_empty() => {
                    tags.insert(k, v.replace("\\\"", "\"").replace("\\\\", "\\"));
                }
                _ => {
                    movetext.push_str(line);
                    movetext.push(' ');
                }
            }
        }
        let tag = |k: &str| tags.get(k).map(String::as_str).unwrap_or("");
        let elo = |k: &str| tag(k).parse::<u16>().unwrap_or(0);
        let (white, black) = (tag("White"), tag("Black"));
        let (white_elo, black_elo) = (elo("WhiteElo"), elo("BlackElo"));
        let key = tag("GameURL").rsplit('/').next().unwrap_or("");
        if key.is_empty()
            || white.is_empty()
            || black.is_empty()
            || white_elo.max(black_elo) < info.min_elo
            || tag("WhiteTitle") == "BOT"
            || tag("BlackTitle") == "BOT"
            || !matches!(tag("Variant"), "" | "Standard" | "From Position")
            || !matches!(tag("FEN"), "" | START_FEN)
        {
            return Upsert::Ignored;
        }
        let Ok(moves) = parse_movetext_to_moves2(START_FEN, &movetext) else {
            return Upsert::Ignored;
        };
        if moves.is_empty() || moves.len() / 2 > u16::MAX as usize {
            return Upsert::Ignored;
        }

        let site = match tag("Site") {
            s if s.is_empty() || s == "?" || s.contains("://") => info.location.as_str(),
            s => s,
        };
        let name = if info.name.is_empty() {
            tag("Event")
        } else {
            &info.name
        };
        let (year, month, day) = pick_date(parse_pgn_date(tag("Date")), info.start_day);
        let eco = tag("ECO");
        let rec = GameRecord {
            white_elo,
            black_elo,
            year,
            month,
            day,
            moves_len: (moves.len() / 2) as u16,
            flags: live_flags(info, tag("Site"), tag("TimeControl")),
            result: parse_result_str(tag("Result")),
            eco: if eco.len() == 3 { eco_bytes(eco) } else { [0; 3] },
            source_kind: SOURCE_PGN,
            ..Default::default()
        };
        let moves = moves.into_boxed_slice();

        let existing = self.by_key.get(key).copied();
        if let Some(i) = existing {
            let g = &self.games[i];
            if g.rec == rec
                && g.moves == moves
                && *g.white == *white
                && *g.black == *black
                && *g.event == *name
            {
                return Upsert::Unchanged;
            }
        }
        let id = existing.map_or(LIVE_ID_BASE + self.state.next_serial, |i| self.games[i].id);
        let game = LiveGame {
            id,
            key: key.into(),
            round_id: share(&mut self.names, &info.round_id),
            round: tag("Round").into(),
            white: white.into(),
            black: black.into(),
            event: share(&mut self.names, name),
            site: share(&mut self.names, site),
            rec,
            moves,
            official: false,
        };
        match existing {
            Some(i) => {
                self.games[i] = game;
                Upsert::Updated
            }
            None => {
                self.state.next_serial += 1;
                self.by_key.insert(key.into(), self.games.len());
                self.games.push(game);
                Upsert::Added
            }
        }
    }

    /// Hides every game the reference database already has, and shows any it no longer has.
    /// Returns how many are hidden.
    pub fn hide_official(&mut self, reference: &DbReader) -> usize {
        self.state.reference_stamp = reference.meta.updated_at.to_rfc3339();
        let Some(first) = self.games.iter().map(LiveGame::day).min() else {
            return 0;
        };
        // One month of slack, because event dates in the two sources can differ.
        let from = if (first / 100) % 100 > 1 { first - 100 } else { first - 8_900 };
        // Some broadcasts break off. Such a game is the same if the reference has it with more moves.
        let broken: Vec<usize> = (0..self.games.len()).filter(|&i| !self.games[i].finished()).collect();
        let mut completed: HashSet<usize> = HashSet::new();
        let mut by_opening: HashMap<u64, Vec<u32>> = HashMap::new();
        for (id, _) in reference.games_since(from) {
            if let Some(rec) = reference.get_record(id) {
                let moves = reference.raw_moves(&rec);
                let day = rec.year as u32 * 10_000 + rec.month as u32 * 100 + rec.day as u32;
                completed.extend(broken.iter().filter(|&&i| {
                    let g = &self.games[i];
                    g.day().abs_diff(day) <= 1
                        && moves.starts_with(&g.moves)
                        && same_player(&g.white, reference.get_string(rec.white_id))
                        && same_player(&g.black, reference.get_string(rec.black_id))
                }));
                by_opening
                    .entry(opening_hash(moves))
                    .or_default()
                    .push(id);
            }
        }
        let mut hidden = 0;
        for (i, g) in self.games.iter_mut().enumerate() {
            g.official = completed.contains(&i) || g.finished()
                && by_opening.get(&opening_hash(&g.moves)).is_some_and(|ids| {
                    ids.iter().filter_map(|&id| reference.get_record(id)).any(|r| {
                        r.result == g.rec.result
                            && same_player(&g.white, reference.get_string(r.white_id))
                            && same_player(&g.black, reference.get_string(r.black_id))
                    })
                });
            hidden += g.official as usize;
        }
        hidden
    }

    /// Forgets old bookkeeping and keeps the store bounded.
    pub fn prune(&mut self, now: i64) {
        self.prune_to(now, MAX_GAMES);
    }

    fn prune_to(&mut self, now: i64, max_games: usize) {
        const DAY: i64 = 86_400;
        self.state.tours.retain(|_, t| now - t.seen < 60 * DAY);
        self.state.rounds.retain(|_, r| now - r.seen < 60 * DAY);
        let tours = &self.state.tours;
        self.state
            .groups
            .retain(|_, ids| ids.iter().any(|id| tours.contains_key(id)));
        // Tournaments that the user asked for stay, and do not push out other games either.
        let asked = &self.state.asked_for;
        let stays = |g: &LiveGame| asked.contains(&*g.round_id);
        let mut excess = self.games.iter().filter(|g| !stays(g)).count().saturating_sub(max_games);
        if excess > 0 {
            self.games.retain(|g| {
                let goes = excess > 0 && !stays(g);
                excess -= goes as usize;
                !goes
            });
            self.by_key = (self.games.iter().enumerate())
                .map(|(i, g)| (g.key.clone(), i))
                .collect();
        }
    }

    pub fn search(&self, q: &LiveQuery) -> Result<LiveSearchResponse> {
        let t0 = std::time::Instant::now();
        let low = |s: &str| s.trim().to_ascii_lowercase();
        let (white, black, event) = (low(&q.white), low(&q.black), low(&q.event));
        let eco = q.eco.trim().to_ascii_uppercase();
        let result = q.result.trim();
        let target = match q.fen.trim() {
            "" => None,
            fen => Some(parse_fen(fen).map_err(|e| anyhow!("invalid FEN: {e}"))?.zobrist()),
        };
        let has = contains_ascii_ignore_case;
        let mut hits: Vec<&LiveGame> = self
            .games
            .par_iter()
            .filter(|g| {
                (q.official || !g.official)
                    && q.filter.matches(&g.rec)
                    && (result.is_empty() || result == "any" || g.rec.result_str() == result)
                    && g.rec.eco.starts_with(eco.as_bytes())
                    && has(&g.event, &event)
                    && ((has(&g.white, &white) && has(&g.black, &black))
                        || (q.ignore_colors && has(&g.black, &white) && has(&g.white, &black)))
                    && target.is_none_or(|z| g.next_move_from(z).is_some())
            })
            .collect();
        match q.sort.as_str() {
            "elo" => hits.sort_by_key(|g| std::cmp::Reverse((g.avg_elo(), g.day()))),
            "oldest" => hits.sort_by_key(|g| (g.day(), std::cmp::Reverse(g.avg_elo()))),
            // Games still being played first, then newest and strongest.
            _ => hits.sort_by_key(|g| std::cmp::Reverse((!g.finished(), g.day(), g.avg_elo()))),
        }
        Ok(LiveSearchResponse {
            total_games: if q.official { self.len() } else { self.visible_len() },
            matched_games: hits.len(),
            games: hits
                .iter()
                .take(q.limit)
                .map(|g| LiveRow {
                    game: g.to_lookup(),
                    date: format!("{:04}.{:02}.{:02}", g.rec.year, g.rec.month, g.rec.day),
                    round: g.round.to_string(),
                    live: true,
                })
                .collect(),
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        })
    }

    /// Games that reached a position, with the move played there.
    pub(crate) fn reached(&self, target: u64, filter: &CategoryFilter) -> Vec<(&LiveGame, Option<u16>)> {
        self.games
            .par_iter()
            .filter(|g| !g.official && filter.matches(&g.rec))
            .filter_map(|g| g.next_move_from(target).map(|next| (g, next)))
            .collect()
    }

    pub fn game_pgn(&self, id: u32) -> Result<String> {
        let g = self.get(id).ok_or_else(|| anyhow!("game {id} not found"))?;
        let result = g.rec.result_str();
        let movetext = moves2_to_san_movetext(START_FEN, &g.moves, result)
            .map_err(|e| anyhow!("failed to decode moves for game {id}: {e}"))?;
        let mut pgn = String::with_capacity(movetext.len() + 320);
        let mut tag = |k: &str, v: &str| {
            let v = v.replace('\\', "\\\\").replace('"', "\\\"");
            pgn.push_str(&format!("[{k} \"{v}\"]\n"));
        };
        tag("Event", &g.event);
        tag("Site", &g.site);
        tag(
            "Date",
            &format!("{:04}.{:02}.{:02}", g.rec.year, g.rec.month, g.rec.day),
        );
        tag("Round", if g.round.is_empty() { "?" } else { &g.round });
        tag("White", &g.white);
        tag("Black", &g.black);
        tag("Result", result);
        if g.rec.white_elo > 0 {
            tag("WhiteElo", &g.rec.white_elo.to_string());
        }
        if g.rec.black_elo > 0 {
            tag("BlackElo", &g.rec.black_elo.to_string());
        }
        if g.rec.eco[0] != 0 {
            tag("ECO", &g.rec.eco_string());
        }
        pgn.push('\n');
        pgn.push_str(&movetext);
        pgn.push('\n');
        Ok(pgn)
    }

    /// Short move previews for visible rows, in the same style as the reference database.
    pub fn snippets(&self, ids: &[u32], from_fen: Option<&str>, plies: usize) -> HashMap<u32, String> {
        let start = Board::startpos().zobrist();
        let target = from_fen
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .and_then(|f| parse_fen(f).ok())
            .map_or(start, |b| b.zobrist());
        let mut out = HashMap::new();
        for g in ids.iter().filter_map(|&id| self.get(id)) {
            let mut board = Board::startpos();
            let mut parts: Vec<String> = Vec::new();
            let mut from = None;
            for (ply, word) in g.words().enumerate() {
                if from.is_none() && board.zobrist() == target {
                    from = Some(ply);
                }
                let mv = Move::from_word(word);
                if let Some(first) = from {
                    if ply >= first + plies.clamp(2, 40) {
                        parts.push("…".into());
                        break;
                    }
                    let san = move_to_san(&board, mv)
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| mv.to_uci_string());
                    parts.push(match (ply % 2, ply == first) {
                        (0, _) => format!("{}.{san}", ply / 2 + 1),
                        (_, true) => format!("{}...{san}", ply / 2 + 1),
                        _ => san,
                    });
                }
                if board.play(mv).is_err() {
                    break;
                }
            }
            if from.is_some() {
                out.insert(g.id, parts.join(" "));
            }
        }
        out
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let state = serde_json::to_vec(&self.state)?;
        let mut out = Vec::with_capacity(state.len() + self.games.len() * 400 + 32);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(state.len() as u32).to_le_bytes());
        out.extend_from_slice(&state);
        out.extend_from_slice(&(self.games.len() as u32).to_le_bytes());
        for g in &self.games {
            out.extend_from_slice(&g.id.to_le_bytes());
            out.push(g.official as u8);
            out.extend_from_slice(&g.rec.to_bytes());
            for s in [&*g.key, &*g.round_id, &*g.round, &*g.white, &*g.black, &*g.event, &*g.site] {
                // Cut absurdly long names instead of failing the whole save.
                let mut end = s.len().min(u16::MAX as usize);
                while !s.is_char_boundary(end) {
                    end -= 1;
                }
                out.extend_from_slice(&(end as u16).to_le_bytes());
                out.extend_from_slice(&s.as_bytes()[..end]);
            }
            out.extend_from_slice(&g.moves);
        }
        out.extend_from_slice(&checksum(&out).to_le_bytes());
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 24 || &bytes[..8] != MAGIC {
            bail!("not a latest-games file");
        }
        let (body, sum) = bytes.split_at(bytes.len() - 8);
        if sum != checksum(body).to_le_bytes() {
            bail!("latest-games file is damaged");
        }
        let mut at = 8usize;
        let mut take = |n: usize| -> Result<&[u8]> {
            let part = body.get(at..at + n).context("latest-games file ends early")?;
            at += n;
            Ok(part)
        };
        let u32_of = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let n = u32_of(take(4)?) as usize;
        let mut db = Self {
            state: serde_json::from_slice(take(n)?)?,
            ..Default::default()
        };
        let count = u32_of(take(4)?) as usize;
        db.games.reserve(count.min(MAX_GAMES));
        for i in 0..count {
            let id = u32_of(take(4)?);
            let official = take(1)?[0] != 0;
            let rec = GameRecord::from_bytes(take(GAME_RECORD_SIZE)?);
            let mut text = || -> Result<&str> {
                let len = take(2)?;
                let len = u16::from_le_bytes([len[0], len[1]]) as usize;
                Ok(std::str::from_utf8(take(len)?)?)
            };
            let key: Box<str> = text()?.into();
            let round_id = share(&mut db.names, text()?);
            let round = text()?.into();
            let white = text()?.into();
            let black = text()?.into();
            let event = share(&mut db.names, text()?);
            let site = share(&mut db.names, text()?);
            let moves = take(rec.moves_len as usize * 2)?.into();
            db.by_key.insert(key.clone(), i);
            db.games.push(LiveGame {
                id,
                key,
                round_id,
                round,
                white,
                black,
                event,
                site,
                rec,
                moves,
                official,
            });
        }
        Ok(db)
    }

    /// How many games a saved store holds, without reading them.
    pub fn count_in(path: &Path) -> Result<usize> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = fs::File::open(path)?;
        let mut head = [0u8; 12];
        file.read_exact(&mut head)?;
        if &head[..8] != MAGIC {
            bail!("not a latest-games file");
        }
        let state = u32::from_le_bytes([head[8], head[9], head[10], head[11]]);
        file.seek(SeekFrom::Current(state as i64))?;
        let mut count = [0u8; 4];
        file.read_exact(&mut count)?;
        Ok(u32::from_le_bytes(count) as usize)
    }

    /// How many games of these rounds are here in full, so that they will not be sent again.
    pub fn games_of_done_rounds<'a>(&self, rounds: impl Iterator<Item = &'a str>) -> usize {
        let rounds: std::collections::HashSet<&str> = rounds
            .filter(|id| self.state.rounds.get(*id).is_some_and(|r| r.done && r.all))
            .collect();
        self.games.iter().filter(|g| rounds.contains(&*g.round_id)).count()
    }

    /// Reads the store. A missing file is an empty store.
    pub fn load(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(bytes) => Self::from_bytes(&bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
        }
    }
}

fn checksum(bytes: &[u8]) -> u64 {
    // FNV over 8-byte words: fast enough to be invisible at load.
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ bytes.len() as u64;
    for c in bytes.chunks(8) {
        let mut w = [0u8; 8];
        w[..c.len()].copy_from_slice(c);
        h = (h ^ u64::from_le_bytes(w)).wrapping_mul(0x0100_0000_01b3);
        h ^= h >> 29;
    }
    h
}

/// The newest day (`yyyymmdd`) the reference database covers well, up to `today`.
/// A few stray or misdated games do not count as coverage.
pub fn reference_covers_until(reference: &DbReader, from_day: u32, today: u32) -> Option<u32> {
    let mut per_day: HashMap<u32, u32> = HashMap::new();
    for (_, day) in reference.games_since(from_day) {
        *per_day.entry(day).or_default() += 1;
    }
    per_day
        .into_iter()
        .filter(|&(day, games)| day <= today && games >= 200)
        .map(|(day, _)| day)
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::import_pgn_reader;

    #[test]
    fn a_tournament_that_was_asked_for_is_never_dropped() {
        let mut db = LiveDb::default();
        for n in 1..=6 {
            let pgn = format!("[Event \"E\"]\n[GameURL \"https://lichess.org/broadcast/a/b/r/game{n}\"]\n[White \"W{n}\"]\n[Black \"B\"]\n[WhiteElo \"2500\"]\n[Result \"1-0\"]\n\n1. e4 e5 1-0\n");
            let info = EventInfo { round_id: format!("round{}", n % 2), ..info() };
            assert!(matches!(db.upsert_pgn(&pgn, &info), Upsert::Added));
        }
        db.state.asked_for.insert("round1".into());
        db.prune_to(0, 1);
        let mut left: Vec<&str> = db.games.iter().map(|g| &*g.white).collect();
        left.sort();
        assert_eq!(left, ["W1", "W3", "W5", "W6"]);
    }

    fn info() -> EventInfo {
        EventInfo {
            name: "37. International Chess Festival".into(),
            location: "Kraków, Poland".into(),
            speed: "standard".into(),
            start_day: (2026, 12, 27),
            round_id: "round001".into(),
            min_elo: 2200,
        }
    }

    fn pgn(key: &str, white: &str, elo: u16, result: &str, moves: &str) -> String {
        format!(
            "[Event \"x\"]\n[Site \"https://lichess.org/broadcast/a/b/round001/{key}\"]\n[Date \"2026.12.20\"]\n[Round \"1.1\"]\n[White \"{white}\"]\n[Black \"Costache, Andrei\"]\n[Result \"{result}\"]\n[WhiteElo \"{elo}\"]\n[BlackElo \"2100\"]\n[ECO \"B30\"]\n[GameURL \"https://lichess.org/broadcast/a/b/round001/{key}\"]\n\n{moves} {result}\n"
        )
    }

    const MOVES: &str = "1. e4 { [%eval 0.18] [%clk 1:30:56] } 1... c5 2. Nf3 Nc6 3. Bb5";

    fn after(moves: &[&str]) -> String {
        let mut b = Board::startpos();
        for m in moves {
            b.play(gigachess::san::san_to_move(&b, m).unwrap()).unwrap();
        }
        b.to_fen()
    }

    #[test]
    fn games_are_filtered_dated_and_flagged() {
        let mut db = LiveDb::default();
        let low = pgn("aaaaaaaa", "Low, Player", 2199, "1-0", MOVES);
        assert_eq!(db.upsert_pgn(&low, &info()), Upsert::Ignored);
        // Every game of a top event is kept.
        let top = EventInfo { min_elo: 0, ..info() };
        assert_eq!(db.upsert_pgn(&low, &top), Upsert::Added);
        assert_eq!(db.upsert_pgn(&pgn("b", "No, Moves", 2500, "*", ""), &info()), Upsert::Ignored);
        let g = &db.games()[0];
        // The board was created a week before the round, and the site is a Lichess link.
        assert_eq!(g.day(), 20261227);
        assert_eq!(&*g.site, "Kraków, Poland");
        assert_eq!(g.rec.flags, CategoryFlags::HUMAN);
        assert_eq!(speed_flag("3+2"), CategoryFlags::BLITZ);
        assert_eq!(speed_flag("180+2"), CategoryFlags::BLITZ);
        assert_eq!(speed_flag("15+10"), CategoryFlags::RAPID);
        assert_eq!(speed_flag("90'/40 + 30 +30'"), 0);
        assert_eq!(speed_flag("5400+30"), 0);
    }

    #[test]
    fn updates_keep_the_id_and_unfinished_games_can_be_found() {
        let mut db = LiveDb::default();
        db.upsert_pgn(&pgn("k1", "Gumularz, Szymon", 2607, "*", "1. e4 c5"), &info());
        let id = db.games()[0].id;
        assert_eq!(id, LIVE_ID_BASE);
        // It can still be found.
        let q = LiveQuery { white: "gumul".into(), limit: 10, ..Default::default() };
        assert_eq!(db.search(&q).unwrap().games[0].game.result, "*");

        let done = pgn("k1", "Gumularz, Szymon", 2607, "1-0", MOVES);
        assert_eq!(db.upsert_pgn(&done, &info()), Upsert::Updated);
        assert_eq!(db.upsert_pgn(&done, &info()), Upsert::Unchanged);
        assert_eq!((db.len(), db.games()[0].id), (1, id));
        assert!(db.game_pgn(id).unwrap().contains("1. e4 c5 2. Nf3 Nc6 3. Bb5 1-0"));
    }

    #[test]
    fn search_matches_colors_and_positions() {
        let mut db = LiveDb::default();
        db.upsert_pgn(&pgn("k1", "Gumularz, Szymon", 2607, "1-0", MOVES), &info());
        let count = |q: LiveQuery| db.search(&LiveQuery { limit: 10, ..q }).unwrap().matched_games;
        assert_eq!(count(LiveQuery { black: "gumul".into(), ..Default::default() }), 0);
        assert_eq!(count(LiveQuery { black: "gumul".into(), ignore_colors: true, ..Default::default() }), 1);
        assert_eq!(count(LiveQuery { eco: "b3".into(), ..Default::default() }), 1);
        assert_eq!(count(LiveQuery { eco: "C".into(), ..Default::default() }), 0);
        assert_eq!(count(LiveQuery { fen: after(&["e4", "c5"]), ..Default::default() }), 1);
        assert_eq!(count(LiveQuery { fen: after(&["d4"]), ..Default::default() }), 0);
        let id = db.games()[0].id;
        let s = db.snippets(&[id], Some(&after(&["e4"])), 14);
        assert_eq!(s[&id], "1...c5 2.Nf3 Nc6 3.Bb5");
    }

    #[test]
    fn saving_round_trips_and_damage_is_detected() {
        let mut db = LiveDb::default();
        db.upsert_pgn(&pgn("k1", "Gumularz, Szymon", 2607, "1-0", MOVES), &info());
        db.state.rounds.insert("round001".into(), RoundState { done: true, ..Default::default() });
        let bytes = db.to_bytes().unwrap();
        let mut again = LiveDb::from_bytes(&bytes).unwrap();
        assert_eq!(again.game_pgn(LIVE_ID_BASE).unwrap(), db.game_pgn(LIVE_ID_BASE).unwrap());
        assert!(again.state.rounds["round001"].done);
        assert_eq!(
            again.upsert_pgn(&pgn("k2", "New, Player", 2500, "0-1", MOVES), &info()),
            Upsert::Added
        );
        assert_eq!(again.games()[1].id, LIVE_ID_BASE + 1);
        for cut in [0, 7, 30, bytes.len() - 1] {
            assert!(LiveDb::from_bytes(&bytes[..cut]).is_err());
        }
        let mut bad = bytes.clone();
        bad[60] ^= 1;
        assert!(LiveDb::from_bytes(&bad).is_err());
    }

    #[test]
    fn live_games_count_with_the_reference_games() {
        let dir = std::env::temp_dir().join(format!("talon_live_lookup_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let games: String = ["1-0", "1/2-1/2", "0-1"]
            .iter()
            .enumerate()
            .map(|(i, r)| {
                format!("[White \"Player {i}\"]\n[Black \"B\"]\n[Date \"2020.01.01\"]\n[Result \"{r}\"]\n\n1. e4 c5 2. Nf3 Nc6 {r}\n\n")
            })
            .collect();
        import_pgn_reader(games.as_bytes(), &dir, 40, 0, "test").unwrap();
        let reference = DbReader::open(&dir).unwrap();
        let mut db = LiveDb::default();
        db.upsert_pgn(&pgn("k1", "Gumularz, Szymon", 2607, "1-0", MOVES), &info());
        let fen = after(&["e4", "c5", "Nf3"]);
        let r = reference
            .lookup_with_continuation(&fen, None, &CategoryFilter::default(), 10, 0, Some(&db))
            .unwrap();
        // One win each way and a draw, plus a live win.
        let m = &r.moves[0];
        assert_eq!((m.san.as_str(), m.games, m.w, m.d, m.l), ("Nc6", 4, 50, 25, 25));
        assert_eq!((r.total_games, r.matched_games, r.games.len()), (4, 4, 4));
        assert_eq!(r.games[0].id, LIVE_ID_BASE);
        // A game without a result is listed, but does not count for its move.
        db.upsert_pgn(&pgn("k2", "Janik, Igor", 2607, "*", "1. e4 c5 2. Nf3 Nc6"), &info());
        let r = reference
            .lookup_with_continuation(&fen, None, &CategoryFilter::default(), 10, 0, Some(&db))
            .unwrap();
        assert_eq!((r.moves[0].games, r.matched_games, r.games.len()), (4, 5, 5));
        drop(reference);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn official_copy_replaces_the_live_one() {
        let dir = std::env::temp_dir().join(format!("talon_live_official_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let line = "1. e4 c5 2. Nf3 Nc6 3. Bb5 g6 4. O-O Bg7 5. Re1 e5 6. Bxc6 dxc6 7. d3 Qe7 8. a3 Nf6 9. b4 O-O 10. Nbd2 Nd7 11. bxc5";
        let official = format!(
            "[Event \"Cracovia\"]\n[Date \"2026.12.27\"]\n[White \"Gumularz,S\"]\n[Black \"Costache,A\"]\n[Result \"1-0\"]\n\n{line} Qxc5 1-0\n"
        );
        import_pgn_reader(official.as_bytes(), &dir, 40, 0, "TWIC").unwrap();
        let reference = DbReader::open(&dir).unwrap();
        let mut db = LiveDb::default();
        db.upsert_pgn(&pgn("k1", "Gumularz, Szymon", 2607, "1-0", line), &info());
        // Same opening moves, different player: a different game.
        db.upsert_pgn(&pgn("k2", "Janik, Igor", 2600, "1-0", line), &info());
        assert_eq!(db.hide_official(&reference), 1);
        // One that broke off is the same game as the complete one.
        db.upsert_pgn(&pgn("k3", "Gumularz, Szymon", 2607, "*", "1. e4 c5 2. Nf3 Nc6"), &info());
        assert_eq!(db.hide_official(&reference), 2);
        let q = LiveQuery { limit: 10, ..Default::default() };
        let left = db.search(&q).unwrap();
        assert_eq!((left.matched_games, left.games[0].game.white.as_str()), (1, "Janik, Igor"));
        drop(reference);
        let _ = fs::remove_dir_all(&dir);
    }
}
