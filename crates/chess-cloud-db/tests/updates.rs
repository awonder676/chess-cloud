//! Updates must give the same answers as a database built in one go, and must never damage
//! what is already there.

use chess_cloud_db::{
    clean_up, import_pgn_reader, import_pgn_reader_cancellable, merge_recent, retag_categories,
    CategoryFilter, DbMeta, DbReader,
};
use gigachess::Board;
use std::fs;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("talon_updates_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }
    fn copy(&self, name: &str) -> Self {
        fn copy(from: &Path, to: &Path) {
            fs::create_dir_all(to).unwrap();
            for f in fs::read_dir(from).unwrap().flatten() {
                let to = to.join(f.file_name());
                if f.path().is_dir() {
                    copy(&f.path(), &to);
                } else {
                    fs::copy(f.path(), to).unwrap();
                }
            }
        }
        let new = Self::new(name);
        copy(&self.0, &new.0);
        new
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Random but repeatable games, short enough that many positions are shared.
struct Games {
    seed: u64,
    fens: Vec<String>,
}
impl Games {
    fn random(&mut self, n: usize) -> usize {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        (self.seed % n as u64) as usize
    }
    fn pgn(&mut self, count: usize) -> String {
        let mut out = String::new();
        for _ in 0..count {
            let mut board = Board::startpos();
            let mut text = String::new();
            for ply in 0..4 + self.random(46) {
                if self.random(12) == 0 {
                    self.fens.push(board.to_fen());
                }
                let moves = board.legal_moves();
                if moves.is_empty() {
                    break;
                }
                // Few choices early on, so openings repeat.
                let mv = moves[self.random(moves.len().min(2 + ply))];
                text += &gigachess::san::move_to_san(&board, mv).unwrap().to_string();
                text.push(' ');
                board.play(mv).unwrap();
            }
            let result = ["1-0", "0-1", "1/2-1/2", "*"][self.random(4)];
            out += &format!(
                "[Event \"Open {}\"]\n[Site \"Town {}\"]\n[Date \"{}.03.04\"]\n[White \"Player {}\"]\n[Black \"Player {}\"]\n[Result \"{result}\"]\n[WhiteElo \"{}\"]\n\n{text}{result}\n\n",
                self.random(9), self.random(5), 1990 + self.random(36), self.random(60), self.random(60), 1500 + self.random(1300)
            );
        }
        out
    }
}

fn add(dir: &Path, pgn: &str) -> u64 {
    import_pgn_reader(pgn.as_bytes(), dir, 40, 0, "test").unwrap().games_added
}

/// Everything a user can see, as text.
fn answers(dir: &Path, fens: &[String]) -> Vec<String> {
    let db = DbReader::open(dir).unwrap();
    let filters = [
        CategoryFilter::default(),
        CategoryFilter { min_elo: 2200, min_year: 2005, ..Default::default() },
    ];
    let mut out = vec![db.total_games().to_string()];
    for fen in fens {
        for filter in &filters {
            for anchor in [None, fens.first().map(String::as_str)] {
                let mut r = db
                    .lookup_with_continuation(fen, anchor, filter, 12, 0, None)
                    .unwrap();
                r.elapsed_ms = 0.0;
                out.push(serde_json::to_string(&r).unwrap());
            }
        }
    }
    for id in 0..db.total_games() as u32 {
        out.push(db.game_pgn(id).unwrap());
    }
    out
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn updates_and_merges_match_one_build() {
    let mut g = Games { seed: 7, fens: vec![Board::startpos().to_fen()] };
    let parts: Vec<String> = [300, 40, 60, 1].iter().map(|&n| g.pgn(n)).collect();
    let fens: Vec<String> = g.fens.iter().step_by(4).cloned().collect();
    let (whole, split) = (Folder::new("whole"), Folder::new("split"));
    add(&whole.0, &parts.concat());
    let expected = answers(&whole.0, &fens);
    assert!(expected.iter().filter(|a| a.contains("\"san\"")).count() > 200);

    for (i, part) in parts.iter().enumerate() {
        add(&split.0, part);
        // Repeats, from any earlier part, are not added again.
        assert_eq!(add(&split.0, &parts[..=i].concat()), 0);
    }
    let meta = DbMeta::load(&split.0).unwrap().parts.unwrap();
    assert!(meta.recent.is_some() && meta.big_games < meta.games);
    assert!(answers(&split.0, &fens) == expected);

    assert!(merge_recent(&split.0, None).unwrap());
    assert!(answers(&split.0, &fens) == expected);
    assert!(!merge_recent(&split.0, None).unwrap());
    for f in files(&whole.0).iter().filter(|f| *f != "meta.json" && *f != "dedup.bin") {
        assert!(
            fs::read(whole.0.join(f)).unwrap() == fs::read(split.0.join(f)).unwrap(),
            "{f}"
        );
    }
    assert_eq!(files(&whole.0), files(&split.0));
    assert_eq!(retag_categories(&split.0).unwrap(), expected[0].parse::<u64>().unwrap());
    assert!(answers(&split.0, &fens) == expected);
}

/// Rewrites a database into the files that versions before the recent index made.
fn make_old_format(dir: &Path) {
    let shards = dir.join("shards");
    fs::create_dir_all(&shards).unwrap();
    let meta = DbMeta::load(dir).unwrap();
    let big = meta.parts.unwrap().big;
    let mut all = Vec::new();
    let sources = chess_cloud_db::index::read_index(dir, &big).unwrap();
    chess_cloud_db::index::merge(sources, |p| {
        all.push(p);
        Ok(())
    })
    .unwrap();
    let mut all = all.into_iter().peekable();
    for id in 0..256u64 {
        let (mut d, mut p) = (Vec::new(), Vec::new());
        while let Some(first) = all.next_if(|x| x.zobrist >> 56 == id) {
            let start = p.len() as u64;
            p.extend(&first.to_bytes()[8..]);
            while let Some(more) = all.next_if(|x| x.zobrist == first.zobrist) {
                p.extend(&more.to_bytes()[8..]);
            }
            d.extend(first.zobrist.to_le_bytes());
            d.extend(start.to_le_bytes());
            d.extend(((p.len() as u64 - start) as u32 / 6).to_le_bytes());
        }
        fs::write(shards.join(format!("shard_{id:02x}.dir")), d).unwrap();
        fs::write(shards.join(format!("shard_{id:02x}.post")), p).unwrap();
    }
    assert!(all.next().is_none());
    for ext in ["one", "dir", "post"] {
        fs::remove_file(dir.join(format!("{big}.{ext}"))).unwrap();
    }
    let mut json: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("meta.json")).unwrap()).unwrap();
    json.as_object_mut().unwrap().remove("parts").unwrap();
    json["version"] = 1.into();
    fs::remove_dir_all(dir.join("dedup.bin")).unwrap();
    fs::rename(dir.join("fingerprints.bin"), dir.join("dedup.bin")).unwrap();
    fs::write(dir.join("meta.json"), json.to_string()).unwrap();
}

#[test]
fn old_databases_work_unchanged_and_can_be_updated() {
    let mut g = Games { seed: 21, fens: vec![Board::startpos().to_fen()] };
    let (first, second) = (g.pgn(250), g.pgn(30));
    let fens: Vec<String> = g.fens.iter().step_by(5).cloned().collect();
    let (whole, old) = (Folder::new("old_whole"), Folder::new("old"));
    add(&old.0, &first);
    let before = answers(&old.0, &fens);
    make_old_format(&old.0);
    let names = files(&old.0);
    assert!(answers(&old.0, &fens) == before);
    clean_up(&old.0);
    assert_eq!(files(&old.0), names);
    let meta = fs::read_to_string(old.0.join("meta.json")).unwrap();
    let newer = old.copy("newer");
    fs::write(newer.0.join("meta.json"), meta.replace(r#""version":1"#, r#""version":3"#)).unwrap();
    assert!(DbReader::open(&newer.0).err().unwrap().to_string().contains("newer version"));

    add(&whole.0, &(first + &second));
    let expected = answers(&whole.0, &fens);
    let shard = fs::read(old.0.join("shards/shard_46.dir")).unwrap();
    add(&old.0, &second);
    assert!(answers(&old.0, &fens) == expected);
    assert!(fs::read(old.0.join("shards/shard_46.dir")).unwrap() == shard);

    // A missing part must not be merged away.
    let broken = old.copy("old_broken");
    fs::remove_file(broken.0.join("shards/shard_46.post")).unwrap();
    assert!(merge_recent(&broken.0, None).is_err());
    assert!(broken.0.join("shards/shard_47.post").exists());

    merge_recent(&old.0, None).unwrap();
    assert!(answers(&old.0, &fens) == expected);
    assert!(!old.0.join("shards").exists());
}

#[test]
fn old_versions_cannot_import_after_an_update() {
    let mut g = Games { seed: 40, fens: vec![Board::startpos().to_fen()] };
    let (first, second) = (g.pgn(60), g.pgn(20));
    let old = Folder::new("block");
    add(&old.0, &first);
    make_old_format(&old.0);

    let whole = old.copy("block_whole");
    // An update can happen while the database is open, and only that puts the block there.
    let open = DbReader::open(&whole.0).unwrap();
    clean_up(&whole.0);
    assert!(whole.0.join("dedup.bin").is_file());
    add(&whole.0, &second);
    drop(open);
    assert!(fs::File::open(whole.0.join("dedup.bin")).is_err());
    let expected = answers(&whole.0, &g.fens);

    // The computer stops at each step of putting it there.
    let renamed = old.copy("block_renamed");
    fs::rename(renamed.0.join("dedup.bin"), renamed.0.join("fingerprints.bin")).unwrap();
    let empty = renamed.copy("block_empty");
    fs::create_dir(empty.0.join("dedup.bin")).unwrap();
    for db in [&renamed, &empty] {
        let before = answers(&old.0, &g.fens);
        assert!(answers(&db.0, &g.fens) == before);
        assert_eq!(add(&db.0, &first), 0);
        add(&db.0, &second);
        assert!(db.0.join("dedup.bin/README.txt").is_file());
        assert!(answers(&db.0, &g.fens) == expected);
    }
}

/// Fails or cancels after some of the text.
struct Stops<'a> {
    text: &'a [u8],
    left: usize,
    cancel: Option<&'a AtomicBool>,
}
impl Read for Stops<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 {
            match self.cancel {
                Some(c) => c.store(true, Ordering::Relaxed),
                None => return Err(std::io::Error::other("disk removed")),
            }
        }
        let n = buf.len().min(self.text.len()).min(self.left.max(1));
        buf[..n].copy_from_slice(&self.text[..n]);
        self.text = &self.text[n..];
        self.left = self.left.saturating_sub(n);
        Ok(n)
    }
}

