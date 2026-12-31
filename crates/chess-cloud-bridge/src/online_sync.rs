//! Recognising online games that are already saved, so syncing only adds new ones.

use std::collections::{HashMap, HashSet};

pub fn extract_pgn_tag(pgn: &str, tag: &str) -> Option<String> {
    let needle = format!("[{tag} \"");
    for line in pgn.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix(&needle) {
            if let Some(val) = rest.strip_suffix("\"]") {
                return Some(val.to_string());
            }
        }
        if !t.is_empty() && !t.starts_with('[') {
            break;
        }
    }
    None
}

pub fn split_simple_pgns(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut seen_moves = false;
    for line in raw.lines() {
        let t = line.trim();
        let is_hdr = t.starts_with('[') && t.ends_with(']');
        if is_hdr && seen_moves {
            let trimmed = cur.trim().to_string();
            if !trimmed.is_empty() {
                out.push(trimmed);
            }
            cur.clear();
            seen_moves = false;
        }
        if !is_hdr && !t.is_empty() {
            seen_moves = true;
        }
        cur.push_str(line);
        cur.push('\n');
    }
    let trimmed = cur.trim().to_string();
    if !trimmed.is_empty() {
        out.push(trimmed);
    }
    out
}

/// Site-independent game id taken from a game URL. Handles both URL styles of each site:
/// `chess.com/game/live/<number or uuid>`, `lichess.org/<id>[/black]`, `lichess.org/game/<id>`.
fn game_id_from_url(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let mut parts = rest.split('/').filter(|p| !p.is_empty());
    let host = parts.next()?.to_ascii_lowercase();
    let mut path: Vec<&str> = parts.collect();
    if host.ends_with("lichess.org") {
        if path.first() == Some(&"game") {
            path.remove(0);
        }
        // Lichess ids are case-sensitive; a 12-character id is the 8-character id plus a player key.
        return path.first().map(|id| format!("li:{}", id.get(..8).unwrap_or(id)));
    }
    if host.ends_with("chess.com") {
        return path.last().map(|id| format!("cc:{}", id.to_ascii_lowercase()));
    }
    Some(format!("url:{url}"))
}

fn game_ids(pgn: &str) -> Vec<String> {
    let mut ids: Vec<String> = ["Link", "GameURL", "Site"]
        .iter()
        .filter_map(|tag| extract_pgn_tag(pgn, tag))
        .filter_map(|v| game_id_from_url(&v))
        .collect();
    if let Some(id) = extract_pgn_tag(pgn, "GameId").filter(|id| id.len() == 8) {
        ids.push(format!("li:{id}"));
    }
    ids
}

/// First `limit` mainline moves, without comments, variations, NAGs or move numbers.
fn mainline_prefix(pgn: &str, limit: usize) -> Vec<String> {
    let mut clean = String::new();
    let (mut in_comment, mut depth) = (false, 0usize);
    let body = pgn
        .lines()
        .skip_while(|l| l.trim().is_empty() || l.trim_start().starts_with('['));
    for c in body.flat_map(|l| l.chars().chain(std::iter::once(' '))) {
        match c {
            '}' if in_comment => in_comment = false,
            _ if in_comment => {}
            '{' => in_comment = true,
            '(' => {
                depth += 1;
                clean.push(' ');
            }
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => clean.push(c),
            _ => {}
        }
    }
    clean
        .split_whitespace()
        .filter(|t| !t.starts_with('$') && !matches!(*t, "1-0" | "0-1" | "1/2-1/2" | "*"))
        .map(|t| {
            t.rsplit('.')
                .next()
                .unwrap_or(t)
                .trim_end_matches(['!', '?', '+', '#'])
        })
        .filter(|t| !t.is_empty())
        .take(limit)
        .map(str::to_string)
        .collect()
}

/// Players, date, result and ratings. All of these survive when Talon re-saves an annotated
/// game, although the link back to the website does not.
fn header_key(pgn: &str) -> String {
    ["White", "Black", "Date", "Result", "WhiteElo", "BlackElo"]
        .iter()
        .map(|tag| extract_pgn_tag(pgn, tag).unwrap_or_default().to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("|")
}

const COMPARE_PLIES: usize = 16;

/// The games a database already holds.
#[derive(Default)]
pub struct SavedGames {
    ids: HashSet<String>,
    /// Games saved without any website id, by header, with their opening moves.
    unlinked: HashMap<String, Vec<Vec<String>>>,
}

impl SavedGames {
    pub fn from_pgn(raw: &str) -> Self {
        let mut saved = Self::default();
        for pgn in split_simple_pgns(raw) {
            let ids = game_ids(&pgn);
            if ids.is_empty() {
                saved
                    .unlinked
                    .entry(header_key(&pgn))
                    .or_default()
                    .push(mainline_prefix(&pgn, COMPARE_PLIES));
            } else {
                saved.ids.extend(ids);
            }
        }
        saved
    }

    /// Records a downloaded game. Returns false when it was already saved.
    /// `api_url` is the address reported by the site, which can differ from the PGN's own link.
    pub fn insert_if_new(&mut self, pgn: &str, api_url: &str) -> bool {
        let mut ids = game_ids(pgn);
        ids.extend(game_id_from_url(api_url));
        let known = ids.iter().any(|id| self.ids.contains(id))
            || self
                .unlinked
                .get(&header_key(pgn))
                .is_some_and(|games| games.contains(&mainline_prefix(pgn, COMPARE_PLIES)));
        self.ids.extend(ids);
        !known
    }
}

/// A username as people paste it: with an @, spaces around it, or as a link to the profile.
pub fn clean_username(raw: &str) -> Result<String, String> {
    let name = raw.split(['?', '#']).next().unwrap_or(raw).trim().trim_end_matches('/');
    let name = name.rsplit('/').next().unwrap_or(name).trim_start_matches('@');
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        Ok(name.to_string())
    } else {
        Err(format!("'{}' is not a username.", raw.trim()))
    }
}

