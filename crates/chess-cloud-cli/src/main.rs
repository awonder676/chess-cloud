mod bridge_client;
mod vast_client;

use anyhow::Result;
use bridge_client::BridgeClient;
use chess_cloud_core::{
    AnalyzeRequest, ContemptMode, ContemptProfileId, EngineId, UpdateContemptRequest,
};
use clap::{Parser, Subcommand, ValueEnum};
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
                            depth,
                            movetime_ms,
                            engines: Some(engines),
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
    }

    Ok(())
}
