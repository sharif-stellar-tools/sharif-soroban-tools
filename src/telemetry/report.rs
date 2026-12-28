use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::rpc::ResourceFeeEstimate;
use super::thresholds::ThresholdReport;
use super::wasm::{MemorySectionInfo, WasmMetrics};

/// Default metrics filename written to the project root.
pub const DEFAULT_METRICS_FILENAME: &str = ".soroban-metrics.json";

/// Schema version embedded in `.soroban-metrics.json`.
pub const TELEMETRY_SCHEMA_VERSION: &str = "1.0";

/// Maximum number of historical build snapshots retained in `.soroban-metrics.json`.
pub const MAX_HISTORY_ENTRIES: usize = 50;

/// Combined WASM static metrics and Soroban resource fee estimation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContractMetrics {
    pub wasm_size_bytes: u64,
    pub wasm_size_kb: f64,
    pub function_count: u32,
    pub imported_function_count: u32,
    pub exported_function_count: u32,
    pub exported_functions: Vec<String>,
    pub instruction_count: u64,
    pub branch_instruction_count: u64,
    pub memory_section_count: usize,
    pub memory_sections: Vec<MemorySectionInfo>,
    pub total_initial_memory_pages: u64,
    pub total_initial_memory_bytes: u64,
    pub data_section_bytes: u64,
    pub custom_sections: Vec<String>,
    pub estimated_resource_fee_stroops: u64,
    pub estimated_resource_fee_xlm: f64,
    pub fee_estimation_source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpc_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simulated_cpu_instructions: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simulated_memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fee_fallback_reason: Option<String>,
}

impl ContractMetrics {
    pub fn from_parts(wasm: &WasmMetrics, fee: &ResourceFeeEstimate) -> Self {
        Self {
            wasm_size_bytes: wasm.wasm_size_bytes,
            wasm_size_kb: wasm.wasm_size_kb,
            function_count: wasm.function_count,
            imported_function_count: wasm.imported_function_count,
            exported_function_count: wasm.exported_function_count,
            exported_functions: wasm.exported_functions.clone(),
            instruction_count: wasm.instruction_count,
            branch_instruction_count: wasm.branch_instruction_count,
            memory_section_count: wasm.memory_section_count,
            memory_sections: wasm.memory_sections.clone(),
            total_initial_memory_pages: wasm.total_initial_memory_pages,
            total_initial_memory_bytes: wasm.total_initial_memory_bytes,
            data_section_bytes: wasm.data_section_bytes,
            custom_sections: wasm.custom_sections.clone(),
            estimated_resource_fee_stroops: fee.estimated_resource_fee_stroops,
            estimated_resource_fee_xlm: fee.estimated_resource_fee_xlm,
            fee_estimation_source: fee.source.to_string(),
            rpc_url: fee.rpc_url.clone(),
            simulated_cpu_instructions: fee.simulated_cpu_instructions,
            simulated_memory_bytes: fee.simulated_memory_bytes,
            fee_fallback_reason: fee.fallback_reason.clone(),
        }
    }
}

/// Compact build snapshot appended to `history` for tracking contract health over time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySnapshot {
    pub generated_at: String,
    pub contract_name: String,
    pub wasm_size_bytes: u64,
    pub function_count: u32,
    pub exported_function_count: u32,
    pub instruction_count: u64,
    pub total_initial_memory_pages: u64,
    pub estimated_resource_fee_stroops: u64,
    pub thresholds_passed: bool,
}

/// Full structured telemetry report written to `.soroban-metrics.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildTelemetryReport {
    pub schema_version: String,
    pub generated_at: String,
    pub contract_name: String,
    pub wasm_path: String,
    pub metrics: ContractMetrics,
    pub thresholds: ThresholdReport,
    pub history: Vec<HistorySnapshot>,
}

/// Load previous history entries from an existing `.soroban-metrics.json` file if present.
pub fn load_existing_history(metrics_path: &Path) -> Vec<HistorySnapshot> {
    let Ok(raw) = fs::read_to_string(metrics_path) else {
        return Vec::new();
    };
    let Ok(existing) = serde_json::from_str::<BuildTelemetryReport>(&raw) else {
        return Vec::new();
    };
    existing.history
}

/// Assemble a [`BuildTelemetryReport`] and append the new snapshot to `prior_history`.
pub fn build_telemetry_report(
    contract_name: String,
    wasm_path: String,
    wasm: &WasmMetrics,
    fee: &ResourceFeeEstimate,
    thresholds: ThresholdReport,
    mut prior_history: Vec<HistorySnapshot>,
) -> BuildTelemetryReport {
    let generated_at = current_utc_rfc3339();
    let metrics = ContractMetrics::from_parts(wasm, fee);

    let snapshot = HistorySnapshot {
        generated_at: generated_at.clone(),
        contract_name: contract_name.clone(),
        wasm_size_bytes: metrics.wasm_size_bytes,
        function_count: metrics.function_count,
        exported_function_count: metrics.exported_function_count,
        instruction_count: metrics.instruction_count,
        total_initial_memory_pages: metrics.total_initial_memory_pages,
        estimated_resource_fee_stroops: metrics.estimated_resource_fee_stroops,
        thresholds_passed: thresholds.passed,
    };

    prior_history.push(snapshot);
    if prior_history.len() > MAX_HISTORY_ENTRIES {
        let excess = prior_history.len() - MAX_HISTORY_ENTRIES;
        prior_history.drain(0..excess);
    }

    BuildTelemetryReport {
        schema_version: TELEMETRY_SCHEMA_VERSION.to_string(),
        generated_at,
        contract_name,
        wasm_path,
        metrics,
        thresholds,
        history: prior_history,
    }
}

