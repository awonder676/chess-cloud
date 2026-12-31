//! Short opening names, the way players say them: "Exchange French", "4.a3 Nimzo", "KID".
use gigachess::san::{move_to_san, san_to_move};
use gigachess::{Board, Move};
use std::collections::HashMap;

const LIST: &str = include_str!("openings.tsv");

struct Entry {
    eco: &'static str,
    full: &'static str,
    short: &'static str,
}

/// Read only for a search, and dropped after it.
pub struct Openings(HashMap<u64, Entry>);

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Name {
    pub short: String,
    pub full: String,
    pub eco: String,
}

/// "6.Qd3" or "6...Qd7".
pub fn numbered(ply: usize, san: &str) -> String {
    format!("{}{}{san}", ply / 2 + 1, if ply % 2 == 0 { "." } else { "..." })
}

impl Openings {
    pub fn load() -> Self {
        let mut map = HashMap::new();
        for line in LIST.lines().filter(|l| !l.starts_with('#')) {
            let mut fields = line.split('\t');
            let (Some(eco), Some(full), Some(short), Some(moves)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let mut board = Board::startpos();
            let complete = moves.split(' ').all(|san| {
                san_to_move(&board, san).is_some_and(|mv| board.play(mv).is_ok())
            });
            if complete {
                map.insert(board.zobrist(), Entry { eco, full, short });
            }
        }
        Self(map)
    }

    /// The opening of a game, looking no further than the move with number `ply`.
    pub fn name(&self, words: &[u16], ply: usize) -> Name {
        let mut board = Board::startpos();
        let mut name = Name::default();
        for (i, word) in words.iter().enumerate().take(ply + 1) {
            let mv = Move::from_word(*word);
            if let Some(entry) = self.0.get(&board.zobrist()) {
                if !entry.full.is_empty() {
                    name.full = entry.full.to_string();
                    name.eco = entry.eco.to_string();
                }
                match entry.short.strip_suffix('+') {
                    None if entry.short.is_empty() => {}
                    None => name.short = entry.short.to_string(),
                    Some(broad) if i < ply => {
                        let san = move_to_san(&board, mv).map(|s| s.to_string()).unwrap_or_default();
                        name.short = format!("{} {broad}", numbered(i, &san));
                    }
                    // The idea is the next move, and it is shown anyway.
                    Some(broad) if !name.short.contains(broad) => name.short = broad.to_string(),
                    Some(_) => {}
                }
            }
            if board.play(mv).is_err() {
                break;
            }
        }
        // "1.d4" says nothing about a position five moves later.
        if name.short.is_empty() || (ply > 4 && !name.short.contains(' ') && name.short.starts_with(|c: char| c.is_ascii_digit())) {
            name.short = name.full.split([':', ',']).next().unwrap_or("").replace(" Defense", "");
        }
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(moves: &str) -> String {
        let mut board = Board::startpos();
        let mut words = Vec::new();
        for san in moves.split(' ') {
            let mv = san_to_move(&board, san).unwrap();
            words.push(mv.word());
            board.play(mv).unwrap();
        }
        Openings::load().name(&words, words.len() - 1).short
    }

    #[test]
    fn openings_have_the_names_players_use() {
        for (moves, expected) in [
            ("d4 Nf6 c4 e6 Nc3 Bb4 a3 Bxc3+", "4.a3 Nimzo"),
            ("d4 Nf6 c4 e6 Nc3 Bb4 f3 d5", "4.f3 Nimzo"),
            ("c4 e5 Nc3 Nf6 Nf3 Nc6 e4 Bb4", "4.e4 English"),
            ("e4 e6 d4 d5 exd5 exd5 Bd3 c5", "Exchange French"),
            ("e4 c5 Nf3 d6 d4 cxd4 Nxd4 Nf6 Nc3 a6 Bg5 e6", "6.Bg5 Najdorf"),
            ("e4 g6 d4 Bg7 c4 b6", "Modern"),
            ("d4 Nf6 Nf3 d6 Nc3 h6", "Indian"),
        ] {
            assert!(name(moves).ends_with(expected), "{moves}: {}", name(moves));
        }
    }
}
