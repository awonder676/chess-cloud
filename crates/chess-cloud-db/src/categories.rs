use crate::format::GameRecord;

/// Compact 1-byte bitmask stored per game for instant include/exclude filtering.
pub struct CategoryFlags;

impl CategoryFlags {
    pub const HUMAN: u8 = 1 << 0;
    pub const ENGINE: u8 = 1 << 1;
    pub const BLITZ: u8 = 1 << 2;
    pub const RAPID: u8 = 1 << 3;
    pub const ICCF: u8 = 1 << 4;
    pub const ONLINE: u8 = 1 << 5;
    pub const FICS: u8 = 1 << 6;
    // Query-only flag derived from existing records, including older indexes.
    pub const CLASSICAL: u8 = 1 << 7;

    pub fn from_name(name: &str) -> u8 {
        match name.trim().to_ascii_lowercase().as_str() {
            "human" => Self::HUMAN,
            "classical" => Self::CLASSICAL,
            "engine" | "computer" | "comp" => Self::ENGINE,
            "blitz" | "bullet" => Self::BLITZ,
            "rapid" => Self::RAPID,
            "iccf" | "corr" | "correspondence" => Self::ICCF,
            "online" | "int" => Self::ONLINE,
            "fics" | "freechess" => Self::FICS,
            _ => 0,
        }
    }

    pub fn parse_csv(csv: &str) -> u8 {
        let mut mask = 0u8;
        for part in csv.split(',') {
            mask |= Self::from_name(part);
        }
        mask
    }

    pub fn primary_label(flags: u8) -> &'static str {
        if (flags & Self::ENGINE) != 0 {
            "Engine"
        } else if (flags & Self::ICCF) != 0 {
            "ICCF"
        } else if (flags & Self::BLITZ) != 0 {
            "Blitz"
        } else if (flags & Self::RAPID) != 0 {
            "Rapid"
        } else if (flags & Self::ONLINE) != 0 {
            "Online"
        } else {
            "Classical"
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CategoryFilter {
    /// If non-zero, game must match at least one flag in `include`.
    pub include: u8,
    /// Game must match zero flags in `exclude`.
    pub exclude: u8,
    /// Minimum rating (checked against max(white_elo, black_elo)).
    pub min_elo: u16,
    /// Minimum year (0 = no lower bound).
    pub min_year: u16,
    /// Maximum year (0 = no upper bound).
    pub max_year: u16,
}

impl CategoryFilter {
    #[inline]
    pub fn matches(&self, rec: &GameRecord) -> bool {
        let mut flags = rec.flags;
        if flags == CategoryFlags::HUMAN {
            flags |= CategoryFlags::CLASSICAL;
        }
        if (flags & self.exclude) != 0 {
            return false;
        }
        if self.include != 0 && (flags & self.include) == 0 {
            return false;
        }
        if self.min_elo > 0 {
            let avg_elo = match (rec.white_elo, rec.black_elo) {
                (w, b) if w > 0 && b > 0 => ((w as u32 + b as u32) / 2) as u16,
                (w, 0) => w,
                (0, b) => b,
                _ => 0,
            };
            if avg_elo < self.min_elo {
                return false;
            }
        }
        if self.min_year > 0 && rec.year < self.min_year {
            return false;
        }
        if self.max_year > 0 && rec.year > self.max_year {
            return false;
        }
        true
    }
}

#[inline]
fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    if haystack.len() < needle_lower.len() {
        return false;
    }
    let hb = haystack.as_bytes();
    let nb = needle_lower.as_bytes();
    let limit = hb.len() - nb.len();
    for i in 0..=limit {
        let mut ok = true;
        for j in 0..nb.len() {
            if hb[i + j].to_ascii_lowercase() != nb[j] {
                ok = false;
                break;
            }
        }
        if ok {
            return true;
        }
    }
    false
}

fn contains_any_ci(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| contains_ci(haystack, n))
}

const ENGINE_PLAYER_MARKERS: &[&str] = &[
    "computer",
    "comp ",
    "stockfish",
    "lc0",
    "leela",
    "komodo",
    "dragon ",
    "torch ",
    "houdini",
    "rybka",
    "fritz ",
    "shredder",
    "ethereal",
    "berserk",
    "rubichess",
    "koivisto",
    "seer ",
    "caissa ",
    "viridithas",
    "obsidian ",
    "clover ",
    "alexandria ",
    "revenge ",
    "fat fritz",
    "deep blue",
    "alphazero",
    "hiarcs",
    "junior ",
    "crafty",
    "gull ",
    "critter ",
    "fire ",
    "andscacs",
    "booot",
    "texel",
    "rofchade",
    "arasan",
    "igel ",
    "velvet ",
    "stormphrax",
    "integral ",
    "plentychess",
    " (comp)",
    "(comp)",
];

