//! Finds rare opening moves in recent games: where strong players left the lines in the user's
//! own files, or moves that hardly anyone plays in any opening.
use crate::categories::{CategoryFilter, CategoryFlags};
use crate::format::{GameRecord, RESULT_BLACK_WIN, RESULT_DRAW, RESULT_WHITE_WIN};
use crate::live::LiveDb;
use crate::reader::DbReader;
use gigachess::{Board, Move};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

/// Positions are indexed up to move 20.
const LAST_PLY: usize = 38;
const FIRST_PLY: usize = 5;
const FIRST_PLY_ANYWHERE: usize = 6;
/// How far past the end of the user's own lines a move may be.
const BEYOND: usize = 4;
const BEYOND_ELO: u16 = 2600;
const ANYWHERE_ELO: u16 = 2500;
/// A move that a top player repeats is their idea, even if it is less rare.
const REPEAT_ELO: u16 = 2650;
const MIN_OPPONENT: u16 = 2250;
const NOT_ELITE: u8 = CategoryFlags::ENGINE | CategoryFlags::BLITZ | CategoryFlags::ONLINE | CategoryFlags::FICS;

/// Every move in the user's own analysis, by the position it was played from.
#[derive(Default)]
pub struct Worked {
    /// Position, number of the game it is in, move. Sorted. A position where a line ends has the move 0.
    edges: Vec<(u64, u32, u16)>,
}

impl Worked {
    pub fn new(mut edges: Vec<(u64, u32, u16)>) -> Self {
        edges.par_sort_unstable();
        edges.dedup();
        Self { edges }
    }

    pub fn is_empty(&self) -> bool {
        self.edges.is_empty()
    }

    fn at(&self, z: u64) -> &[(u64, u32, u16)] {
        let start = self.edges.partition_point(|e| e.0 < z);
        let len = self.edges[start..].partition_point(|e| e.0 == z);
        &self.edges[start..start + len]
    }

    pub fn has(&self, z: u64) -> bool {
        !self.at(z).is_empty()
    }

    /// The games with this position.
    pub fn games(&self, z: u64) -> Vec<u32> {
        let mut games: Vec<u32> = self.at(z).iter().map(|e| e.1).collect();
        games.dedup();
        games
    }

    /// The moves in the files from this position, the most frequent first.
    pub fn moves(&self, z: u64) -> Vec<u16> {
        let mut counts: HashMap<u16, usize> = HashMap::new();
        for e in self.at(z).iter().filter(|e| e.2 != 0) {
            *counts.entry(e.2).or_default() += 1;
        }
        let mut moves: Vec<_> = counts.into_iter().collect();
        moves.sort_unstable_by_key(|&(m, n)| (std::cmp::Reverse(n), m));
        moves.into_iter().map(|m| m.0).collect()
    }
}

/// What to look for.
pub struct Rules {
    /// First and last day of the games, as yyyymmdd.
    pub from_day: u32,
    pub to_day: u32,
    pub min_elo: u16,
    /// At most this share of the elite games at the position, from 0 to 1.
    pub max_share: f64,
    /// Also moves a little past the end of the user's lines.
    pub beyond: bool,
    /// Also positions that are in none of the user's files.
    pub anywhere: bool,
    /// Followed players, by `player_key`.
    pub followed: HashSet<String>,
}

/// A rare move in a recent game.
#[derive(Debug, Clone)]
pub struct Found {
    pub white: String,
    pub black: String,
    pub event: String,
    pub site: String,
    pub rec: GameRecord,
    /// All moves of the game.
    pub words: Vec<u16>,
    /// The idea is the move with this number, from 0.
    pub ply: usize,
    /// Position before the idea.
    pub zobrist: u64,
    /// The last position of this game that is in the user's files, by move number. Empty when none is.
    pub base: Option<(usize, u64)>,
    pub elo: u16,
    pub followed: bool,
    /// How often the same player chose it in these games.
    pub times: usize,
    /// All games: at the position, and with the move.
    pub all_seen: usize,
    pub all_played: usize,
    /// Elite games: at the position, and with the move.
    pub seen: usize,
    pub played: usize,
    pub finished: usize,
    /// Points for the side that played it, and what the ratings predict.
    pub points: f64,
    pub expected: f64,
}

