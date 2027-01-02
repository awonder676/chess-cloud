//! Everything the dossier of one player is made from: the spellings of the name and every game.
//! The page works out the numbers itself, so changing its filters does not read anything again.
use crate::categories::CategoryFlags;
use crate::format::{GameRecord, RESULT_BLACK_WIN, RESULT_DRAW, RESULT_WHITE_WIN};
use crate::live::LiveDb;
use crate::reader::DbReader;
use gigachess::san::move_to_san;
use gigachess::{Board, Move};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

/// Moves sent for the opening tree, counting both sides.
const PLIES: usize = 16;
/// Spellings are one person if their ratings in the same or the next year are this close.
const CLOSE: f64 = 60.0;
/// Other people with the surname that are offered by hand.
const MOST_OTHERS: usize = 12;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Spelling {
    pub id: u32,
    pub name: String,
    pub games: u32,
    pub max_elo: u16,
    pub last_year: u16,
    /// Counted as the same person.
    pub same: bool,
    /// Why Talon is not sure, if it could be the same person.
    pub why: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct DossierGame {
    pub id: u32,
    pub white: bool,
    /// The other player.
    pub rival: String,
    pub elo: u16,
    pub rival_elo: u16,
    /// Half points: 2, 1 or 0.
    pub half: u8,
    pub year: u16,
    pub month: u8,
    pub day: u8,
    /// classical, rapid, blitz or corr
    pub speed: &'static str,
    pub online: bool,
    pub event: String,
    pub eco: String,
    /// Length in moves.
    pub length: u16,
    /// The opening, as SAN moves with spaces between.
    pub line: String,
}

/// Lower case letters and digits of a surname and of the first names.
pub fn split_name(name: &str) -> (String, String) {
    let plain = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    // Some sources write "Erigaisi Arjun" without the comma.
    let (last, first) = name.split_once(',').or_else(|| name.trim().split_once(' ')).unwrap_or((name, ""));
    (plain(last), plain(first))
}

/// One is the other cut short, as in "R" and "Rameshbabu".
fn shortened(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && (a.starts_with(b) || b.starts_with(a))
}

struct Person {
    spelling: Spelling,
    first: String,
    /// Average rating in each year.
    ratings: BTreeMap<u16, f64>,
    rivals: HashSet<u32>,
}

impl Person {
    fn new(db: &DbReader, id: u32, first: String) -> Option<Self> {
        let e = *db.players().get(id)?;
        let mut sums: BTreeMap<u16, (f64, f64)> = BTreeMap::new();
        let mut rivals = HashSet::new();
        for rec in db.players().games_of(id).into_iter().filter_map(|g| db.get_record(g)) {
            let (elo, rival) = if rec.white_id == id { (rec.white_elo, rec.black_id) } else { (rec.black_elo, rec.white_id) };
            rivals.insert(rival);
            if elo > 0 {
                let sum = sums.entry(rec.year).or_default();
                *sum = (sum.0 + elo as f64, sum.1 + 1.0);
            }
        }
        Some(Self {
            spelling: Spelling {
                id,
                name: db.get_string(id).to_string(),
                games: e.white + e.black,
                max_elo: e.max_elo,
                last_year: e.last_year,
                same: false,
                why: "",
            },
            first,
            ratings: sums.into_iter().map(|(y, s)| (y, s.0 / s.1)).collect(),
            rivals,
        })
    }

    fn close_to(&self, other: &Person) -> bool {
        self.ratings.iter().any(|(&y, a)| {
            other.ratings.range(y.saturating_sub(1)..=y + 1).any(|(_, b)| (a - b).abs() <= CLOSE)
        })
    }

    /// Nobody plays against themselves.
    fn met(&self, other: &Person) -> bool {
        self.rivals.contains(&other.spelling.id)
    }

    fn fits(&self, other: &Person) -> bool {
        shortened(&self.first, &other.first) && self.close_to(other) && !self.met(other)
    }
}

/// Spellings of `name`, those that are the same person first. Empty if nobody has that name.
pub fn spellings(db: &DbReader, name: &str) -> Vec<Spelling> {
    let (last, first) = split_name(name);
    if last.is_empty() {
        return Vec::new();
    }
    // The first letter keeps this quick: most names are not turned into lower case.
    let initial = last.chars().next().unwrap_or_default();
    let family: Vec<(u32, String)> = db
        .players()
        .list()
        .par_iter()
        .filter_map(|e| {
            let text = db.get_string(e.id);
            let start = text.chars().find(|c| c.is_alphanumeric())?.to_lowercase().next()?;
            if start != initial {
                return None;
            }
            let (l, f) = split_name(text);
            (l == last).then_some((e.id, f))
        })
        .collect();

    let mut firsts: HashSet<&str> = family.iter().map(|(_, f)| f.as_str()).filter(|f| *f == first || shortened(f, &first)).collect();
    // "Y" on the page of Wang Yue can also be Wang Yi.
    let short: Vec<&str> = firsts.iter().copied().filter(|f| f.len() < first.len()).collect();
    firsts.extend(family.iter().map(|(_, f)| f.as_str()).filter(|f| short.iter().any(|s| shortened(f, s))));
    let firsts: HashSet<String> = firsts.into_iter().map(String::from).collect();
    let (near, far): (Vec<_>, Vec<_>) = family.into_iter().partition(|(_, f)| firsts.contains(f));
    let people: Vec<Person> = near.into_iter().filter_map(|(id, f)| Person::new(db, id, f)).collect();
    if people.is_empty() {
        return Vec::new();
    }
    // The longest first name that can only mean one person stands for the player.
    let start = people.iter().filter(|p| p.first == first).max_by_key(|p| p.spelling.games);
    let longer: Vec<&Person> = match start {
        Some(start) => people.iter().filter(|p| p.first.len() > first.len() && p.first.starts_with(&first) && start.fits(p)).collect(),
        None => people.iter().filter(|p| shortened(&p.first, &first)).collect(),
    };
    let names_differ = longer.iter().any(|a| longer.iter().any(|b| !shortened(&a.first, &b.first)));
    let full = if names_differ { start } else { longer.iter().copied().max_by_key(|p| (p.first.len(), p.spelling.games)).or(start) };
    let Some(full) = full else {
        // Several people, and the name alone does not say which.
        return finish(people.into_iter().map(|p| Spelling { why: "Which one do you mean?", ..p.spelling }).collect());
    };

    let mut list: Vec<Spelling> = people
        .iter()
        .map(|p| {
            let clash = |a: &Person, b: &Person| people.iter().any(|o| !shortened(&o.first, &b.first) && a.fits(o));
            let others = || clash(p, full) || clash(full, p);
            let (same, why) = if p.first == full.first {
                (true, "")
            } else if p.met(full) {
                (false, "They played each other")
            } else if !shortened(&p.first, &full.first) {
                (false, "Different first name")
            } else if p.ratings.is_empty() || full.ratings.is_empty() {
                (false, "No ratings to compare")
            } else if !p.close_to(full) {
                (false, "Different ratings")
            } else if others() {
                (false, "Fits two people")
            } else {
                (true, "")
            };
            Spelling { same, why, ..p.spelling.clone() }
        })
        .collect();
    // The rest of the family can be added by hand.
    list.extend(far.into_iter().filter_map(|(id, _)| {
        let e = db.players().get(id)?;
        Some(Spelling {
            id,
            name: db.get_string(id).to_string(),
            games: e.white + e.black,
            max_elo: e.max_elo,
            last_year: e.last_year,
            same: false,
            why: "Different first name",
        })
    }));
    finish(list)
}

fn finish(mut list: Vec<Spelling>) -> Vec<Spelling> {
    list.sort_by_key(|s| (!s.same, s.why == "Different first name", std::cmp::Reverse(s.games)));
    let mut others = 0;
    list.retain(|s| {
        others += (!s.same) as usize;
        s.same || others <= MOST_OTHERS
    });
    list
}

/// The games of a player, each once, newest first.
pub struct Found {
    pub games: Vec<DossierGame>,
    /// Raw moves of each game, for a comparison with other lines.
    pub moves: Vec<Vec<u8>>,
}

fn line_of(moves: &[u8]) -> String {
    let mut board = Board::startpos();
    let mut line = String::with_capacity(64);
    for b in moves.chunks_exact(2).take(PLIES) {
        let mv = Move::from_word(u16::from_le_bytes([b[0], b[1]]));
        let Some(san) = move_to_san(&board, mv) else { break };
        if board.play(mv).is_err() {
            break;
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&san);
    }
    line
}

fn to_game(id: u32, rec: &GameRecord, white: bool, rival: &str, event: &str, moves: &[u8]) -> Option<DossierGame> {
    let skipped = CategoryFlags::FICS | CategoryFlags::ENGINE;
    let half = match rec.result {
        RESULT_WHITE_WIN => 2 * white as u8,
        RESULT_BLACK_WIN => 2 * !white as u8,
        RESULT_DRAW => 1,
        _ => return None,
    };
    if rec.flags & skipped != 0 {
        return None;
    }
    let speed = [(CategoryFlags::ICCF, "corr"), (CategoryFlags::BLITZ, "blitz"), (CategoryFlags::RAPID, "rapid")];
    let (elo, rival_elo) = if white { (rec.white_elo, rec.black_elo) } else { (rec.black_elo, rec.white_elo) };
    Some(DossierGame {
        id,
        white,
        rival: rival.to_string(),
        elo,
        rival_elo,
        half,
        year: rec.year,
        month: rec.month,
        day: rec.day,
        speed: speed.iter().find(|s| rec.flags & s.0 != 0).map_or("classical", |s| s.1),
        online: rec.flags & CategoryFlags::ONLINE != 0,
        event: event.to_string(),
        eco: rec.eco_string(),
        length: rec.moves_len.div_ceil(2),
        line: line_of(moves),
    })
}

/// Every finished game of the players with these ids. `live` adds games that the database does not have yet.
pub fn games_of(db: &DbReader, ids: &[u32], live: Option<&LiveDb>) -> Found {
    let mut numbers: Vec<u32> = ids.iter().flat_map(|&id| db.players().games_of(id)).collect();
    numbers.sort_unstable();
    numbers.dedup();
    let mut found: Vec<(DossierGame, Vec<u8>)> = numbers
        .par_iter()
        .filter_map(|&n| {
            let rec = db.get_record(n)?;
            let white = ids.contains(&rec.white_id);
            if white == ids.contains(&rec.black_id) {
                return None;
            }
            let moves = db.raw_moves(&rec);
            let rival = db.get_string(if white { rec.black_id } else { rec.white_id });
            Some((to_game(n, &rec, white, rival, db.get_string(rec.event_id), moves)?, moves.to_vec()))
        })
        .collect();
    if let Some(live) = live {
        let names: HashSet<(String, String)> = ids.iter().map(|&id| split_name(db.get_string(id))).collect();
        for g in live.games().iter().filter(|g| !g.official) {
            let white = names.contains(&split_name(&g.white));
            if white != names.contains(&split_name(&g.black)) {
                let rival = if white { &g.black } else { &g.white };
                found.extend(to_game(g.id, &g.rec, white, rival, &g.event, &g.moves).map(|game| (game, g.moves.to_vec())));
            }
        }
    }
    found.sort_by_key(|(g, _)| std::cmp::Reverse((g.year, g.month, g.day, g.id)));
    // Two sources can hold the same game under different spellings. Their dates can differ by a
    // day, but the same quick draw on another day is another game. One source can also have a few
    // more moves at the end.
    let mut seen = HashSet::new();
    found.retain(|(g, moves)| {
        let day = if moves.len() > 80 { (0, 0) } else { (g.month, g.day) };
        let rival = split_name(&g.rival).0;
        let long_start = (g.day > 0).then(|| moves.get(..120)).flatten();
        let other_end = long_start.is_some_and(|m| !seen.insert((g.year, (g.month, g.day), g.white, g.half, m.to_vec(), rival.clone())));
        seen.insert((g.year, day, g.white, g.half, moves.clone(), rival)) && !other_end
    });
    let (games, moves) = found.into_iter().unzip();
    Found { games, moves }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_only_when_one_is_the_other_cut_short() {
        assert_eq!(split_name("Keymer,Vincent"), split_name("Keymer, Vincent"));
        assert_eq!(split_name("Erigaisi Arjun"), split_name("Erigaisi, Arjun"));
        assert_eq!(split_name("O'Kelly de Galway, A."), ("okellydegalway".into(), "a".into()));
        let first = |n| split_name(n).1;
        assert!(shortened(&first("So, W"), &first("So, Wesley")));
        assert!(!shortened(&first("Keymer, Cecilia"), &first("Keymer, Vincent")));
        assert!(!shortened(&first("Keymer"), &first("Keymer, Vincent")));
    }
}