/// Start time of a downloaded game in seconds, used to file games oldest to newest.
pub fn utc_start_seconds(pgn: &str) -> Option<i64> {
    let date = extract_pgn_tag(pgn, "UTCDate")?;
    let time = extract_pgn_tag(pgn, "UTCTime")?;
    chrono::NaiveDateTime::parse_from_str(&format!("{date} {time}"), "%Y.%m.%d %H:%M:%S")
        .ok()
        .map(|t| t.and_utc().timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CC: &str = "[Event \"Live Chess\"]\n[Site \"Chess.com\"]\n[Date \"2026.12.22\"]\n[White \"Ann\"]\n[Black \"Bob\"]\n[Result \"1-0\"]\n[WhiteElo \"2000\"]\n[BlackElo \"1990\"]\n[Link \"https://www.chess.com/game/live/8bb60138-048c-11f2-a6ce-354c9f01000f\"]\n\n1. e4 {[%clk 0:03:00]} 1... c5 {[%clk 0:02:59]} 2. Nf3 {[%clk 0:02:58]} 1-0";
    const CC_URL: &str = "https://www.chess.com/game/live/191333938794";

    #[test]
    fn chesscom_game_is_recognised_although_api_url_and_pgn_link_differ() {
        let mut saved = SavedGames::from_pgn(CC);
        assert!(!saved.insert_if_new(CC, CC_URL));
        let numeric = CC.replace("8bb60138-048c-11f2-a6ce-354c9f01000f", "191333938794");
        assert!(!SavedGames::from_pgn(&numeric).insert_if_new(CC, CC_URL));
    }

    #[test]
    fn new_game_is_added_once() {
        let mut saved = SavedGames::from_pgn("");
        assert!(saved.insert_if_new(CC, CC_URL));
        assert!(!saved.insert_if_new(CC, CC_URL));
    }

    #[test]
    fn annotated_game_that_lost_its_link_is_recognised() {
        let annotated = "[Event \"Titled Tuesday\"]\n[Site \"Chess.com\"]\n[Date \"2026.12.22\"]\n[White \"Ann\"]\n[Black \"Bob\"]\n[Result \"1-0\"]\n[WhiteElo \"2000\"]\n[BlackElo \"1990\"]\n\n1. e4 $1 (1. d4 {solid (very)} d5) 1... c5 2. Nf3! 1-0";
        assert!(!SavedGames::from_pgn(annotated).insert_if_new(CC, CC_URL));
        // A rematch between the same players on the same day is a different game.
        let rematch = CC
            .replace("8bb60138", "9cc70249")
            .replace("1... c5", "1... e5");
        assert!(SavedGames::from_pgn(annotated).insert_if_new(&rematch, ""));
    }

    #[test]
    fn lichess_url_styles_match() {
        let pgn = |site: &str| format!("[Site \"{site}\"]\n[White \"A\"]\n\n1. e4 *");
        let mut saved = SavedGames::from_pgn(&pgn("https://lichess.org/L07dBpjM/black#12"));
        assert!(!saved.insert_if_new(&pgn("https://lichess.org/game/L07dBpjM"), ""));
        assert!(saved.insert_if_new(&pgn("https://lichess.org/game/l07dBpjM"), ""));
    }

    #[test]
    fn usernames_are_accepted_as_pasted() {
        for raw in [" Some_One-1 ", "@Some_One-1", "https://lichess.org/@/Some_One-1/", "https://www.chess.com/member/Some_One-1?ref=x"] {
            assert_eq!(clean_username(raw).as_deref(), Ok("Some_One-1"));
        }
        assert!(clean_username("two words").is_err() && clean_username("@").is_err());
    }

    #[test]
    fn start_time_is_read_from_utc_tags() {
        let pgn = "[UTCDate \"1970.01.02\"]\n[UTCTime \"00:00:05\"]\n\n*";
        assert_eq!(utc_start_seconds(pgn), Some(86_405));
    }
}
