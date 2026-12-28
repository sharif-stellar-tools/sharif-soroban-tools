mod diff;
mod replay;
mod snapshot;
mod wizard;

use std::path::PathBuf;
use std::process;

use clap::{Args, Parser, Subcommand};
use sharif_soroban_tools::build::{self, BuildOptions};

#[derive(Parser)]
#[command(name = "sharif-soroban")]
#[command(about = "Advanced CLI toolkit & developer suite for auditing, debugging, and testing Soroban smart contracts", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Build a Soroban contract and optionally emit structured build telemetry and complexity metrics
    Build(BuildArgs),
    /// Compare exported functions, storage schemas, and WASM bytecodes between two contracts
    Diff(DiffArgs),
    /// Reconstruct historical on-chain state transitions by replaying decoded events
    EventReplay(EventReplayArgs),
    /// Deterministic ledger snapshotting and state restoration
    Snapshot(SnapshotArgs),
    /// Execute contract functions with interactive wizard mode or direct calls
    Invoke(InvokeArgs),
}

#[derive(Args)]
struct BuildArgs {
    /// Emit structured build telemetry to `.soroban-metrics.json` and print a metrics table to stdout
    #[arg(long)]
    metrics: bool,
    /// Path to an existing compiled `.wasm` binary (skips invoking cargo/soroban build)
    #[arg(long)]
    wasm: Option<PathBuf>,
    /// Path to the Soroban contract Cargo.toml manifest
    #[arg(long)]
    manifest_path: Option<PathBuf>,
    /// Project root directory for writing `.soroban-metrics.json` and discovering threshold config
    #[arg(long)]
    project_root: Option<PathBuf>,
    /// Custom output path for the metrics JSON file (defaults to `<project-root>/.soroban-metrics.json`)
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Path to a metric threshold configuration file (`.json` or `.toml`)
    #[arg(long)]
    config: Option<PathBuf>,
    /// Soroban RPC endpoint URL used for `simulateTransaction` resource fee estimation
    #[arg(long)]
    rpc_url: Option<String>,
    /// Stellar G-address used as the source account when constructing a simulation transaction
    #[arg(long)]
    source_account: Option<String>,
    /// Pre-built base64 TransactionEnvelope XDR submitted directly to `simulateTransaction`
    #[arg(long)]
    simulate_tx: Option<String>,
    /// Fail instead of falling back to local fee heuristic when Soroban RPC simulation fails
    #[arg(long)]
    require_rpc: bool,
    /// Build with the debug profile instead of release
    #[arg(long)]
    debug: bool,
}

#[derive(Args)]
struct DiffArgs {
    /// Address or file path of contract A
    contract_a: String,
    /// Address or file path of contract B
    contract_b: String,
    /// Network connection (e.g. testnet, mainnet, local)
    #[arg(short, long, default_value = "testnet")]
    network: String,
}

#[derive(Args)]
struct EventReplayArgs {
    /// Contract address to replay events for
    #[arg(short, long)]
    contract_id: String,
    /// Starting ledger index
    #[arg(short, long)]
    from_ledger: u32,
    /// Ending ledger index
    #[arg(short, long)]
    to_ledger: u32,
    /// Print replayed events in JSON Lines format
    #[arg(long)]
    jsonl: bool,
}

#[derive(Args)]
struct SnapshotArgs {
    #[command(subcommand)]
    action: SnapshotAction,
}

#[derive(Subcommand)]
enum SnapshotAction {
    /// Save ledger state to a compressed file
    Save {
        /// File path to save snapshot to
        #[arg(short, long)]
        output: String,
    },
    /// Restore ledger state from a compressed file
    Restore {
        /// File path to read snapshot from
        #[arg(short, long)]
        input: String,
    },
}

#[derive(Args)]
struct InvokeArgs {
    /// Contract address to invoke
    #[arg(short, long)]
    contract_id: String,
    /// Run in interactive wizard prompt mode
    #[arg(short, long)]
    wizard: bool,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    match cli.command {
        Commands::Build(args) => {
            let options = BuildOptions {
                metrics: args.metrics,
                wasm: args.wasm,
                manifest_path: args.manifest_path,
                project_root: args.project_root,
                output: args.output,
                config: args.config,
                rpc_url: args.rpc_url,
                source_account: args.source_account,
                simulate_tx: args.simulate_tx,
                require_rpc: args.require_rpc,
                debug: args.debug,
            };
            if let Err(err) = build::execute_build(&options).await {
                eprintln!("Error: {}", err);
                process::exit(1);
            }
        }
        Commands::Diff(args) => {
            diff::execute_diff(&args.contract_a, &args.contract_b, &args.network);
        }
        Commands::EventReplay(args) => {
            replay::execute_replay(&args.contract_id, args.from_ledger, args.to_ledger, args.jsonl);
        }
        Commands::Snapshot(args) => {
            match args.action {
                SnapshotAction::Save { output } => {
                    snapshot::execute_save(&output);
                }
                SnapshotAction::Restore { input } => {
                    snapshot::execute_restore(&input);
                }
            }
        }
        Commands::Invoke(args) => {
            if args.wizard {
                wizard::execute_wizard(&args.contract_id);
            } else {
                println!("Non-wizard invocation mode is not implemented. Please run with --wizard.");
            }
        }
    }
}