/// "Carlsen, Magnus" and "Carlsen,M" are the same player.
pub fn player_key(name: &str) -> String {
    let (last, first) = name.split_once(',').unwrap_or((name, ""));
    let initial: String = first.trim().chars().take(1).collect();
    format!("{}|{}", last.trim().to_lowercase(), initial.to_lowercase())
}

struct Recent {
    source: Source,
    rec: GameRecord,
    words: Vec<u16>,
    followed: [bool; 2],
}

#[derive(Clone, Copy)]
enum Source {
    Db(usize),
    Live(usize),
}

struct Spot {
    game: usize,
    ply: usize,
    z: u64,
    base: Option<(usize, u64)>,
}

fn words(raw: &[u8]) -> Vec<u16> {
    raw.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect()
}

fn day(rec: &GameRecord) -> u32 {
    rec.year as u32 * 10_000 + rec.month as u32 * 100 + rec.day as u32
}

/// The newest day with a game that is not after `today`. Looks only at the games added last.
pub fn newest_day(dbs: &[&DbReader], live: Option<&LiveDb>, today: u32) -> Option<u32> {
    let saved = dbs.iter().flat_map(|db| {
        let end = db.total_games() as u32;
        (end.saturating_sub(400_000)..end).filter_map(move |id| db.get_record(id)).map(|r| day(&r))
    });
    let live = live.into_iter().flat_map(|l| l.games()).map(|g| day(&g.rec));
    saved.chain(live).filter(|&d| d <= today && d % 100 > 0).max()
}

/// The best players of recent games: name, latest rating, games. Best rated first.
pub fn top_players(dbs: &[&DbReader], from_day: u32, to_day: u32) -> Vec<(String, u16, u32)> {
    let mut players: HashMap<String, (String, u32, u16, u32)> = HashMap::new();
    for db in dbs {
        for (id, day) in db.games_since(from_day) {
            let Some(rec) = db.get_record(id).filter(|r| day <= to_day && r.flags & NOT_ELITE == 0) else { continue };
            for (name, elo) in [(rec.white_id, rec.white_elo), (rec.black_id, rec.black_elo)] {
                // No player has ever had a higher rating than 2882.
                if !(2300..=2900).contains(&elo) {
                    continue;
                }
                let name = db.get_string(name);
                let p = players.entry(player_key(name)).or_insert_with(|| (name.to_string(), 0, 0, 0));
                p.3 += 1;
                if day >= p.1 {
                    (p.1, p.2) = (day, elo);
                }
                if name.len() > p.0.len() {
                    p.0 = name.to_string();
                }
            }
        }
    }
    // One or two games are more likely a wrong rating or name than an active player.
    let mut list: Vec<_> = players.into_values().filter(|p| p.3 >= 3).map(|p| (p.0, p.2, p.3)).collect();
    list.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)).then_with(|| a.0.cmp(&b.0)));
    list
}

/// Rare moves of recent games, not yet checked by an engine. Each move once, by its best player.
pub fn find(
    dbs: &[&DbReader],
    live: Option<&LiveDb>,
    worked: &Worked,
    rules: &Rules,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f32),
) -> Vec<Found> {
    let games = recent_games(dbs, live, rules);
    progress(0.1);

    let spots: Vec<Spot> = games
        .par_iter()
        .enumerate()
        .flat_map_iter(|(i, g)| spots_of(i, g, worked, rules))
        .collect();

    // The same move by several players, and by the same player several times.
    let mut same: HashMap<(u64, u16), Vec<&Spot>> = HashMap::new();
    for s in &spots {
        same.entry((s.z, games[s.game].words[s.ply])).or_default().push(s);
    }
    let same: Vec<_> = same.into_iter().collect();
    progress(0.2);

    let mut found = Vec::new();
    let step = same.len().div_ceil(20).max(1);
    for (n, part) in same.chunks(step).enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Vec::new();
        }
        found.par_extend(part.par_iter().filter_map(|((z, word), spots)| judge(dbs, live, &games, *z, *word, spots, rules)));
        progress(0.2 + 0.8 * ((n + 1) * step).min(same.len()) as f32 / same.len() as f32);
    }
    // Of two rare moves in one game the first is the idea.
    let mut first: HashMap<(u64, usize, u32, u32), usize> = HashMap::new();
    for f in &found {
        let at = first.entry((f.rec.moves_offset, f.words.len(), f.rec.white_id, f.rec.black_id)).or_insert(f.ply);
        *at = f.ply.min(*at);
    }
    found.retain(|f| first[&(f.rec.moves_offset, f.words.len(), f.rec.white_id, f.rec.black_id)] == f.ply);
    found
}

