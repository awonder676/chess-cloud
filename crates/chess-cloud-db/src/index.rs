//! Position index: which games reached a position, and the move played there.
//!
//! A database has a big index that rarely changes and, after updates, a small recent one for
//! the games added since. Everything that needs postings asks `Postings`, which joins the two,
//! so no other code has to know how many parts there are.
//!
//! On disk an index is either the 256 `shards/` written by a ChessBase import, or three sorted
//! files. Nine positions in ten occur once, and those skip the directory:
//! - `name.one`: positions seen once, as 14-byte `RawPosting`s
//! - `name.dir`: `DirEntry` for every other position
//! - `name.post`: the 6-byte postings the directory points at

use crate::format::{
    shard_for_hash, DirEntry, Posting, RawPosting, DIR_ENTRY_SIZE, NUM_SHARDS, POSTING_SIZE,
    RAW_POSTING_SIZE,
};
use anyhow::{ensure, Context, Result};
use memmap2::Mmap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Name of the index a ChessBase import writes.
pub const SHARDS: &str = "shards";
pub const EXTENSIONS: [&str; 3] = ["one", "dir", "post"];

fn map(path: &Path) -> Result<Mmap> {
    let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    // Safety: index files are never changed once the database refers to them.
    unsafe { Mmap::map(&file).with_context(|| format!("failed to map {}", path.display())) }
}

fn index_file(dir: &Path, name: &str, ext: &str) -> PathBuf {
    dir.join(format!("{name}.{ext}"))
}

struct Shard {
    dir: Mmap,
    post: Mmap,
}

pub struct PositionIndex(Files);

enum Files {
    /// Opened one by one, when first needed.
    Shards(PathBuf, Vec<OnceLock<Option<Shard>>>),
    Sorted { one: Mmap, dir: Mmap, post: Mmap },
}

/// First entry whose leading hash is not below `target`.
fn lower_bound(bytes: &[u8], size: usize, target: u64) -> usize {
    let (mut lo, mut hi) = (0, bytes.len() / size);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let z = u64::from_le_bytes(bytes[mid * size..mid * size + 8].try_into().unwrap());
        if z < target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

fn find_in_dir<'a>(dir: &[u8], post: &'a [u8], target: u64) -> Option<&'a [u8]> {
    let i = lower_bound(dir, DIR_ENTRY_SIZE, target);
    let entry = DirEntry::from_bytes(dir.get(i * DIR_ENTRY_SIZE..(i + 1) * DIR_ENTRY_SIZE)?);
    if entry.zobrist != target {
        return None;
    }
    let start = entry.postings_offset as usize;
    post.get(start..start + entry.count as usize * POSTING_SIZE)
}

impl PositionIndex {
    pub fn open(dir: &Path, name: &str) -> Result<Self> {
        if name == SHARDS {
            let shards = (0..NUM_SHARDS).map(|_| OnceLock::new()).collect();
            return Ok(Self(Files::Shards(dir.join(SHARDS), shards)));
        }
        let [one, dir, post] = EXTENSIONS.map(|ext| map(&index_file(dir, name, ext)));
        Ok(Self(Files::Sorted {
            one: one?,
            dir: dir?,
            post: post?,
        }))
    }

    fn shard<'a>(dir: &Path, shards: &'a [OnceLock<Option<Shard>>], id: usize) -> Option<&'a Shard> {
        shards[id]
            .get_or_init(|| {
                let base = dir.join(format!("shard_{id:02x}"));
                let dir = map(&base.with_extension("dir")).ok()?;
                let post = map(&base.with_extension("post")).ok()?;
                Some(Shard { dir, post })
            })
            .as_ref()
    }

    /// The 6-byte postings of a position, ordered by game.
    pub fn find(&self, zobrist: u64) -> &[u8] {
        match &self.0 {
            Files::Shards(dir, shards) => Self::shard(dir, shards, shard_for_hash(zobrist))
                .and_then(|s| find_in_dir(&s.dir, &s.post, zobrist)),
            Files::Sorted { one, dir, post } => find_in_dir(dir, post, zobrist).or_else(|| {
                let i = lower_bound(one, RAW_POSTING_SIZE, zobrist) * RAW_POSTING_SIZE;
                let entry = one.get(i..i + RAW_POSTING_SIZE)?;
                // A raw posting is the hash followed by the posting itself.
                (entry[..8] == zobrist.to_le_bytes()).then(|| &entry[8..])
            }),
        }
        .unwrap_or(&[])
    }
}

