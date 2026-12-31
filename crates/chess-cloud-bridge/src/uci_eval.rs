//! Checks many positions with a few Stockfish processes that exist only for that.
use crate::engine::EngineLaunchConfig;
use anyhow::{anyhow, bail, Result};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// Stands for a forced mate.
pub const MATE: i32 = 10_000;

struct Engine {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Engine {
    fn start(cfg: &EngineLaunchConfig, children: &Mutex<Vec<Child>>) -> Result<Self> {
        let mut cmd = Command::new(&cfg.binary);
        cmd.args(&cfg.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // Below normal priority, and no console window.
            cmd.creation_flags(0x0000_4000 | 0x0800_0000);
        }
        let mut child = cmd.spawn().map_err(|_| anyhow!("Stockfish could not be started. Check it in Settings."))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("no input"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("no output"))?;
        children.lock().unwrap_or_else(|e| e.into_inner()).push(child);
        let mut engine = Self { stdin, stdout: BufReader::new(stdout) };
        engine.send("uci")?;
        engine.wait_for("uciok", |_| {})?;
        for (name, value) in &cfg.init_options {
            if !matches!(name.as_str(), "Threads" | "Hash" | "MultiPV" | "UCI_ShowWDL") {
                engine.send(&format!("setoption name {name} value {value}"))?;
            }
        }
        engine.send("setoption name Threads value 1\nsetoption name Hash value 32\nisready")?;
        engine.wait_for("readyok", |_| {})?;
        Ok(engine)
    }

    fn send(&mut self, line: &str) -> Result<()> {
        self.stdin.write_all(line.as_bytes())?;
        self.stdin.write_all(b"\n")?;
        Ok(self.stdin.flush()?)
    }

    fn wait_for(&mut self, word: &str, mut each: impl FnMut(&str)) -> Result<()> {
        let mut line = String::new();
        loop {
            line.clear();
            if self.stdout.read_line(&mut line)? == 0 {
                bail!("Stockfish stopped. Try again.");
            }
            if line.split_whitespace().next() == Some(word) {
                return Ok(());
            }
            each(&line);
        }
    }

    /// Hundredths of a pawn from White's side.
    fn eval(&mut self, moves: &str, white_to_move: bool, time: Duration) -> Result<i32> {
        self.send(&format!("ucinewgame\nposition startpos moves {moves}\ngo movetime {}", time.as_millis()))?;
        let mut score = None;
        self.wait_for("bestmove", |line| score = parse_score(line).or(score))?;
        let score = score.ok_or_else(|| anyhow!("Stockfish gave no evaluation."))?;
        Ok(if white_to_move { score } else { -score })
    }
}

/// The score of an info line, for the side to move. Bounds are not exact and do not count.
fn parse_score(line: &str) -> Option<i32> {
    if line.contains("bound") {
        return None;
    }
    let mut words = line.split_whitespace().skip_while(|w| *w != "score").skip(1);
    match (words.next()?, words.next()?.parse::<i32>().ok()?) {
        ("cp", n) => Some(n),
        ("mate", n) => Some(if n > 0 { MATE } else { -MATE }),
        _ => None,
    }
}

/// Moves in UCI form that lead to the position, and how many there are.
pub struct Job {
    pub moves: String,
    pub plies: usize,
}

/// One evaluation for each job. `None` after `cancel`, which also stops the engines at once.
pub fn eval_all(
    cfg: &EngineLaunchConfig,
    engines: usize,
    jobs: &[Job],
    time: Duration,
    cancel: &AtomicBool,
    progress: impl Fn(usize) + Sync,
) -> Result<Option<Vec<i32>>> {
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let active = AtomicUsize::new(0);
    let children = Mutex::new(Vec::new());
    let results = Mutex::new(vec![None; jobs.len()]);
    let failure = Mutex::new(None);
    std::thread::scope(|scope| {
        for _ in 0..engines.min(jobs.len()) {
            active.fetch_add(1, Ordering::SeqCst);
            scope.spawn(|| {
                let work = || -> Result<()> {
                    let mut engine = Engine::start(cfg, &children)?;
                    while !cancel.load(Ordering::SeqCst) {
                        let i = next.fetch_add(1, Ordering::SeqCst);
                        let Some(job) = jobs.get(i) else { break };
                        let score = engine.eval(&job.moves, job.plies % 2 == 0, time)?;
                        results.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(score);
                        progress(done.fetch_add(1, Ordering::SeqCst) + 1);
                    }
                    let _ = engine.send("quit");
                    Ok(())
                };
                if let Err(err) = work() {
                    failure.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(err);
                }
                active.fetch_sub(1, Ordering::SeqCst);
            });
        }
        while active.load(Ordering::SeqCst) > 0 {
            if cancel.load(Ordering::SeqCst) {
                for child in children.lock().unwrap_or_else(|e| e.into_inner()).iter_mut() {
                    let _ = child.kill();
                }
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    });
    for mut child in children.into_inner().unwrap_or_else(|e| e.into_inner()) {
        let _ = child.kill();
        let _ = child.wait();
    }
    if cancel.load(Ordering::SeqCst) {
        return Ok(None);
    }
    let results: Option<Vec<i32>> = results.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().collect();
    match (results, failure.into_inner().unwrap_or_else(|e| e.into_inner())) {
        (Some(results), _) => Ok(Some(results)),
        (None, err) => Err(err.unwrap_or_else(|| anyhow!("Stockfish stopped. Try again."))),
    }
}