fn recent_games(dbs: &[&DbReader], live: Option<&LiveDb>, rules: &Rules) -> Vec<Recent> {
    let usable = |rec: &GameRecord| {
        (rules.from_day..=rules.to_day).contains(&day(rec))
            && rec.flags & (CategoryFlags::ENGINE | CategoryFlags::FICS) == 0
            && rec.white_elo.min(rec.black_elo) >= MIN_OPPONENT
            && rec.moves_len as usize > FIRST_PLY
    };
    let mut names: HashMap<(usize, u32), bool> = HashMap::new();
    let mut games = Vec::new();
    for (n, db) in dbs.iter().enumerate() {
        for (id, _) in db.games_since(rules.from_day) {
            let Some(rec) = db.get_record(id).filter(&usable) else { continue };
            let mut follows = |id: u32| {
                *names.entry((n, id)).or_insert_with(|| {
                    !rules.followed.is_empty() && rules.followed.contains(&player_key(db.get_string(id)))
                })
            };
            let followed = [follows(rec.white_id), follows(rec.black_id)];
            games.push(Recent { source: Source::Db(n), words: words(db.raw_moves(&rec)), rec, followed });
        }
    }
    for (n, g) in live.into_iter().flat_map(|l| l.games()).enumerate() {
        // The official games are in the database already.
        if !g.official && g.finished() && usable(&g.rec) {
            let followed = [&g.white, &g.black].map(|name| rules.followed.contains(&player_key(name)));
            games.push(Recent { source: Source::Live(n), words: words(&g.moves), rec: g.rec, followed });
        }
    }
    games
}

fn spots_of(game: usize, g: &Recent, worked: &Worked, rules: &Rules) -> Vec<Spot> {
    let strong = |ply: usize, elo: u16| {
        let white = ply % 2 == 0;
        let own = if white { g.rec.white_elo } else { g.rec.black_elo };
        own >= elo.max(rules.min_elo) || g.followed[usize::from(!white)]
    };
    let mut board = Board::startpos();
    let mut keys = Vec::with_capacity(LAST_PLY + 1);
    for (ply, word) in g.words.iter().enumerate().take(LAST_PLY + 1) {
        keys.push(board.zobrist());
        if ply == LAST_PLY || board.play(Move::from_word(*word)).is_err() {
            break;
        }
    }
    let mut spots = Vec::new();
    let mut base = None;
    let last = (0..keys.len()).rev().find(|&i| !worked.at(keys[i]).is_empty());
    if let Some(last) = last.filter(|&i| i >= FIRST_PLY) {
        base = Some((last, keys[last]));
        let known = worked.at(keys[last]).iter().any(|e| e.2 == g.words[last]);
        if !known && strong(last, 0) {
            spots.push(Spot { game, ply: last, z: keys[last], base });
        }
        if rules.beyond {
            for ply in last + 1..keys.len().min(last + 1 + BEYOND) {
                if strong(ply, BEYOND_ELO) {
                    spots.push(Spot { game, ply, z: keys[ply], base });
                }
            }
        }
    }
    if rules.anywhere {
        for ply in FIRST_PLY_ANYWHERE..keys.len() {
            if base.is_some_and(|b| ply <= b.0 + BEYOND) || !strong(ply, ANYWHERE_ELO) {
                continue;
            }
            spots.push(Spot { game, ply, z: keys[ply], base: None });
        }
    }
    spots
}

