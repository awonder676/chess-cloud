use serde::{Deserialize, Serialize};

/// Engine evaluation score from the side-to-move's perspective (standard UCI convention).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Score {
    Cp(i32),
    Mate(i32),
}

impl Score {
    /// Format score cleanly for terminal/UI display (e.g. `+0.42`, `-1.15`, `M5`, `-M3`).
    pub fn format_display(self) -> String {
        match self {
            Score::Cp(cp) => {
                let pawns = cp as f64 / 100.0;
                if cp >= 0 {
                    format!("+{pawns:.2}")
                } else {
                    format!("{pawns:.2}")
                }
            }
            Score::Mate(m) => {
                if m > 0 {
                    format!("M{m}")
                } else {
                    format!("-M{}", m.abs())
                }
            }
        }
    }
}

/// Win / Draw / Loss probabilities in permille (0..=1000), as reported by UCI `wdl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wdl {
    pub win: u16,
    pub draw: u16,
    pub loss: u16,
}

/// Parsed UCI `info` line emitted by Stockfish or Lc0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineInfo {
    pub depth: Option<u32>,
    pub seldepth: Option<u32>,
    pub multipv: u32,
    pub score: Option<Score>,
    pub score_bound: Option<String>,
    pub wdl: Option<Wdl>,
    pub nodes: Option<u64>,
    pub nps: Option<u64>,
    pub hashfull: Option<u32>,
    pub time_ms: Option<u64>,
    pub pv: Vec<String>,
}

impl EngineInfo {
    /// Parse a single UCI `info ...` line. Returns `None` if the line is not an `info` line
    /// or contains no useful search data (e.g. `info string ...`).
    pub fn parse_uci_info(line: &str) -> Option<Self> {
        let mut tokens = line.split_whitespace();
        if tokens.next()? != "info" {
            return None;
        }

        let mut info = EngineInfo {
            depth: None,
            seldepth: None,
            multipv: 1,
            score: None,
            score_bound: None,
            wdl: None,
            nodes: None,
            nps: None,
            hashfull: None,
            time_ms: None,
            pv: Vec::new(),
        };

        while let Some(tok) = tokens.next() {
            match tok {
                "string" => return None,
                "depth" => info.depth = tokens.next().and_then(|v| v.parse().ok()),
                "seldepth" => info.seldepth = tokens.next().and_then(|v| v.parse().ok()),
                "multipv" => {
                    if let Some(v) = tokens.next().and_then(|v| v.parse().ok()) {
                        info.multipv = v;
                    }
                }
                "score" => {
                    if let Some(kind) = tokens.next() {
                        match kind {
                            "cp" => {
                                if let Some(v) = tokens.next().and_then(|v| v.parse().ok()) {
                                    info.score = Some(Score::Cp(v));
                                }
                            }
                            "mate" => {
                                if let Some(v) = tokens.next().and_then(|v| v.parse().ok()) {
                                    info.score = Some(Score::Mate(v));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "lowerbound" | "upperbound" => {
                    info.score_bound = Some(tok.to_string());
                }
                "wdl" => {
                    let w = tokens.next().and_then(|v| v.parse().ok());
                    let d = tokens.next().and_then(|v| v.parse().ok());
                    let l = tokens.next().and_then(|v| v.parse().ok());
                    if let (Some(win), Some(draw), Some(loss)) = (w, d, l) {
                        info.wdl = Some(Wdl { win, draw, loss });
                    }
                }
                "nodes" => info.nodes = tokens.next().and_then(|v| v.parse().ok()),
                "nps" => info.nps = tokens.next().and_then(|v| v.parse().ok()),
                "hashfull" => info.hashfull = tokens.next().and_then(|v| v.parse().ok()),
                "time" => info.time_ms = tokens.next().and_then(|v| v.parse().ok()),
                "pv" => {
                    info.pv = tokens.map(ToString::to_string).collect();
                    break;
                }
                _ => {}
            }
        }

        // Drop currmove-only / empty info lines that have neither a score nor a PV.
        if info.score.is_none() && info.pv.is_empty() {
            return None;
        }
        Some(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stockfish_info_line() {
        let line = "info depth 24 seldepth 35 multipv 1 score cp 34 wdl 210 730 60 nodes 1234567 nps 15000000 hashfull 120 time 82 pv e2e4 e7e5 g1f3";
        let parsed = EngineInfo::parse_uci_info(line).expect("should parse");
        assert_eq!(parsed.depth, Some(24));
        assert_eq!(parsed.seldepth, Some(35));
        assert_eq!(parsed.multipv, 1);
        assert_eq!(parsed.score, Some(Score::Cp(34)));
        assert_eq!(parsed.wdl, Some(Wdl { win: 210, draw: 730, loss: 60 }));
        assert_eq!(parsed.nodes, Some(1234567));
        assert_eq!(parsed.nps, Some(15000000));
        assert_eq!(parsed.pv, vec!["e2e4", "e7e5", "g1f3"]);
    }

    #[test]
    fn ignores_info_string() {
        assert!(EngineInfo::parse_uci_info("info string NNUE evaluation using nn-xxx.nnue").is_none());
    }
}