/// One sorted source of postings, read from start to end.
pub type Source<'a> = Box<dyn Iterator<Item = Result<RawPosting>> + 'a>;

/// Reads a file of fixed-size records front to back. Unlike a mapped file, this never holds
/// more than its buffer in memory, however large the file is.
struct Records<const N: usize> {
    file: BufReader<File>,
    left: u64,
}

impl<const N: usize> Records<N> {
    fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
        let len = file.metadata()?.len();
        ensure!(len % N as u64 == 0, "{} is damaged", path.display());
        Ok(Self {
            file: BufReader::with_capacity(1 << 20, file),
            left: len / N as u64,
        })
    }
}

impl<const N: usize> Iterator for Records<N> {
    type Item = Result<[u8; N]>;
    fn next(&mut self) -> Option<Self::Item> {
        self.left = self.left.checked_sub(1)?;
        let mut record = [0; N];
        Some(self.file.read_exact(&mut record).map(|()| record).map_err(Into::into))
    }
}

/// A directory with its postings, which are in the same order.
struct Listed {
    dir: Records<DIR_ENTRY_SIZE>,
    post: Records<POSTING_SIZE>,
    zobrist: u64,
    left: u32,
}

impl Listed {
    fn open(base: &Path) -> Result<Self> {
        Ok(Self {
            dir: Records::open(&base.with_extension("dir"))?,
            post: Records::open(&base.with_extension("post"))?,
            zobrist: 0,
            left: 0,
        })
    }

    fn read(&mut self) -> Result<Option<RawPosting>> {
        while self.left == 0 {
            let Some(entry) = self.dir.next().transpose()? else {
                ensure!(self.post.left == 0, "the position index is damaged");
                return Ok(None);
            };
            let entry = DirEntry::from_bytes(&entry);
            (self.zobrist, self.left) = (entry.zobrist, entry.count);
        }
        self.left -= 1;
        let bytes = self.post.next().context("the position index is damaged")??;
        let Posting { game_id, move_word } = Posting::from_bytes(&bytes);
        Ok(Some(RawPosting {
            zobrist: self.zobrist,
            game_id,
            move_word,
        }))
    }
}

impl Iterator for Listed {
    type Item = Result<RawPosting>;
    fn next(&mut self) -> Option<Self::Item> {
        self.read().transpose()
    }
}

/// A file of sorted `RawPosting`s.
pub fn read_run(path: &Path) -> Result<Source<'static>> {
    let records = Records::<RAW_POSTING_SIZE>::open(path)?;
    Ok(Box::new(records.map(|r| r.map(|b| RawPosting::from_bytes(&b)))))
}

/// The postings of a whole index, as sorted sources to merge.
pub fn read_index(dir: &Path, name: &str) -> Result<Vec<Source<'static>>> {
    if name != SHARDS {
        let base = dir.join(name);
        return Ok(vec![
            read_run(&index_file(dir, name, "one"))?,
            Box::new(Listed::open(&base)?),
        ]);
    }
    let shards = dir.join(SHARDS);
    // Shards follow each other in hash order, so one is open at a time.
    let all = (0..NUM_SHARDS).flat_map(move |id| -> Source<'static> {
        match Listed::open(&shards.join(format!("shard_{id:02x}"))) {
            Ok(shard) => Box::new(shard),
            Err(e) => Box::new(std::iter::once(Err(e))),
        }
    });
    Ok(vec![Box::new(all)])
}

