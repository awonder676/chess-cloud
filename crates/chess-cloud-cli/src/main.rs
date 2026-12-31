mod bridge_client;
mod vast_client;

use anyhow::Result;
use bridge_client::BridgeClient;
use chess_cloud_core::{
    AnalyzeRequest, ContemptMode, ContemptProfileId, EngineId, UpdateContemptRequest,
};
use chess_cloud_db::{
    build_from_cbh, discover_chess_databases, export_cbh_to_pgn_safe, import_pgn_file,
    merge_recent, retag_categories, update_twic_range, BuildOptions, CategoryFilter, CategoryFlags,
    ConflictPolicy, DbMeta, DbReader,
};
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;
use vast_client::{SearchFilter, VastClient};

#[derive(Parser)]
#[command(
    name = "chess-cloud",
    version,
    about = "Cloud-powered dual chess engine (Stockfish + Lc0) CLI for Vast.ai and SSH bridges"
)]
struct Cli {
    /// Vast.ai API key (optional when using `bridge` commands over manual SSH)
    #[arg(long, env = "VAST_API_KEY", hide_env_values = true)]
    vast_api_key: Option<String>,

    /// Engine bridge URL (default: http://127.0.0.1:8787 via SSH tunnel)
    #[arg(long, env = "CHESS_CLOUD_BRIDGE_URL", default_value = "http://127.0.0.1:8787")]
    bridge_url: String,

    /// Optional Bearer token for the engine bridge
    #[arg(long, env = "BRIDGE_TOKEN", hide_env_values = true)]
    bridge_token: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Search available Vast.ai machines (displays GPU, CPU, RAM, $/hr, and ChessBase Ducats/min)
    Search {
        /// Filter by exact Vast.ai GPU name (e.g. RTX_4090, RTX_4080, RTX_3090)
        #[arg(long)]
        gpu: Option<String>,
        /// Minimum effective CPU threads (for Stockfish)
        #[arg(long, default_value_t = 8.0)]
        min_cpus: f64,
        /// Minimum system RAM in GB
        #[arg(long, default_value_t = 16.0)]
        min_ram: f64,
        /// Maximum hourly price in USD ($/hr)
        #[arg(long)]
        max_dph: Option<f64>,
        /// Search interruptible (spot) offers instead of on-demand
        #[arg(long)]
        spot: bool,
        /// Include unverified hosts
        #[arg(long)]
        include_unverified: bool,
        /// Max number of results
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },

    /// Spin up a Vast.ai instance with the pre-baked Stockfish + Lc0 BT4 Docker image
    Up {
        /// Offer ID from `chess-cloud search`
        offer_id: u64,
        /// Docker image to run
        #[arg(
            long,
            env = "CHESS_CLOUD_IMAGE",
            default_value = "ghcr.io/awonder676/chess-cloud-engine:latest"
        )]
        image: String,
        /// Disk size in GB
        #[arg(long, default_value_t = 16.0)]
        disk: f64,
        /// Optional spot bid price ($/hr)
        #[arg(long)]
        spot_bid: Option<f64>,
        /// Auto-shutdown timeout in minutes (default 60; 0 = manual shutdown only)
        #[arg(long, default_value_t = 60)]
        auto_shutdown: u64,
        /// Warning lead time in minutes before auto-shutdown (default 5)
        #[arg(long, default_value_t = 5)]
        warning_lead: u64,
    },

    /// List active Vast.ai instances, hourly cost, Ducats/min, and SSH tunnel command
    Status,

    /// Permanently destroy a Vast.ai instance to stop billing
    Down {
        /// Vast.ai instance ID
        instance_id: u64,
    },

    /// Talk directly to a running chess-cloud-bridge (works over manual SSH tunnel without Vast API key)
    Bridge {
        #[command(subcommand)]
        action: BridgeCommands,
    },

    /// Manage the local Zobrist reference database index (CBH build, PGN/TWIC updates, fast lookups)
    Db {
        #[command(subcommand)]
        action: DbCommands,
    },
}