/// These mean an engine even in a name written like a person's, "Surname, First name".
const SURE_ENGINES: &[&str] = &["computer", "comp ", "(comp)", "stockfish", "lc0", "alphazero", "deep blue"];

/// "Nigel Short" is not the engine Igel, and "Fritz, Roland" is not Fritz.
fn is_engine_name(name: &str) -> bool {
    // Only a program has a version: "PAKman, Rybka 2.0".
    let person = name.contains(',') && !name.contains(|c: char| c.is_ascii_digit());
    let markers = if person { SURE_ENGINES } else { ENGINE_PLAYER_MARKERS };
    let lower = name.to_ascii_lowercase();
    markers.iter().any(|m| {
        lower.match_indices(m).any(|(at, _)| at == 0 || !m.starts_with(char::is_alphanumeric) || !lower[..at].ends_with(char::is_alphanumeric))
    })
}

const ENGINE_EVENT_MARKERS: &[&str] = &[
    "tcec",
    "ccrl",
    "cegt",
    "spcc",
    "fgrl",
    "wccc",
    "icga",
    "ccc ",
    "ccc:",
    "computer",
    "computers",
    "man-machine",
    "engine",
    "comp ",
    "(comp)",
];

const ICCF_MARKERS: &[&str] = &[
    "iccf", "corr", "iecg", "lss ", "email", "e-mail", "corresp", "postal",
];

const BLITZ_MARKERS: &[&str] = &[
    "blitz",
    "bullet",
    "lightning",
    "titled tue",
    "3+0",
    "3-0",
    "3+1",
    "3+2",
    "5+0",
    "5+2",
    "5+3",
    "1+0",
    "1+1",
    "2+1",
    "speed chess",
    "speedchess",
    "hyperbullet",
    "ultrabullet",
    "titled arena",
    "late titled",
    "early titled",
];

const RAPID_MARKERS: &[&str] = &[
    "rapid",
    "15+10",
    "15+5",
    "10+0",
    "10+5",
    "10+2",
    "25+10",
    "airthings",
    "meltwater",
    "champions chess tour",
    "cct ",
];

/// Names of playing sites. Some of them also give their name to tournaments in a hall.
const ONLINE_SITES: &[&str] = &["chess.com", "lichess", "chess24"];

const ONLINE_MARKERS: &[&str] = &["playchess", "fics", "tornelo", "icc ", "internet"];

/// An event that is only held online, for games that do not say where they were played.
const ONLINE_EVENTS: &[&str] = &["titled tue", "3-0 thu"];

/// ChessBase writes INT for the country of online games. In other places "Int" is short for an
/// international tournament.
fn is_online(event: &str, site: &str) -> bool {
    let site = site.trim();
    let country = site.rsplit(' ').next().unwrap_or("");
    let nowhere = site.chars().all(|c| matches!(c, '?' | '-' | '.'));
    country.eq_ignore_ascii_case("int")
        || contains_any_ci(site, ONLINE_SITES)
        || contains_any_ci(site, ONLINE_MARKERS)
        || contains_any_ci(event, ONLINE_MARKERS)
        || (nowhere && (contains_any_ci(event, ONLINE_SITES) || contains_any_ci(event, ONLINE_EVENTS)))
}

const FICS_MARKERS: &[&str] = &["fics", "freechess"];

/// Correspondence events for players who do without an engine.
const NO_ENGINE: &[&str] = &["no engine", "no-engine", "without engine", "non-engine", "engine-free", "engine free"];

fn is_engine_event(text: &str) -> bool {
    contains_any_ci(text, ENGINE_EVENT_MARKERS) && !contains_any_ci(text, NO_ENGINE)
}

