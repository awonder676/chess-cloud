use chess_cloud_db::{
    format::{DirEntry, DIR_ENTRY_SIZE, POSTING_SIZE},
    import_pgn_file, CategoryFilter, CategoryFlags as F, DbReader,
};
use std::{collections::HashSet, fs, path::Path};

fn postings(root: &Path, shard: u8, cutoff: u32, old: bool) -> Vec<(u64, u32, u16)> {
    let base = root.join(format!("shards/shard_{shard:02x}"));
    let dir = fs::read(base.with_extension("dir")).unwrap();
    let post = fs::read(base.with_extension("post")).unwrap();
    let mut rows = Vec::new();
    let mut offset = 0;
    for bytes in dir.chunks_exact(DIR_ENTRY_SIZE) {
        let entry = DirEntry::from_bytes(bytes);
        assert_eq!(entry.postings_offset as usize, offset);
        for _ in 0..entry.count {
            let id = u32::from_le_bytes(post[offset..offset + 4].try_into().unwrap());
            if (id < cutoff) == old {
                rows.push((
                    entry.zobrist,
                    id,
                    u16::from_le_bytes(post[offset + 4..offset + 6].try_into().unwrap()),
                ));
            }
            offset += POSTING_SIZE;
        }
    }
    assert_eq!(offset, post.len());
    rows
}

// Run in release mode with VERIFY_BEFORE, VERIFY_AFTER and VERIFY_PGN set to absolute paths.
#[test]
#[ignore = "requires local indexes and the original PGN batch"]
fn verify_merge() {
    let [before, after, pgn] = ["VERIFY_BEFORE", "VERIFY_AFTER", "VERIFY_PGN"]
        .map(|k| std::path::PathBuf::from(std::env::var_os(k).unwrap()));
    let old = DbReader::open(&before).unwrap();
    let live = DbReader::open(&after).unwrap();
    let cutoff = old.total_games() as u32;
    for file in [
        "games.bin",
        "moves.bin",
        "strings.bin",
        "strings.idx",
        "dedup.bin",
    ] {
        use std::io::Read;
        let mut a = fs::File::open(before.join(file)).unwrap();
        let mut b = fs::File::open(after.join(file)).unwrap();
        let mut buf = vec![0; 1048576];
        let mut other = buf.clone();
        loop {
            let n = a.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            b.read_exact(&mut other[..n]).unwrap();
            assert!(buf[..n] == other[..n], "{file}");
        }
    }
    for i in 0..=255 {
        assert!(
            postings(&before, i, cutoff, true) == postings(&after, i, cutoff, true),
            "shard {i}"
        );
    }
    println!("All old files and postings matched");
    let tmp = std::env::temp_dir().join(format!("verify-merge-{}", std::process::id()));
    fs::create_dir(&tmp).unwrap();
    let stats = import_pgn_file(
        &pgn,
        &tmp,
        chess_cloud_db::DbMeta::load(&after).unwrap().max_ply,
        0,
        None,
    )
    .unwrap();
    assert_eq!(stats.parse_errors, 0);
    let fresh = DbReader::open(&tmp).unwrap();
    let keys = fs::read(after.join("dedup.bin")).unwrap();
    let incoming = fs::read(tmp.join("dedup.bin")).unwrap();
    let wanted: HashSet<_> = incoming.chunks_exact(8).collect();
    let mut seen = std::collections::HashMap::new();
    for (id, key) in keys.chunks_exact(8).enumerate() {
        if wanted.contains(key) {
            seen.entry(key).or_insert(id as u32);
        }
        if id >= cutoff as usize {
            assert!(wanted.contains(key));
        }
    }
    assert_eq!(seen.len(), wanted.len());
    let ids: Vec<_> = incoming.chunks_exact(8).map(|key| seen[key]).collect();
    let moves = fs::read(tmp.join("moves.bin")).unwrap();
    let mut live_moves = fs::File::open(after.join("moves.bin")).unwrap();
    use std::io::{Read, Seek, SeekFrom};
    let mut prefix = 0;
    let mut divergent = 0;
    for (i, &id) in ids.iter().enumerate() {
        let rec = fresh.get_record(i as u32).unwrap();
        let actual = live.get_record(id).unwrap();
        let mut bytes = vec![0; actual.moves_len as usize * 2];
        live_moves
            .seek(SeekFrom::Start(actual.moves_offset))
            .unwrap();
        live_moves.read_exact(&mut bytes).unwrap();
        let start = rec.moves_offset as usize;
        let line = &moves[start..start + rec.moves_len as usize * 2];
        if bytes != line {
            assert!(id < cutoff);
            if bytes.starts_with(line) || line.starts_with(&bytes) {
                prefix += 1;
            } else {
                divergent += 1;
            }
            println!("Review PGN game {} against id {id}", i + 1);
        }
        if id >= cutoff {
            assert_eq!(
                (
                    actual.flags,
                    actual.year,
                    actual.month,
                    actual.day,
                    actual.result
                ),
                (rec.flags, rec.year, rec.month, rec.day, rec.result)
            );
            assert_eq!(
                live.get_string(actual.white_id),
                fresh.get_string(rec.white_id)
            );
            assert_eq!(
                live.get_string(actual.black_id),
                fresh.get_string(rec.black_id)
            );
        }
    }
    for i in 0..=255 {
        let mut expected = postings(&tmp, i, 0, false);
        expected.retain_mut(|(_, id, _)| {
            *id = ids[*id as usize];
            *id >= cutoff
        });
        expected.sort_unstable();
        assert!(
            expected == postings(&after, i, cutoff, false),
            "new shard {i}"
        );
    }
    println!("Verified {} distinct incoming fingerprints", seen.len());
    for (name, fen) in [
        (
            "e5",
            "rnbqkbnr/pppp1ppp/8/4p3/4P3/8/PPPP1PPP/RNBQKBNR w KQkq - 0 2",
        ),
        (
            "c5",
            "rnbqkbnr/pp1ppppp/8/2p5/4P3/8/PPPP1PPP/RNBQKBNR w KQkq - 0 2",
        ),
    ] {
        for flag in [
            0,
            F::ONLINE,
            F::BLITZ,
            F::RAPID,
            F::HUMAN,
            F::CLASSICAL,
            F::ICCF,
            F::ENGINE,
        ] {
            let filter = CategoryFilter {
                include: flag,
                ..Default::default()
            };
            let count = |db: &DbReader| {
                db.lookup(fen, &filter, 0, usize::MAX)
                    .unwrap()
                    .matched_games
            };
            let a = count(&old);
            let b = count(&live);
            let c = count(&fresh);
            println!("{name} {flag}: {a} -> {b}, batch {c}");
            assert!(b >= a && b <= a + c);
            if flag == 0 {
                assert!(b > a);
            }
        }
    }
    for flag in [F::ONLINE, F::BLITZ, F::CLASSICAL] {
        let filter = CategoryFilter {
            include: flag,
            ..Default::default()
        };
        let page = live.browse_games(
            &filter,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("newest"),
            0,
            100,
        );
        let mut dates = Vec::new();
        for game in page.games {
            let rec = live.get_record(game.id).unwrap();
            assert!(filter.matches(&rec));
            dates.push((rec.year, rec.month, rec.day));
        }
        assert!(!dates.is_empty());
        assert!(dates.windows(2).all(|pair| pair[0] >= pair[1]));
    }
    println!("Prefix differences {prefix}, divergent {divergent}");
    drop(fresh);
    fs::remove_dir_all(tmp).unwrap();
    assert_eq!(
        prefix + divergent,
        0,
        "review skipped games with differing moves"
    );
}