#[derive(Subcommand)]
enum DbCommands {
    /// Build a fast Zobrist position & opening-tree index directly from a ChessBase .cbh/.2cbh file (read-only)
    BuildCbh {
        /// Path to .cbh or .2cbh file (read-only, never modified)
        cbh: PathBuf,
        /// Output directory for the index (default: data/db)
        #[arg(long, default_value = "data/db")]
        out: PathBuf,
        /// Maximum ply depth to index into the opening tree (default: 40 = 20 full moves)
        #[arg(long, default_value_t = 40)]
        max_ply: usize,
        /// Optional limit on number of games to index (useful for quick testing, e.g. --limit 50000)
        #[arg(long)]
        limit: Option<u32>,
        /// Worker threads for parallel CBH decoding (default: 4)
        #[arg(long, default_value_t = 4)]
        threads: usize,
    },

    /// Incrementally import a .pgn file into the index with automatic deduplication
    ImportPgn {
        /// Path to .pgn file
        pgn: PathBuf,
        /// Index directory (default: data/db)
        #[arg(long, default_value = "data/db")]
        out: PathBuf,
        /// Maximum ply depth to index (default: 40)
        #[arg(long, default_value_t = 40)]
        max_ply: usize,
        /// Optional extra category tags to force on imported games (comma-separated: human,engine,blitz,rapid,iccf,online)
        #[arg(long, default_value = "")]
        tag: String,
    },

    /// Download and incrementally import TWIC (The Week in Chess) issue(s) with deduplication
    UpdateTwic {
        /// Starting TWIC issue number (e.g. 1600)
        from_issue: u32,
        /// Optional ending TWIC issue number (defaults to from_issue)
        to_issue: Option<u32>,
        /// Index directory (default: data/db)
        #[arg(long, default_value = "data/db")]
        out: PathBuf,
        /// Maximum ply depth to index (default: 40)
        #[arg(long, default_value_t = 40)]
        max_ply: usize,
    },

    /// Merge the recently added games into the big position index (needs about 7 GB free for 17 million games)
    Merge {
        /// Index directory (default: data/db)
        #[arg(long, default_value = "data/db")]
        out: PathBuf,
    },

    /// Re-compute category flags (Human/Engine/Blitz/Rapid/ICCF/Online) across all indexed games without re-indexing moves
    Retag {
        /// Index directory (default: data/db)
        #[arg(long, default_value = "data/db")]
        out: PathBuf,
    },

    /// Export a ChessBase .cbh/.2cbh database (read-only) to full annotated .pgn (atomic staged write)
    CbhToPgn {
        /// Path to .cbh or .2cbh file (read-only)
        cbh: PathBuf,
        /// Destination .pgn file path
        out: PathBuf,
        /// Overwrite destination if it already exists (default: rename safely)
        #[arg(long)]
        overwrite: bool,
        /// Skip if destination already exists
        #[arg(long)]
        skip: bool,
        /// Print machine-readable JSON summary
        #[arg(long)]
        json: bool,
    },

    /// Scan a folder or file for ChessBase (.cbh/.2cbh) and PGN databases and validate companion files
    Scan {
        /// Path to directory or database file
        path: PathBuf,
        /// Print machine-readable JSON report
        #[arg(long)]
        json: bool,
    },

    /// Query the opening tree and top matching games for a FEN position
    Lookup {
        /// Index directory (default: data/db)
        #[arg(long, default_value = "data/db")]
        db: PathBuf,
        /// Position FEN (defaults to standard start position)
        #[arg(
            long,
            default_value = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1"
        )]
        fen: String,
        /// Comma-separated categories to include (human,engine,blitz,rapid,iccf,online)
        #[arg(long, default_value = "")]
        include: String,
        /// Comma-separated categories to exclude (human,engine,blitz,rapid,iccf,online)
        #[arg(long, default_value = "")]
        exclude: String,
        /// Minimum Elo rating
        #[arg(long, default_value_t = 0)]
        min_elo: u16,
        /// Minimum year
        #[arg(long, default_value_t = 0)]
        min_year: u16,
        /// Max matching games to display
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },

    /// Show database index metadata, game count, and imported TWIC issues
    Stats {
        /// Index directory (default: data/db)
        #[arg(long, default_value = "data/db")]
        db: PathBuf,
    },
}

