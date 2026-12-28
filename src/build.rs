use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::telemetry::{
    build_telemetry_report, estimate_resource_fee, evaluate_thresholds, format_metrics_table,
    load_existing_history, load_thresholds_config, parse_wasm_bytes, write_metrics_file,
    BuildTelemetryReport, ConfigError, RpcEstimateError, RpcFeeOptions, ThresholdViolation,
    WasmParseError, DEFAULT_METRICS_FILENAME,
};

/// Configuration options for the `sharif-soroban build` subcommand.
#[derive(Debug, Clone, Default)]
pub struct BuildOptions {
    /// Emit structured telemetry to `.soroban-metrics.json` and print a table to stdout.
    pub metrics: bool,
    /// Optional path to a pre-compiled `.wasm` artifact. When provided, compilation is skipped.
    pub wasm: Option<PathBuf>,
    /// Optional path to a Soroban contract's `Cargo.toml`.
    pub manifest_path: Option<PathBuf>,
    /// Project root directory used for `.soroban-metrics.json` output and config discovery.
    pub project_root: Option<PathBuf>,
    /// Custom output path for `.soroban-metrics.json`.
    pub output: Option<PathBuf>,
    /// Optional explicit path to threshold configuration (`.json` or `.toml`).
    pub config: Option<PathBuf>,
    /// Optional Soroban RPC endpoint URL used for `simulateTransaction` resource fee estimation.
    pub rpc_url: Option<String>,
    /// Optional Stellar public key (`G...`) used as source account in simulation envelope.
    pub source_account: Option<String>,
    /// Optional base64-encoded TransactionEnvelope XDR to pass directly to `simulateTransaction`.
    pub simulate_tx: Option<String>,
    /// Fail instead of falling back to local heuristic when RPC simulation is unavailable.
    pub require_rpc: bool,
    /// Build profile (`release` by default; `debug` when `--debug` is set).
    pub debug: bool,
}

