//! The dossier of one player. The page gets every game at once and works out the numbers itself.
//! What the games have to do with the user's own files comes separately, because it takes longer.
use crate::new_to_you::{allow, read_analysis, work, Answer, Home};
use crate::openings::{numbered, Openings};
use crate::routes::AppState;
use anyhow::{anyhow, Result};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use chess_cloud_db::dossier::{self, DossierGame, Spelling};
use chess_cloud_db::DbReader;
use gigachess::san::move_to_san;
use gigachess::{Board, Move};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

/// Games that are compared with the user's files: the newest ones, from the last years.
const MOST_RECENT: usize = 400;
const RECENT_YEARS: u16 = 2;
/// Nobody's files follow a game longer than this, in moves of both sides.
const LAST_PLY: usize = 60;
/// Leaving a file before this says nothing: everyone has 1.e4 e5 2.Nf3 somewhere.
const FIRST_PLY: usize = 5;
const MOST_SHOWN: usize = 40;

#[derive(Deserialize)]
pub struct Wanted {
    pub player: String,
    /// Spellings that the user chose, instead of those Talon finds the same.
    pub ids: Option<String>,
}

#[derive(Serialize)]
struct Dossier {
    spellings: Vec<Spelling>,
    games: Vec<DossierGame>,
    elapsed_ms: f64,
}

/// A move of the player that the user's files do not have.
#[derive(Serialize)]
struct NewMove {
    /// Played with White.
    white: bool,
    /// "7.Qc2"
    mv: String,
    /// The moves up to it.
    line: String,
    opening: String,
    /// What the files have here.
    yours: Vec<String>,
    /// Where the files have the position.
    home: Option<Home>,
    /// Games, newest first.
    games: Vec<u32>,
}

/// A file of the user with the openings that the player goes for.
#[derive(Serialize)]
struct FileToReview {
    path: String,
    games: usize,
    white: usize,
    /// The chapters with the most of these games.
    chapters: Vec<Chapter>,
}

#[derive(Serialize)]
struct Chapter {
    #[serde(flatten)]
    home: Home,
    games: usize,
    /// The move at which the games leave the file, on average.
    until: f64,
}

#[derive(Serialize)]
struct Compared {
    /// Games looked at, and those that reach one of the files.
    checked: usize,
    reached: usize,
    moves: Vec<NewMove>,
    files: Vec<FileToReview>,
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/dossier", get(get_dossier)).route("/api/dossier/files", get(get_files))
}

pub fn open(state: &AppState) -> Result<Arc<DbReader>> {
    state.current_db().ok_or_else(|| anyhow!("There is no reference database yet. Import one first, or get recent games with Sync."))
}

/// The player's spellings, with the user's choice marked if there is one.
pub fn who(db: &DbReader, wanted: &Wanted) -> (Vec<Spelling>, Vec<u32>) {
    let mut spellings = dossier::spellings(db, &wanted.player);
    if let Some(ids) = &wanted.ids {
        let ids: HashSet<u32> = ids.split(',').filter_map(|i| i.parse().ok()).collect();
        for s in &mut spellings {
            s.same = ids.contains(&s.id);
        }
    }
    let ids = spellings.iter().filter(|s| s.same).map(|s| s.id).collect();
    (spellings, ids)
}

async fn get_dossier(State(state): State<AppState>, headers: HeaderMap, Query(wanted): Query<Wanted>) -> Answer<Dossier> {
    allow(&state, &headers)?;
    let dossier = work(&state, move |state| {
        let start = Instant::now();
        let db = open(state)?;
        state.live.sync_with_reference(&db);
        let (spellings, ids) = who(&db, &wanted);
        let games = dossier::games_of(&db, &ids, Some(&*state.live.read())).games;
        Ok(Dossier { spellings, games, elapsed_ms: start.elapsed().as_secs_f64() * 1000.0 })
    });
    Ok(Json(dossier.await?))
}

async fn get_files(State(state): State<AppState>, headers: HeaderMap, Query(wanted): Query<Wanted>) -> Answer<Compared> {
    allow(&state, &headers)?;
    Ok(Json(work(&state, move |state| compare(state, &wanted)).await?))
}