#[derive(Subcommand)]
enum BridgeCommands {
    /// Show Stockfish, Lc0, Contempt profile, and auto-shutdown timer status
    Status,
    /// List all built-in Lc0 Contempt profiles
    Profiles,
    /// Switch Lc0 Contempt profile (1-click preset or custom parameters)
    Contempt {
        #[arg(value_enum)]
        preset: Option<CliContemptPreset>,
        #[arg(long, value_enum)]
        mode: Option<CliContemptMode>,
        #[arg(long)]
        elo: Option<i32>,
        #[arg(long)]
        contempt: Option<i32>,
        #[arg(long)]
        objectivity: Option<f64>,
        #[arg(long)]
        draw_score: Option<f64>,
    },
    /// Analyze a position on Stockfish + Lc0 and stream live evaluations
    Analyze {
        /// FEN string (defaults to starting position)
        #[arg(long)]
        fen: Option<String>,
        /// Space-separated UCI moves from the FEN/startpos (e.g. "e2e4 e7e5 g1f3")
        #[arg(long)]
        moves: Option<String>,
        /// Number of MultiPV lines (1-10)
        #[arg(long, default_value_t = 3)]
        multipv: u32,
        /// Optional fixed search depth
        #[arg(long)]
        depth: Option<u32>,
        /// Optional fixed movetime in ms
        #[arg(long)]
        movetime_ms: Option<u64>,
        /// Which engines to run
        #[arg(long, value_enum, default_value = "both")]
        engine: CliEngineTarget,
        /// Start analysis and exit immediately without streaming WebSocket output
        #[arg(long)]
        no_stream: bool,
    },
    /// Watch live WebSocket output without starting a new search
    Watch,
    /// Stop active analysis on both engines
    Stop,
    /// Extend the auto-shutdown timer (default +60 minutes)
    Extend {
        #[arg(long, default_value_t = 60)]
        minutes: u64,
    },
    /// Enable or disable the auto-shutdown timer
    Timer {
        /// Enable auto-shutdown timer
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        /// Disable auto-shutdown timer (manual shutdown only)
        #[arg(long, conflicts_with = "enable")]
        disable: bool,
        /// Minutes from now when enabling
        #[arg(long, default_value_t = 60)]
        minutes: u64,
    },
    /// Manually shut down the engine bridge (and destroy Vast instance if configured)
    Shutdown {
        /// Stop bridge without calling Vast.ai destroy API
        #[arg(long)]
        keep_vast: bool,
    },
}

#[derive(Copy, Clone, ValueEnum)]
enum CliContemptPreset {
    Objective,
    WhitePrep,
    BlackPrep,
    MustWinWhite,
    MustWinBlack,
    ArmageddonWhite,
}

impl From<CliContemptPreset> for ContemptProfileId {
    fn from(p: CliContemptPreset) -> Self {
        match p {
            CliContemptPreset::Objective => ContemptProfileId::Objective,
            CliContemptPreset::WhitePrep => ContemptProfileId::WhitePrep,
            CliContemptPreset::BlackPrep => ContemptProfileId::BlackPrep,
            CliContemptPreset::MustWinWhite => ContemptProfileId::MustWinWhite,
            CliContemptPreset::MustWinBlack => ContemptProfileId::MustWinBlack,
            CliContemptPreset::ArmageddonWhite => ContemptProfileId::ArmageddonWhite,
        }
    }
}

#[derive(Copy, Clone, ValueEnum)]
enum CliContemptMode {
    Disable,
    Play,
    WhiteSideAnalysis,
    BlackSideAnalysis,
}

impl From<CliContemptMode> for ContemptMode {
    fn from(m: CliContemptMode) -> Self {
        match m {
            CliContemptMode::Disable => ContemptMode::Disable,
            CliContemptMode::Play => ContemptMode::Play,
            CliContemptMode::WhiteSideAnalysis => ContemptMode::WhiteSideAnalysis,
            CliContemptMode::BlackSideAnalysis => ContemptMode::BlackSideAnalysis,
        }
    }
}