/// Errors produced during contract compilation or telemetry generation.
#[derive(Debug)]
pub enum BuildError {
    BuildCommandFailed(String),
    WasmArtifactNotFound(String),
    Io(std::io::Error),
    WasmParse(WasmParseError),
    RpcEstimate(RpcEstimateError),
    Config(ConfigError),
    ThresholdsExceeded {
        violations: Vec<ThresholdViolation>,
        report: Box<BuildTelemetryReport>,
    },
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::BuildCommandFailed(msg) => write!(f, "Contract build failed: {}", msg),
            BuildError::WasmArtifactNotFound(msg) => write!(f, "WASM artifact not found: {}", msg),
            BuildError::Io(e) => write!(f, "I/O error: {}", e),
            BuildError::WasmParse(e) => write!(f, "{}", e),
            BuildError::RpcEstimate(e) => write!(f, "{}", e),
            BuildError::Config(e) => write!(f, "{}", e),
            BuildError::ThresholdsExceeded { violations, .. } => {
                writeln!(
                    f,
                    "Build failed: {} configured metric threshold(s) exceeded:",
                    violations.len()
                )?;
                for v in violations {
                    writeln!(f, "  - {}", v.message)?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for BuildError {}

/// Execute the `build` command: compile (or locate) the WASM contract, and when `--metrics`
/// is enabled, emit `.soroban-metrics.json`, print the stdout metrics table, and enforce thresholds.
pub async fn execute_build(
    options: &BuildOptions,
) -> Result<Option<BuildTelemetryReport>, BuildError> {
    let project_root = resolve_project_root(options)?;

    let wasm_path = match &options.wasm {
        Some(path) => {
            if !path.is_file() {
                return Err(BuildError::WasmArtifactNotFound(format!(
                    "Specified WASM file does not exist: {}",
                    path.display()
                )));
            }
            path.clone()
        }
        None => compile_contract_wasm(&project_root, options)?,
    };

    if !options.metrics {
        println!("Build succeeded. WASM artifact: {}", wasm_path.display());
        return Ok(None);
    }

    let wasm_bytes = fs::read(&wasm_path).map_err(BuildError::Io)?;
    let wasm_metrics = parse_wasm_bytes(&wasm_bytes).map_err(BuildError::WasmParse)?;

    let rpc_url = options
        .rpc_url
        .clone()
        .or_else(|| std::env::var("SOROBAN_RPC_URL").ok().filter(|v| !v.trim().is_empty()));

    let rpc_options = RpcFeeOptions {
        rpc_url,
        source_account: options.source_account.clone(),
        simulate_tx_xdr: options.simulate_tx.clone(),
        require_rpc: options.require_rpc,
        timeout_secs: 15,
    };

    let fee_estimate = estimate_resource_fee(&wasm_bytes, &wasm_metrics, &rpc_options)
        .await
        .map_err(BuildError::RpcEstimate)?;

    let (config_path, thresholds_cfg) =
        load_thresholds_config(options.config.as_deref(), &project_root)
            .map_err(BuildError::Config)?;

    let threshold_report = evaluate_thresholds(
        &wasm_metrics,
        &fee_estimate,
        &thresholds_cfg,
        config_path.map(|p| p.display().to_string()),
    );

    let output_path = options
        .output
        .clone()
        .unwrap_or_else(|| project_root.join(DEFAULT_METRICS_FILENAME));

    let prior_history = load_existing_history(&output_path);
    let previous_snapshot = prior_history.last().cloned();

    let contract_name = wasm_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("contract")
        .to_string();

    let report = build_telemetry_report(
        contract_name,
        wasm_path.display().to_string(),
        &wasm_metrics,
        &fee_estimate,
        threshold_report,
        prior_history,
    );

    write_metrics_file(&output_path, &report).map_err(BuildError::Io)?;

    let table = format_metrics_table(&report, previous_snapshot.as_ref(), &output_path);
    print!("{}", table);

    if !report.thresholds.passed {
        return Err(BuildError::ThresholdsExceeded {
            violations: report.thresholds.violations.clone(),
            report: Box::new(report),
        });
    }

    Ok(Some(report))
}

fn resolve_project_root(options: &BuildOptions) -> Result<PathBuf, BuildError> {
    if let Some(ref root) = options.project_root {
        return Ok(root.clone());
    }
    if let Some(ref manifest) = options.manifest_path {
        if let Some(parent) = manifest.parent() {
            if !parent.as_os_str().is_empty() {
                return Ok(parent.to_path_buf());
            }
        }
    }
    std::env::current_dir().map_err(BuildError::Io)
}

/// Compile a Soroban contract to WASM using `soroban contract build` (or `cargo build` fallback)
/// and locate the newest compiled `.wasm` artifact.
fn compile_contract_wasm(
    project_root: &Path,
    options: &BuildOptions,
) -> Result<PathBuf, BuildError> {
    let profile_dir = if options.debug { "debug" } else { "release" };

    // Prefer `stellar contract build` or `soroban contract build` if available, else fall back to `cargo build`.
    let built_with_soroban_cli = if !options.debug {
        try_soroban_contract_build(project_root, options.manifest_path.as_deref())?
    } else {
        false
    };

    if !built_with_soroban_cli {
        let mut cmd = Command::new("cargo");
        cmd.arg("build")
            .arg("--target")
            .arg("wasm32-unknown-unknown");
        if !options.debug {
            cmd.arg("--release");
        }
        if let Some(ref manifest) = options.manifest_path {
            cmd.arg("--manifest-path").arg(manifest);
        } else {
            cmd.current_dir(project_root);
        }

        let status = cmd.status().map_err(|e| {
            BuildError::BuildCommandFailed(format!("Failed to invoke `cargo build`: {}", e))
        })?;

        if !status.success() {
            return Err(BuildError::BuildCommandFailed(format!(
                "`cargo build --target wasm32-unknown-unknown` exited with status {}",
                status
            )));
        }
    }

    discover_wasm_artifact(project_root, profile_dir)
}

fn try_soroban_contract_build(
    project_root: &Path,
    manifest_path: Option<&Path>,
) -> Result<bool, BuildError> {
    for bin in ["stellar", "soroban"] {
        let mut cmd = Command::new(bin);
        cmd.arg("contract").arg("build");
        if let Some(manifest) = manifest_path {
            cmd.arg("--manifest-path").arg(manifest);
        } else {
            cmd.current_dir(project_root);
        }

        match cmd.status() {
            Ok(status) if status.success() => return Ok(true),
            Ok(status) => {
                return Err(BuildError::BuildCommandFailed(format!(
                    "`{} contract build` exited with status {}",
                    bin, status
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(BuildError::BuildCommandFailed(format!(
                    "Failed to run `{} contract build`: {}",
                    bin, e
                )));
            }
        }
    }
    Ok(false)
}

/// Locate the most recently modified `.wasm` file under standard Soroban/Cargo target directories.
pub fn discover_wasm_artifact(project_root: &Path, profile_dir: &str) -> Result<PathBuf, BuildError> {
    let candidate_dirs = [
        project_root
            .join("target")
            .join("wasm32v1-none")
            .join(profile_dir),
        project_root
            .join("target")
            .join("wasm32-unknown-unknown")
            .join(profile_dir),
    ];

    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;

    for dir in &candidate_dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("wasm") && path.is_file() {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                match &newest {
                    Some((best_time, _)) if mtime <= *best_time => {}
                    _ => newest = Some((mtime, path)),
                }
            }
        }
    }

    newest.map(|(_, p)| p).ok_or_else(|| {
        BuildError::WasmArtifactNotFound(format!(
            "No `.wasm` artifact found under target/wasm32-unknown-unknown/{} (or pass `--wasm <path>`)",
            profile_dir
        ))
    })
}