#[test]
fn stopped_updates_leave_nothing_behind() {
    let mut g = Games { seed: 99, fens: vec![Board::startpos().to_fen()] };
    let (first, second, third) = (g.pgn(120), g.pgn(30), g.pgn(30));
    let fens: Vec<String> = g.fens.iter().step_by(4).cloned().collect();
    let db = Folder::new("stopped");
    add(&db.0, &first);
    add(&db.0, &second);
    let before = answers(&db.0, &fens);
    let clean = db.copy("stopped_clean");
    add(&clean.0, &third);
    let after = answers(&clean.0, &fens);

    // The text ends early, or the user cancels.
    for left in [0, 1, third.len() / 2] {
        let cancel = AtomicBool::new(false);
        for cancel in [None, Some(&cancel)] {
            let reader = BufReader::new(Stops { text: third.as_bytes(), left, cancel });
            assert!(import_pgn_reader_cancellable(reader, &db.0, 40, 0, "x", cancel).is_err());
            assert!(answers(&db.0, &fens) == before);
        }
    }
    let stop = AtomicBool::new(true);
    assert!(merge_recent(&db.0, Some(&stop)).is_err());
    assert!(answers(&db.0, &fens) == before);

    // The computer stops after everything was written except the final step.
    for f in ["games.bin", "moves.bin", "strings.bin", "strings.idx", "fingerprints.bin"] {
        let mut file = fs::OpenOptions::new().append(true).open(db.0.join(f)).unwrap();
        file.write_all(&[0xab; 12_345]).unwrap();
    }
    for f in ["recent-180.one", "recent-180.dir", "big-180.post", "update-0.run", "meta.tmp"] {
        fs::write(db.0.join(f), b"half").unwrap();
    }
    fs::write(db.0.join("big-notes.txt"), b"not ours").unwrap();
    assert!(answers(&db.0, &fens) == before);
    clean_up(&db.0);
    for f in ["recent-180.one", "recent-180.dir", "big-180.post", "update-0.run"] {
        assert!(!db.0.join(f).exists(), "{f}");
    }
    assert!(db.0.join("big-notes.txt").exists());
    add(&db.0, &third);
    assert!(answers(&db.0, &fens) == after);
}