#[derive(Copy, Clone, ValueEnum)]
enum CliEngineTarget {
    Both,
    Stockfish,
    Lc0,
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();
    let cli = Cli::parse();

    match cli.command {
        Commands::Search {
            gpu,
            min_cpus,
            min_ram,
            max_dph,
            spot,
            include_unverified,
            limit,
        } => {
            let vast = VastClient::new(cli.vast_api_key.unwrap_or_default())?;
            let offers = vast
                .search_offers(&SearchFilter {
                    gpu,
                    min_cpus,
                    min_ram_gb: min_ram,
                    max_dph,
                    spot,
                    verified_only: !include_unverified,
                    limit,
                })
                .await?;

            if offers.is_empty() {
                println!("No matching Vast.ai offers found.");
                return Ok(());
            }

            println!(
                "{:<10} {:<16} {:>6} {:>6} {:>7} {:>8} {:>11} {:>6} {}",
                "OFFER ID",
                "GPU",
                "VRAM",
                "CPUS",
                "RAM",
                "$/hr",
                "Ducats/min",
                "Rel%",
                "Location"
            );
            println!("{}", "-".repeat(92));
            for o in offers {
                let rel = o
                    .reliability2
                    .map(|r| format!("{:.1}%", r * 100.0))
                    .unwrap_or_else(|| "-".to_string());
                println!(
                    "{:<10} {:<16} {:>5.0}G {:>6.1} {:>6.0}G {:>8.3} {:>11.4} {:>6} {}",
                    o.id,
                    o.gpu_name,
                    o.gpu_ram_gb(),
                    o.cpu_cores_effective,
                    o.cpu_ram_gb(),
                    o.dph_total,
                    o.ducats_per_min(),
                    rel,
                    o.geolocation.as_deref().unwrap_or("-")
                );
            }
            println!("\nNote: ChessBase Ducats/min = $/hr ÷ 6 (typical ChessBase cloud is ~0.3–1.0 Ducats/min).");
        }

        Commands::Up {
            offer_id,
            image,
            disk,
            spot_bid,
            auto_shutdown,
            warning_lead,
        } => {
            let vast = VastClient::new(cli.vast_api_key.unwrap_or_default())?;
            let res = vast
                .create_instance(
                    offer_id,
                    &image,
                    disk,
                    spot_bid,
                    auto_shutdown,
                    warning_lead,
                    cli.bridge_token.as_deref(),
                )
                .await?;
            println!("Instance creation response: {res:?}");
            if let Some(id) = res.new_contract {
                println!(
                    "\nCreated Vast.ai instance {id}. Run `chess-cloud status` in ~30s to get the SSH tunnel command."
                );
            }
        }

        Commands::Status => {
            let vast = VastClient::new(cli.vast_api_key.unwrap_or_default())?;
            let instances = vast.list_instances().await?;
            if instances.is_empty() {
                println!("No active Vast.ai instances.");
                return Ok(());
            }
            for inst in instances {
                println!(
                    "Instance #{} | status={} | {}x {} | {:.1} CPUs | ${:.3}/hr ({:.4} Ducats/min)",
                    inst.id,
                    inst.actual_status.as_deref().unwrap_or("unknown"),
                    inst.num_gpus,
                    inst.gpu_name,
                    inst.cpu_cores_effective,
                    inst.dph_total,
                    inst.ducats_per_min()
                );
                if let Some(cmd) = inst.ssh_tunnel_command(8787, 8787) {
                    println!("  SSH Tunnel: {cmd}");
                }
            }
        }

        Commands::Down { instance_id } => {
            let vast = VastClient::new(cli.vast_api_key.unwrap_or_default())?;
            let res = vast.destroy_instance(instance_id).await?;
            println!("Destroyed instance {instance_id}: {res}");
        }

        Commands::Bridge { action } => {
            let bridge = BridgeClient::new(cli.bridge_url, cli.bridge_token);
            match action {
                BridgeCommands::Status => {
                    let st = bridge.status().await?;
                    println!("chess-cloud-bridge v{}", st.version);
                    println!(
                        "  Stockfish : {} (available={}, running={}, multipv={})",
                        st.stockfish.name,
                        st.stockfish.available,
                        st.stockfish.running,
                        st.stockfish.multipv
                    );
                    println!(
                        "  Lc0       : {} (available={}, running={}, multipv={})",
                        st.lc0.name, st.lc0.available, st.lc0.running, st.lc0.multipv
                    );
                    println!(
                        "  Contempt  : {} (Mode={}, Elo={}, Contempt={}, Obj={:.2}, Draw={:.2})",
                        st.lc0_contempt.label,
                        st.lc0_contempt.contempt_mode,
                        st.lc0_contempt.wdl_calibration_elo,
                        st.lc0_contempt.contempt,
                        st.lc0_contempt.wdl_eval_objectivity,
                        st.lc0_contempt.draw_score
                    );
                    let timer = st.session_timer;
                    if timer.enabled {
                        let rem = timer.remaining_seconds.unwrap_or(0);
                        let warn_tag = if timer.warning_active {
                            " [5-MIN WARNING ACTIVE!]"
                        } else {
                            ""
                        };
                        println!(
                            "  Shutdown  : armed ({}m {:02}s remaining){}",
                            rem / 60,
                            rem % 60,
                            warn_tag
                        );
                    } else {
                        println!("  Shutdown  : manual-only (auto-shutdown disabled)");
                    }
                }

                BridgeCommands::Profiles => {
                    let profiles = bridge.profiles().await?;
                    println!(
                        "{:<18} {:<20} {:>6} {:>8} {:>5} {:>6}",
                        "PRESET", "MODE", "ELO", "CONTEMPT", "OBJ", "DRAW"
                    );
                    println!("{}", "-".repeat(70));
                    for p in profiles {
                        println!(
                            "{:<18} {:<20} {:>6} {:>8} {:>5.2} {:>6.2}",
                            p.id.as_str(),
                            p.contempt_mode.as_uci_value(),
                            p.wdl_calibration_elo,
                            p.contempt,
                            p.wdl_eval_objectivity,
                            p.draw_score
                        );
                    }
                }

                BridgeCommands::Contempt {
                    preset,
                    mode,
                    elo,
                    contempt,
                    objectivity,
                    draw_score,
                } => {
                    let updated = bridge
                        .set_contempt(&UpdateContemptRequest {
                            preset: preset.map(Into::into),
                            contempt_mode: mode.map(Into::into),
                            wdl_calibration_elo: elo,
                            contempt,
                            wdl_eval_objectivity: objectivity,
                            draw_score,
                        })
                        .await?;
                    println!(
                        "Lc0 Contempt updated to '{}' (Mode={}, Elo={}, Contempt={}, Obj={:.2}, Draw={:.2})",
                        updated.label,
                        updated.contempt_mode,
                        updated.wdl_calibration_elo,
                        updated.contempt,
                        updated.wdl_eval_objectivity,
                        updated.draw_score
                    );
                }

                BridgeCommands::Analyze {
                    fen,
                    moves,
                    multipv,
                    depth,
                    movetime_ms,
                    engine,
                    no_stream,
                } => {
                    let moves_vec = moves
                        .map(|m| m.split_whitespace().map(ToString::to_string).collect())
                        .unwrap_or_default();
                    let engines = match engine {
                        CliEngineTarget::Both => vec![EngineId::Stockfish, EngineId::Lc0],
                        CliEngineTarget::Stockfish => vec![EngineId::Stockfish],
                        CliEngineTarget::Lc0 => vec![EngineId::Lc0],
                    };
                    bridge
                        .analyze(&AnalyzeRequest {
                            fen,
                            moves: moves_vec,
                            multipv: Some(multipv),
                            stockfish_multipv: None,
                            lc0_multipv: None,
                            depth,
                            movetime_ms,
                            engines: Some(engines),
                            search_id: None,
                        })
                        .await?;
                    if !no_stream {
                        bridge.stream_events().await?;
                    }
                }

                BridgeCommands::Watch => {
                    bridge.stream_events().await?;
                }

                BridgeCommands::Stop => {
                    bridge.stop().await?;
                    println!("Stopped engine analysis.");
                }

                BridgeCommands::Extend { minutes } => {
                    let t = bridge.extend_session(minutes).await?;
                    let rem = t.remaining_seconds.unwrap_or(0);
                    println!(
                        "Extended auto-shutdown timer by {minutes}m ({}m {:02}s remaining).",
                        rem / 60,
                        rem % 60
                    );
                }

                BridgeCommands::Timer {
                    enable,
                    disable,
                    minutes,
                } => {
                    let enabled = if disable { false } else { enable || true };
                    let t = bridge
                        .set_timer(enabled, if enabled { Some(minutes) } else { None })
                        .await?;
                    if t.enabled {
                        println!("Auto-shutdown enabled ({minutes}m from now).");
                    } else {
                        println!("Auto-shutdown disabled (manual shutdown mode).");
                    }
                }

                BridgeCommands::Shutdown { keep_vast } => {
                    bridge.shutdown(!keep_vast).await?;
                    println!("Shutdown command sent to engine bridge.");
                }
            }
        }

        Commands::Db { action } => match action {
            DbCommands::BuildCbh {
                cbh,
                out,
                max_ply,
                limit,
                threads,
            } => {
                println!(
                    "Building Zobrist index from {} -> {} (max_ply={}, limit={:?}, threads={})...",
                    cbh.display(),
                    out.display(),
                    max_ply,
                    limit,
                    threads
                );
                let stats = build_from_cbh(
                    &cbh,
                    &out,
                    &BuildOptions {
                        max_ply,
                        limit_games: limit,
                        threads,
                    },
                )?;
                println!(
                    "Done in {:.2}s: {} games indexed, {} position postings, {} skipped, {} failures.",
                    stats.elapsed_secs,
                    stats.games_indexed,
                    stats.postings_written,
                    stats.skipped_deleted_or_setup,
                    stats.failures
                );
            }

            DbCommands::ImportPgn {
                pgn,
                out,
                max_ply,
                tag,
            } => {
                let extra = CategoryFlags::parse_csv(&tag);
                let stats = import_pgn_file(&pgn, &out, max_ply, extra, None)?;
                println!(
                    "Imported {} in {:.2}s: +{} new games, {} duplicates skipped, {} parse errors, +{} postings.",
                    pgn.display(),
                    stats.elapsed_secs,
                    stats.games_added,
                    stats.duplicates_skipped,
                    stats.parse_errors,
                    stats.postings_added
                );
            }

            DbCommands::UpdateTwic {
                from_issue,
                to_issue,
                out,
                max_ply,
            } => {
                let end = to_issue.unwrap_or(from_issue);
                println!("Updating TWIC issues {from_issue}..={end} into {}...", out.display());
                let stats = update_twic_range(from_issue, end, &out, max_ply).await?;
                println!(
                    "TWIC update complete: imported {:?}, skipped {:?}, +{} new games, {} duplicates skipped, {} parse errors.",
                    stats.issues_imported,
                    stats.issues_skipped,
                    stats.games_added,
                    stats.duplicates_skipped,
                    stats.parse_errors
                );
            }

            DbCommands::Merge { out } => {
                if merge_recent(&out, None)? {
                    println!("Merged the recent games into the big index in {}.", out.display());
                } else {
                    println!("Nothing to merge in {}.", out.display());
                }
            }

            DbCommands::Retag { out } => {
                let n = retag_categories(&out)?;
                println!("Re-tagged category bitmasks for {n} games in {}.", out.display());
            }

            DbCommands::Lookup {
                db,
                fen,
                include,
                exclude,
                min_elo,
                min_year,
                limit,
            } => {
                let reader = DbReader::open(&db)?;
                let filter = CategoryFilter {
                    include: CategoryFlags::parse_csv(&include),
                    exclude: CategoryFlags::parse_csv(&exclude),
                    min_elo,
                    min_year,
                    max_year: 0,
                };
                let res = reader.lookup(&fen, &filter, limit, 400_000)?;
                println!(
                    "Matched {} / {} games in {:.2}ms{}",
                    res.matched_games,
                    res.total_games,
                    res.elapsed_ms,
                    if res.sampled { " (sampled)" } else { "" }
                );
                println!(
                    "{:<8} {:>10} {:>6} {:>6} {:>6} {:>6}",
                    "MOVE", "GAMES", "W%", "D%", "L%", "ELO"
                );
                println!("{}", "-".repeat(48));
                for m in res.moves.iter().take(15) {
                    println!(
                        "{:<8} {:>10} {:>5}% {:>5}% {:>5}% {:>6}",
                        m.san, m.games, m.w, m.d, m.l, m.elo
                    );
                }
                if !res.games.is_empty() {
                    println!("\nTop matching games:");
                    for g in &res.games {
                        println!(
                            "  #{} {} ({}) - {} ({}) [{}] | {} ({}) [{}]",
                            g.id,
                            g.white,
                            g.white_elo,
                            g.black,
                            g.black_elo,
                            g.result,
                            g.event,
                            g.year,
                            g.category
                        );
                    }
                }
            }

            DbCommands::Stats { db } => {
                let meta = DbMeta::load(&db)?;
                println!("Database: {}", db.display());
                println!("  Total games : {}", meta.total_games);
                println!("  Max ply     : {}", meta.max_ply);
                if let Some(parts) = &meta.parts {
                    println!("  Recent games: {}", parts.games - parts.big_games);
                }
                println!("  Shards      : {}", meta.shards);
                println!("  Built at    : {}", meta.built_at);
                println!("  Updated at  : {}", meta.updated_at);
                println!("  TWIC issues : {:?}", meta.twic_issues);
                println!("  Sources     : {:?}", meta.sources);
            }

            DbCommands::CbhToPgn {
                cbh,
                out,
                overwrite,
                skip,
                json,
            } => {
                let policy = if overwrite {
                    ConflictPolicy::Overwrite
                } else if skip {
                    ConflictPolicy::Skip
                } else {
                    ConflictPolicy::Rename
                };
                let cancel = std::sync::atomic::AtomicBool::new(false);
                let report = export_cbh_to_pgn_safe(&cbh, &out, policy, &cancel);
                if json {
                    println!("{}", serde_json::to_string_pretty(&report)?);
                } else if report.status == "ok" {
                    println!(
                        "Exported {} games (skipped {}) in {:.2}s: {} -> {}",
                        report.games_imported,
                        report.games_skipped,
                        report.elapsed_secs,
                        cbh.display(),
                        report.output_path.as_deref().unwrap_or("")
                    );
                    for w in &report.warnings {
                        eprintln!("  Warning: {w}");
                    }
                } else if report.status == "skipped" {
                    println!("Skipped {}: destination already exists", cbh.display());
                } else {
                    anyhow::bail!(
                        "{}",
                        report.error.unwrap_or_else(|| "export failed".to_string())
                    );
                }
                if report.status == "error" {
                    anyhow::bail!(
                        "{}",
                        report.error.unwrap_or_else(|| "export failed".to_string())
                    );
                }
            }

            DbCommands::Scan { path, json } => {
                let found = discover_chess_databases(&path)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&found)?);
                } else {
                    println!("Found {} database(s) in {}:", found.len(), path.display());
                    for d in &found {
                        let gc = d
                            .game_count
                            .map(|n| format!("{n} games"))
                            .unwrap_or_else(|| "? games".to_string());
                        println!(
                            "  [{}] {:<5} {:<12} {:>8.1} MB  {}",
                            d.status,
                            d.format,
                            gc,
                            d.size_bytes as f64 / (1024.0 * 1024.0),
                            d.relative_path
                        );
                        if let Some(detail) = &d.status_detail {
                            println!("      -> {detail}");
                        }
                    }
                }
            }
        },
    }

    Ok(())
}