/// Passes on the postings of all sources in order, holding one posting of each.
pub fn merge(mut sources: Vec<Source>, mut each: impl FnMut(RawPosting) -> Result<()>) -> Result<()> {
    let mut heads = Vec::with_capacity(sources.len());
    for source in &mut sources {
        heads.push(source.next().transpose()?);
    }
    loop {
        let least = heads
            .iter()
            .enumerate()
            .filter_map(|(i, head)| head.map(|p| (p, i)))
            .min();
        let Some((posting, i)) = least else {
            return Ok(());
        };
        each(posting)?;
        heads[i] = sources[i].next().transpose()?;
    }
}

/// Writes the three files of an index from postings that arrive sorted.
pub struct IndexWriter {
    one: BufWriter<File>,
    dir: BufWriter<File>,
    post: BufWriter<File>,
    offset: u64,
    /// First posting of the current position; it is written once we know if others follow.
    first: Option<RawPosting>,
    count: u32,
}

impl IndexWriter {
    pub fn create(dir: &Path, name: &str) -> Result<Self> {
        let file = |ext| -> Result<BufWriter<File>> {
            let path = index_file(dir, name, ext);
            let file = File::create(&path)
                .with_context(|| format!("failed to create {}", path.display()))?;
            Ok(BufWriter::with_capacity(1 << 20, file))
        };
        Ok(Self {
            one: file("one")?,
            dir: file("dir")?,
            post: file("post")?,
            offset: 0,
            first: None,
            count: 0,
        })
    }

    fn write_posting(&mut self, p: RawPosting) -> Result<()> {
        self.post.write_all(&p.to_bytes()[8..])?;
        Ok(())
    }

    pub fn push(&mut self, p: RawPosting) -> Result<()> {
        match self.first {
            Some(first) if first.zobrist == p.zobrist => {
                if self.count == 1 {
                    self.write_posting(first)?;
                }
                self.write_posting(p)?;
                self.count += 1;
            }
            _ => {
                self.end_position()?;
                self.first = Some(p);
                self.count = 1;
            }
        }
        Ok(())
    }

    fn end_position(&mut self) -> Result<()> {
        let Some(first) = self.first.take() else {
            return Ok(());
        };
        if self.count == 1 {
            self.one.write_all(&first.to_bytes())?;
        } else {
            let entry = DirEntry {
                zobrist: first.zobrist,
                postings_offset: self.offset,
                count: self.count,
            };
            self.dir.write_all(&entry.to_bytes())?;
            self.offset += self.count as u64 * POSTING_SIZE as u64;
        }
        Ok(())
    }

    /// Returns once everything is on the disk, not only in Windows' write cache.
    pub fn finish(mut self) -> Result<()> {
        self.end_position()?;
        for file in [&mut self.one, &mut self.dir, &mut self.post] {
            file.flush()?;
            file.get_ref().sync_all()?;
        }
        Ok(())
    }
}

/// Postings of one position from the big and the recent index, read as one list. Recent games
/// have higher ids, so the order is the same as in a single index.
pub struct Postings<'a> {
    big: &'a [u8],
    recent: &'a [u8],
}

impl<'a> Postings<'a> {
    pub fn new(big: &'a [u8], recent: &'a [u8]) -> Self {
        Self { big, recent }
    }

    pub fn len(&self) -> usize {
        (self.big.len() + self.recent.len()) / POSTING_SIZE
    }

    #[inline]
    pub fn get(&self, i: usize) -> Posting {
        let at = i * POSTING_SIZE;
        let bytes = match at.checked_sub(self.big.len()) {
            None => &self.big[at..],
            Some(at) => &self.recent[at..],
        };
        Posting::from_bytes(&bytes[..POSTING_SIZE])
    }
}