/// Persist the telemetry report as pretty-printed JSON to `output_path`.
pub fn write_metrics_file(
    output_path: &Path,
    report: &BuildTelemetryReport,
) -> std::io::Result<()> {
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let json = serde_json::to_string_pretty(report)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    fs::write(output_path, format!("{}\n", json))
}

/// Format a human-readable stdout table summarizing build telemetry, deltas, and threshold checks.
pub fn format_metrics_table(
    report: &BuildTelemetryReport,
    previous: Option<&HistorySnapshot>,
    output_path: &Path,
) -> String {
    let m = &report.metrics;
    let cfg = &report.thresholds.configured_thresholds;

    let mut out = String::new();
    let divider = "+-------------------------------+----------------------+--------------+-------------------+--------+";
    let header_div = "+===============================+======================+==============+===================+========+";

    out.push_str("\nSoroban Contract Build Telemetry\n");
    out.push_str(&format!("  Contract : {}\n", report.contract_name));
    out.push_str(&format!("  Artifact : {}\n", report.wasm_path));
    out.push_str(&format!("  Metrics  : {}\n", output_path.display()));
    out.push_str(&format!("  Fee Src  : {}\n", m.fee_estimation_source));
    if let Some(ref reason) = m.fee_fallback_reason {
        out.push_str(&format!("  RPC Note : fallback used ({})\n", reason));
    }
    out.push('\n');

    out.push_str(divider);
    out.push('\n');
    out.push_str(&format!(
        "| {:<29} | {:>20} | {:>12} | {:>17} | {:^6} |\n",
        "Metric", "Value", "Delta", "Threshold", "Status"
    ));
    out.push_str(header_div);
    out.push('\n');

    let rows: Vec<(String, String, String, String, String)> = vec![
        (
            "WASM Size".to_string(),
            format!("{} B ({:.2} KB)", m.wasm_size_bytes, m.wasm_size_kb),
            format_delta(
                m.wasm_size_bytes,
                previous.map(|p| p.wasm_size_bytes),
                " B",
            ),
            format_limit(cfg.max_wasm_size_bytes, " B"),
            status_label(m.wasm_size_bytes, cfg.max_wasm_size_bytes),
        ),
        (
            "Defined Functions".to_string(),
            m.function_count.to_string(),
            format_delta(
                m.function_count as u64,
                previous.map(|p| p.function_count as u64),
                "",
            ),
            format_limit(cfg.max_function_count.map(u64::from), ""),
            status_label(m.function_count as u64, cfg.max_function_count.map(u64::from)),
        ),
        (
            "Imported Functions".to_string(),
            m.imported_function_count.to_string(),
            "-".to_string(),
            "-".to_string(),
            "-".to_string(),
        ),
        (
            "Exported Functions".to_string(),
            m.exported_function_count.to_string(),
            format_delta(
                m.exported_function_count as u64,
                previous.map(|p| p.exported_function_count as u64),
                "",
            ),
            format_limit(cfg.max_exported_function_count.map(u64::from), ""),
            status_label(
                m.exported_function_count as u64,
                cfg.max_exported_function_count.map(u64::from),
            ),
        ),
        (
            "Instruction Count".to_string(),
            m.instruction_count.to_string(),
            format_delta(
                m.instruction_count,
                previous.map(|p| p.instruction_count),
                "",
            ),
            format_limit(cfg.max_instruction_count, ""),
            status_label(m.instruction_count, cfg.max_instruction_count),
        ),
        (
            "Branch Instructions".to_string(),
            m.branch_instruction_count.to_string(),
            "-".to_string(),
            format_limit(cfg.max_branch_instruction_count, ""),
            status_label(m.branch_instruction_count, cfg.max_branch_instruction_count),
        ),
        (
            "Memory Sections".to_string(),
            m.memory_section_count.to_string(),
            "-".to_string(),
            format_limit(cfg.max_memory_sections.map(|v| v as u64), ""),
            status_label(
                m.memory_section_count as u64,
                cfg.max_memory_sections.map(|v| v as u64),
            ),
        ),
        (
            "Initial Memory Pages".to_string(),
            format!(
                "{} ({} KiB)",
                m.total_initial_memory_pages,
                m.total_initial_memory_bytes / 1024
            ),
            format_delta(
                m.total_initial_memory_pages,
                previous.map(|p| p.total_initial_memory_pages),
                " pg",
            ),
            format_limit(cfg.max_memory_pages, " pg"),
            status_label(m.total_initial_memory_pages, cfg.max_memory_pages),
        ),
        (
            "Data Section Bytes".to_string(),
            format!("{} B", m.data_section_bytes),
            "-".to_string(),
            "-".to_string(),
            "-".to_string(),
        ),
        (
            "Est. Resource Fee".to_string(),
            format!(
                "{} stroops",
                m.estimated_resource_fee_stroops
            ),
            format_delta(
                m.estimated_resource_fee_stroops,
                previous.map(|p| p.estimated_resource_fee_stroops),
                "",
            ),
            format_limit(cfg.max_estimated_resource_fee_stroops, " str"),
            status_label(
                m.estimated_resource_fee_stroops,
                cfg.max_estimated_resource_fee_stroops,
            ),
        ),
        (
            "Est. Resource Fee (XLM)".to_string(),
            format!("{:.7} XLM", m.estimated_resource_fee_xlm),
            "-".to_string(),
            "-".to_string(),
            "-".to_string(),
        ),
    ];

    for (name, val, delta, limit, status) in rows {
        out.push_str(&format!(
            "| {:<29} | {:>20} | {:>12} | {:>17} | {:^6} |\n",
            name, val, delta, limit, status
        ));
    }

    if let Some(cpu) = m.simulated_cpu_instructions {
        out.push_str(&format!(
            "| {:<29} | {:>20} | {:>12} | {:>17} | {:^6} |\n",
            "Simulated CPU Insns (RPC)", cpu, "-", "-", "-"
        ));
    }
    if let Some(mem) = m.simulated_memory_bytes {
        out.push_str(&format!(
            "| {:<29} | {:>20} | {:>12} | {:>17} | {:^6} |\n",
            "Simulated Memory (RPC)",
            format!("{} B", mem),
            "-",
            "-",
            "-"
        ));
    }

    out.push_str(divider);
    out.push('\n');

    if !m.memory_sections.is_empty() {
        out.push_str("\nMemory Sections:\n");
        for mem in &m.memory_sections {
            let max_str = match mem.maximum_pages {
                Some(max) => format!("{} pages ({} KiB)", max, mem.maximum_bytes.unwrap_or(0) / 1024),
                None => "unbounded".to_string(),
            };
            let origin = if mem.imported { "imported" } else { "defined" };
            out.push_str(&format!(
                "  [{}] {} | initial: {} pages ({} KiB) | max: {}\n",
                mem.index,
                origin,
                mem.initial_pages,
                mem.initial_bytes / 1024,
                max_str
            ));
        }
    }

    if !m.exported_functions.is_empty() {
        let preview_limit = 10;
        let preview: Vec<&str> = m
            .exported_functions
            .iter()
            .take(preview_limit)
            .map(String::as_str)
            .collect();
        let suffix = if m.exported_functions.len() > preview_limit {
            format!(" (+{} more)", m.exported_functions.len() - preview_limit)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "\nExported Functions ({}): {}{}\n",
            m.exported_function_count,
            preview.join(", "),
            suffix
        ));
    }

    if report.thresholds.configured_thresholds.has_any() {
        if report.thresholds.passed {
            out.push_str("\nThreshold Check: PASSED\n");
        } else {
            out.push_str("\nThreshold Check: FAILED\n");
            for v in &report.thresholds.violations {
                out.push_str(&format!("  [FAIL] {}\n", v.message));
            }
        }
    }

    out
}

