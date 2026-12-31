//! Counting the moves played from one position, for every source of games.

use crate::format::{GameRecord, RESULT_BLACK_WIN, RESULT_DRAW, RESULT_WHITE_WIN};
use crate::reader::LookupMove;
use gigachess::san::move_to_san;
use gigachess::{Board, Move};
use std::collections::HashMap;

/// Average rating, or the only known one. Zero when neither is known.
pub fn average_elo(rec: &GameRecord) -> u32 {
    match (rec.white_elo as u32, rec.black_elo as u32) {
        (w, 0) => w,
        (0, b) => b,
        (w, b) => (w + b) / 2,
    }
}

/// Recent strong games first, while the best classics still surface.
pub fn relevance(rec: &GameRecord) -> u32 {
    average_elo(rec).min(3150) + (rec.year.saturating_sub(1990) as u32).min(60) * 35
}

#[derive(Default)]
struct MoveCount {
    games: u64,
    white: u64,
    draws: u64,
    black: u64,
    elo_sum: u64,
    elo_games: u64,
    last_year: u16,
}

#[derive(Default)]
pub struct MoveTally {
    moves: HashMap<u16, MoveCount>,
    /// Games that reached the position, including those that ended there.
    pub games: u64,
}

impl MoveTally {
    pub fn add(&mut self, next_move: Option<u16>, rec: &GameRecord) {
        self.games += 1;
        let Some(word) = next_move else { return };
        let m = self.moves.entry(word).or_default();
        m.games += 1;
        match rec.result {
            RESULT_WHITE_WIN => m.white += 1,
            RESULT_DRAW => m.draws += 1,
            RESULT_BLACK_WIN => m.black += 1,
            _ => {}
        }
        let elo = average_elo(rec) as u64;
        if elo > 0 {
            m.elo_sum += elo;
            m.elo_games += 1;
        }
        m.last_year = m.last_year.max(rec.year);
    }

    /// Turns a count of every n-th game into an estimate for all of them.
    pub fn scale(&mut self, n: u64) {
        self.games *= n;
        for m in self.moves.values_mut() {
            for field in [
                &mut m.games,
                &mut m.white,
                &mut m.draws,
                &mut m.black,
                &mut m.elo_sum,
                &mut m.elo_games,
            ] {
                *field *= n;
            }
        }
    }

    /// Most played first.
    pub fn into_moves(self, board: &Board, with_year: bool) -> Vec<LookupMove> {
        let mut moves: Vec<LookupMove> = self
            .moves
            .into_iter()
            .map(|(word, m)| {
                let mv = Move::from_word(word);
                let uci = mv.to_uci_string();
                let decided = m.white + m.draws + m.black;
                let (w, d, l) = if decided > 0 {
                    let w = (m.white * 100 / decided) as u8;
                    let d = (m.draws * 100 / decided) as u8;
                    (w, d, 100 - w - d)
                } else {
                    (33, 34, 33)
                };
                LookupMove {
                    san: move_to_san(board, mv)
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| uci.clone()),
                    uci,
                    games: m.games,
                    w,
                    d,
                    l,
                    elo: m.elo_sum.checked_div(m.elo_games).unwrap_or(0) as u16,
                    last_year: if with_year { m.last_year } else { 0 },
                }
            })
            .collect();
        moves.sort_unstable_by(|a, b| b.games.cmp(&a.games).then_with(|| a.uci.cmp(&b.uci)));
        moves
    }
}

/// The best `limit` games by relevance.
pub struct TopGames {
    limit: usize,
    games: Vec<(u32, u32)>,
}

impl TopGames {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            games: Vec::with_capacity(limit + 1),
        }
    }

    pub fn add(&mut self, id: u32, rec: &GameRecord) {
        if self.limit == 0 {
            return;
        }
        let score = relevance(rec);
        if self.games.len() == self.limit && score <= self.games[self.limit - 1].0 {
            return;
        }
        // A game can reach the same position twice.
        if self.games.iter().any(|&(_, seen)| seen == id) {
            return;
        }
        let at = self.games.partition_point(|&(s, _)| s >= score);
        self.games.insert(at, (score, id));
        self.games.truncate(self.limit);
    }

    pub fn into_ids(self) -> impl Iterator<Item = u32> {
        self.games.into_iter().map(|(_, id)| id)
    }
}