/// Classify a game into its 1-byte CategoryFlags bitmask from ChessBase/PGN headers.
pub fn classify_game(white: &str, black: &str, event: &str, site: &str, source: &str) -> u8 {
    let mut flags = 0u8;

    let is_fics = contains_any_ci(event, FICS_MARKERS)
        || contains_any_ci(site, FICS_MARKERS)
        || contains_any_ci(source, FICS_MARKERS);
    if is_fics {
        flags |= CategoryFlags::FICS | CategoryFlags::ONLINE;
    }

    let is_engine = is_engine_name(white)
        || is_engine_name(black)
        || is_engine_event(event)
        || is_engine_event(site)
        || is_engine_event(source);

    if is_engine {
        flags |= CategoryFlags::ENGINE;
    } else {
        flags |= CategoryFlags::HUMAN;
    }

    if !is_engine
        && (contains_any_ci(site, ICCF_MARKERS)
            || contains_any_ci(source, ICCF_MARKERS)
            || contains_any_ci(event, ICCF_MARKERS))
    {
        flags |= CategoryFlags::ICCF;
    }

    if contains_any_ci(event, BLITZ_MARKERS) || contains_any_ci(site, BLITZ_MARKERS) {
        flags |= CategoryFlags::BLITZ;
    } else if contains_any_ci(event, RAPID_MARKERS) || contains_any_ci(site, RAPID_MARKERS) {
        flags |= CategoryFlags::RAPID;
    }

    if is_online(event, site) {
        flags |= CategoryFlags::ONLINE;
    }

    flags
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn people_are_not_engines() {
        for name in ["Short, Nigel D", "Nigel Short", "Povah, Nigel E", "Rybka, Jan", "Koivisto, Jari", "Fritz, Roland", "Silva Junior, J", "Orasji Roger Junior", "Leelajai Krishna, N"] {
            assert!(!is_engine_name(name), "{name}");
        }
        for name in ["Igel 3.1", "PAKman, Rybka 2.0 Beta 2 mp", "Deep Fritz 10", "Comp Fritz 5", "Rybka 4", "Komodo 14", "Stockfish 17", "KomodoDragon (3.3)", "LCZero, Lc0", "Hiarcs X (Comp)"] {
            assert!(is_engine_name(name), "{name}");
        }
    }

    #[test]
    fn no_engine_events_are_between_people() {
        let flags = classify_game("A", "B", "No Engine Cup 3", "ICCF", "");
        assert_eq!(flags, CategoryFlags::HUMAN | CategoryFlags::ICCF);
    }

    #[test]
    fn online_only_where_it_was_played_online() {
        let online = |event, site| classify_game("A", "B", event, site, "") & CategoryFlags::ONLINE != 0;
        for (event, site) in [
            ("Titled Tue 22nd Dec 2026", "chess.com INT"),
            ("Online Nations Cup", "INT"),
            ("lichess.org Arena", "?"),
            ("Titled Tuesday intern op", ""),
            ("Dos Hermanas Internet Section", "Dos Hermanas ESP"),
        ] {
            assert!(online(event, site), "{event}, {site}");
        }
        for (event, site) in [
            ("Gausdal Int", "Gausdal NOR"),
            ("Maribor International", "Maribor"),
            ("Interzonal", "Gothenburg"),
            ("FIDE Chess.com Grand Swiss", "Douglas ENG"),
            ("Chess.com SpeedChess Final", "Paris FRA"),
        ] {
            assert!(!online(event, site), "{event}, {site}");
        }
    }

    #[test]
    fn classifies_iccf_blitz_engine_and_classical() {
        let iccf = classify_game(
            "Ordobàs Martínez, Vicenç",
            "Salzmann, Stefan",
            "6th MVM 0-2750 S 4 (BUL)",
            "ICCF",
            "Corr ICCF",
        );
        assert_ne!(iccf & CategoryFlags::ICCF, 0);
        assert_ne!(iccf & CategoryFlags::HUMAN, 0);
        assert_eq!(iccf & CategoryFlags::ENGINE, 0);

        let blitz = classify_game(
            "Roque Sola, Gisela",
            "Zong, Davis Jr",
            "Titled Tuesday intern op 09th Nov",
            "Chess.com INT",
            "ChessBase",
        );
        assert_ne!(blitz & CategoryFlags::BLITZ, 0);
        assert_ne!(blitz & CategoryFlags::ONLINE, 0);
        assert_ne!(blitz & CategoryFlags::HUMAN, 0);

        // The names TWIC and ChessBase use for the same weekly events.
        for event in ["Titled Tue 22nd Dec 2026", "chess.com SpeedChess 2026", "3-0 Thursday"] {
            let flags = classify_game("A", "B", event, "chess.com INT", "");
            assert_ne!(flags & CategoryFlags::BLITZ, 0, "{event}");
            assert_ne!(flags & CategoryFlags::ONLINE, 0, "{event}");
        }

        let engine = classify_game(
            "Stockfish 17",
            "Lc0 0.31 BT4",
            "TCEC Season 27 Superfinal",
            "TCEC",
            "",
        );
        assert_ne!(engine & CategoryFlags::ENGINE, 0);
        assert_eq!(engine & CategoryFlags::HUMAN, 0);

        let classical = classify_game(
            "Kempinski, Robert",
            "Fridman, Daniel",
            "Bundesliga 1516",
            "Germany",
            "ChessBase",
        );
        assert_eq!(classical, CategoryFlags::HUMAN);
        assert_eq!(CategoryFlags::primary_label(classical), "Classical");
        let filter = CategoryFilter {
            include: CategoryFlags::from_name("classical"),
            ..Default::default()
        };
        let mut game = GameRecord {
            flags: classical,
            ..Default::default()
        };
        assert!(filter.matches(&game));
        for extra in [
            CategoryFlags::BLITZ,
            CategoryFlags::RAPID,
            CategoryFlags::ICCF,
            CategoryFlags::ONLINE,
        ] {
            game.flags = classical | extra;
            assert!(!filter.matches(&game));
            assert!(CategoryFilter {
                include: CategoryFlags::HUMAN,
                ..Default::default()
            }
            .matches(&game));
        }
    }
}