fn format_delta(current: u64, previous: Option<u64>, unit: &str) -> String {
    let Some(prev) = previous else {
        return "-".to_string();
    };
    let diff = current as i128 - prev as i128;
    if diff == 0 {
        format!("0{}", unit)
    } else if diff > 0 {
        format!("+{}{}", diff, unit)
    } else {
        format!("{}{}", diff, unit)
    }
}

fn format_limit(limit: Option<u64>, unit: &str) -> String {
    match limit {
        Some(l) => format!("<= {}{}", l, unit),
        None => "-".to_string(),
    }
}

fn status_label(actual: u64, limit: Option<u64>) -> String {
    match limit {
        Some(l) if actual <= l => "PASS".to_string(),
        Some(_) => "FAIL".to_string(),
        None => "-".to_string(),
    }
}

/// Format current system time as an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn current_utc_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format_unix_timestamp_utc(secs)
}

/// Convert Unix epoch seconds to an ISO-8601 / RFC 3339 UTC string using Howard Hinnant's
/// proleptic Gregorian calendar algorithm.
pub fn format_unix_timestamp_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year, month, day, hour, minute, second
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_known_unix_timestamps_accurately() {
        assert_eq!(format_unix_timestamp_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_unix_timestamp_utc(1_700_000_000),
            "2023-11-14T22:13:20Z"
        );
    }

    #[test]
    fn formats_deltas_clearly() {
        assert_eq!(format_delta(100, None, " B"), "-");
        assert_eq!(format_delta(100, Some(100), " B"), "0 B");
        assert_eq!(format_delta(120, Some(100), " B"), "+20 B");
        assert_eq!(format_delta(80, Some(100), " B"), "-20 B");
    }
}