fn compare(state: &AppState, wanted: &Wanted) -> Result<Compared> {
    let db = open(state)?;
    let (_, ids) = who(&db, wanted);
    let found = dossier::games_of(&db, &ids, Some(&*state.live.read()));
    let newest = found.games.first().map_or(0, |g| g.year);
    let recent: Vec<_> = found
        .games
        .iter()
        .zip(&found.moves)
        .filter(|(g, _)| g.year + RECENT_YEARS >= newest && g.speed != "corr")
        .take(MOST_RECENT)
        .collect();
    let (worked, homes) = read_analysis(state);
    let openings = Openings::load();

    let mut moves: HashMap<(u64, u16), NewMove> = HashMap::new();
    // For each chapter: its games, and the sum of the moves at which they leave it.
    let mut chapters: HashMap<u32, (usize, usize)> = HashMap::new();
    let mut files: HashMap<&str, (usize, usize)> = HashMap::new();
    let mut reached = 0;
    for (game, raw) in &recent {
        let words: Vec<u16> = raw.chunks_exact(2).take(LAST_PLY).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        let mut board = Board::startpos();
        let mut last = None;
        let mut sans = Vec::new();
        for (ply, &word) in words.iter().enumerate() {
            let mv = Move::from_word(word);
            if ply >= FIRST_PLY && worked.has(board.zobrist()) {
                last = Some((ply, board, word));
            }
            let Some(san) = move_to_san(&board, mv) else { break };
            sans.push(san.to_string());
            if board.play(mv).is_err() {
                break;
            }
        }
        let Some((ply, board, word)) = last else { continue };
        reached += 1;
        let here = worked.games(board.zobrist());
        let mut paths = HashSet::new();
        for &n in &here {
            let chapter = chapters.entry(n).or_default();
            *chapter = (chapter.0 + 1, chapter.1 + ply / 2 + 1);
            if let Some(home) = homes.get(n as usize) {
                paths.insert(home.path.as_str());
            }
        }
        for path in paths {
            let file = files.entry(path).or_default();
            *file = (file.0 + 1, file.1 + game.white as usize);
        }
        // The other side may have left the files, and then it is not this player's idea.
        if (ply % 2 == 0) != game.white || ply >= sans.len() {
            continue;
        }
        let new = moves.entry((board.zobrist(), word)).or_insert_with(|| {
            let san = |w: u16| move_to_san(&board, Move::from_word(w)).map(|s| s.to_string());
            NewMove {
                white: game.white,
                mv: numbered(ply, &sans[ply]),
                line: sans[..ply].join(" "),
                opening: openings.name(&words, ply).short,
                yours: worked.moves(board.zobrist()).into_iter().take(3).filter_map(san).collect(),
                home: here.iter().find_map(|&n| homes.get(n as usize).cloned()),
                games: Vec::new(),
            }
        });
        new.games.push(game.id);
    }

    let mut files: Vec<FileToReview> = files
        .into_iter()
        .map(|(path, (games, white))| {
            let mut inside: Vec<Chapter> = chapters
                .iter()
                .filter_map(|(&n, &(games, sum))| {
                    let home = homes.get(n as usize).filter(|h| h.path == path)?.clone();
                    Some(Chapter { home, games, until: sum as f64 / games as f64 })
                })
                .collect();
            inside.sort_by(|a, b| b.games.cmp(&a.games).then(b.until.total_cmp(&a.until)).then(a.home.index.cmp(&b.home.index)));
            inside.truncate(5);
            FileToReview { path: path.to_string(), games, white, chapters: inside }
        })
        .collect();
    files.sort_by(|a, b| b.games.cmp(&a.games).then_with(|| a.path.cmp(&b.path)));
    files.truncate(MOST_SHOWN);

    // What they repeat comes first, then the newest.
    let order: HashMap<u32, usize> = recent.iter().enumerate().map(|(i, (g, _))| (g.id, i)).collect();
    let mut moves: Vec<NewMove> = moves.into_values().collect();
    moves.sort_by_key(|m| (std::cmp::Reverse(m.games.len()), order[&m.games[0]]));
    moves.truncate(MOST_SHOWN);
    Ok(Compared { checked: recent.len(), reached, moves, files })
}