fn judge(
    dbs: &[&DbReader],
    live: Option<&LiveDb>,
    games: &[Recent],
    z: u64,
    word: u16,
    spots: &[&Spot],
    rules: &Rules,
) -> Option<Found> {
    let elo_of = |s: &Spot| if s.ply % 2 == 0 { games[s.game].rec.white_elo } else { games[s.game].rec.black_elo };
    let follows = |s: &Spot| games[s.game].followed[s.ply % 2];
    let name_of = |s: &Spot| {
        let g = &games[s.game];
        let id = if s.ply % 2 == 0 { g.rec.white_id } else { g.rec.black_id };
        match g.source {
            Source::Db(n) => player_key(dbs[n].get_string(id)),
            Source::Live(n) => live.map_or(String::new(), |l| {
                let g = &l.games()[n];
                player_key(if s.ply % 2 == 0 { &g.white } else { &g.black })
            }),
        }
    };
    let best = spots.iter().max_by_key(|s| (follows(s), elo_of(s), day(&games[s.game].rec)))?;
    let (elo, followed) = (elo_of(best), follows(best));
    let mine = best.base.is_some();
    let beyond = best.base.is_some_and(|b| b.0 < best.ply);
    let repeats = elo >= REPEAT_ELO && spots.len() > 1;

    // All games first: this needs only the index.
    let (all_seen, all_played) = dbs.iter().fold((0, 0), |sum, db| {
        let list = db.postings(z);
        (sum.0 + list.len(), sum.1 + (0..list.len()).filter(|&i| list.get(i).move_word == word).count())
    });
    if mine {
        let limit = if repeats { 0.2 } else { 0.06 };
        if all_played > 10 && all_played as f64 > limit * all_seen as f64 {
            return None;
        }
        if beyond && all_seen < 20 {
            return None;
        }
    } else if all_seen < 200 || all_played > few_of(rules.max_share / 5.0, all_seen) {
        return None;
    }

    let elite = CategoryFilter { exclude: NOT_ELITE, min_elo: 2400, ..Default::default() };
    let (mut seen, mut played, mut finished, mut points, mut expected) = (0, 0, 0, 0.0, 0.0);
    for db in dbs {
        let list = db.postings(z);
        for i in 0..list.len() {
            let p = list.get(i);
            let Some(rec) = db.get_record(p.game_id).filter(|r| elite.matches(r)) else { continue };
            seen += 1;
            if p.move_word != word {
                continue;
            }
            played += 1;
            let white = match rec.result {
                RESULT_WHITE_WIN => 1.0,
                RESULT_DRAW => 0.5,
                RESULT_BLACK_WIN => 0.0,
                _ => continue,
            };
            if rec.white_elo == 0 || rec.black_elo == 0 {
                continue;
            }
            finished += 1;
            let wins = 1.0 / (1.0 + 10f64.powf((rec.black_elo as f64 - rec.white_elo as f64) / 400.0));
            let as_white = best.ply % 2 == 0;
            points += if as_white { white } else { 1.0 - white };
            expected += if as_white { wins } else { 1.0 - wins };
        }
    }
    let times = {
        let name = name_of(best);
        spots.iter().filter(|s| name_of(s) == name).map(|s| s.game).collect::<HashSet<_>>().len()
    };
    let repeats = repeats && times > 1;
    let share = if repeats { 0.2f64.max(rules.max_share) } else { rules.max_share } * if followed { 2.0 } else { 1.0 };
    if mine {
        let rare = played <= few_of(share, seen) && played <= 300;
        let common = if repeats { 0.2 } else { 0.06 };
        if !(rare && all_played as f64 <= common * all_seen as f64 || all_played <= 10) {
            return None;
        }
        if seen < 20 && all_seen < 100 && !repeats {
            return None;
        }
    } else if seen < 100 || played > few_of(share / 5.0, seen).min(20) {
        return None;
    }
    // Tried often enough, and it does worse than it should.
    if finished >= 8 && (points - expected) / (finished as f64 + 4.0) < -0.05 {
        return None;
    }

    let g = &games[best.game];
    let (white, black, event, site) = match g.source {
        Source::Db(n) => {
            let text = |id| dbs[n].get_string(id).to_string();
            (text(g.rec.white_id), text(g.rec.black_id), text(g.rec.event_id), text(g.rec.site_id))
        }
        Source::Live(n) => {
            let g = &live?.games()[n];
            (g.white.to_string(), g.black.to_string(), g.event.to_string(), g.site.to_string())
        }
    };
    Some(Found {
        white,
        black,
        event,
        site,
        rec: g.rec,
        words: g.words.clone(),
        ply: best.ply,
        zobrist: z,
        base: best.base,
        elo,
        followed,
        times,
        all_seen,
        all_played,
        seen,
        played,
        finished,
        points,
        expected,
    })
}

/// A share of the games, but at least three of them.
fn few_of(share: f64, of: usize) -> usize {
    ((share * of as f64) as usize).max(3)
}