#[test]
fn open_databases_keep_working_during_updates() {
    let mut g = Games { seed: 5, fens: vec![Board::startpos().to_fen()] };
    let parts = [g.pgn(150), g.pgn(30), g.pgn(30)];
    let db = Folder::new("open");
    add(&db.0, &parts[0]);
    add(&db.0, &parts[1]);
    let open = DbReader::open(&db.0).unwrap();
    let ask = |db: &DbReader| -> Vec<String> {
        g.fens
            .iter()
            .map(|f| {
                let r = db.lookup(f, &CategoryFilter::default(), 5, 0).unwrap();
                serde_json::to_string(&(r.total_games, r.moves, r.games)).unwrap()
            })
            .collect()
    };
    let before = ask(&open);
    add(&db.0, &parts[2]);
    merge_recent(&db.0, None).unwrap();
    assert!(ask(&open) == before);
    // Still needed by the open one.
    assert!(files(&db.0).iter().any(|f| f.starts_with("recent-")));
    let new = DbReader::open(&db.0).unwrap();
    assert!(new.total_games() > open.total_games());
    let after = ask(&new);
    drop((open, new));
    clean_up(&db.0);
    assert!(!files(&db.0).iter().any(|f| f.starts_with("recent-")));
    assert_eq!(files(&db.0).iter().filter(|f| f.starts_with("big-")).count(), 3);
    assert!(ask(&DbReader::open(&db.0).unwrap()) == after);
}

#[test]
fn two_updates_do_not_mix() {
    let mut g = Games { seed: 3, fens: vec![] };
    let pgn = g.pgn(20);
    let db = Folder::new("two");
    add(&db.0, &pgn);
    let other = fs::OpenOptions::new().write(true).open(db.0.join("update.lock")).unwrap();
    other.lock().unwrap();
    let e = import_pgn_reader(g.pgn(5).as_bytes(), &db.0, 40, 0, "x").unwrap_err();
    assert!(e.to_string().contains("already being updated"), "{e}");
    assert!(merge_recent(&db.0, None).is_err());
    drop(other);
    assert_eq!(add(&db.0, &g.pgn(5)), 5);
}
