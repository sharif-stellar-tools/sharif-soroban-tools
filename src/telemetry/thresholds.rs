use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::rpc::ResourceFeeEstimate;
use super::wasm::WasmMetrics;

/// Default config filenames searched in the project root when `--config` is not explicitly provided.
pub const DEFAULT_CONFIG_FILENAMES: &[&str] = &[
    ".soroban-metrics.config.json",
    "soroban-metrics.config.json",
    ".soroban-metrics.toml",
    "soroban-metrics.toml",
];

/// Errors while loading or parsing a threshold configuration file.
#[derive(Debug)]
pub enum ConfigError {
    Io {
        path: String,
        source: std::io::Error,
    },
    Parse {
        path: String,
        message: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io { path, source } => {
                write!(f, "Failed to read threshold config '{}': {}", path, source)
            }
            ConfigError::Parse { path, message } => {
                write!(
                    f,
                    "Failed to parse threshold config '{}': {}",
                    path, message
                )
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// Configurable upper bounds for contract build telemetry metrics.
/// Exceeding any configured threshold causes the build command to fail (non-zero exit code).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThresholdsConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_wasm_size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_function_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_exported_function_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_instruction_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_branch_instruction_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_memory_sections: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_memory_pages: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_estimated_resource_fee_stroops: Option<u64>,
}

impl ThresholdsConfig {
    /// Returns `true` if at least one threshold limit is configured.
    pub fn has_any(&self) -> bool {
        self.max_wasm_size_bytes.is_some()
            || self.max_function_count.is_some()
            || self.max_exported_function_count.is_some()
            || self.max_instruction_count.is_some()
            || self.max_branch_instruction_count.is_some()
            || self.max_memory_sections.is_some()
            || self.max_memory_pages.is_some()
            || self.max_estimated_resource_fee_stroops.is_some()
    }
}

/// Wrapper supporting either `{ "thresholds": { ... } }` or flat top-level keys.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawMetricsConfig {
    Nested { thresholds: ThresholdsConfig },
    Flat(ThresholdsConfig),
}

/// Represents a single threshold rule violated by the build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThresholdViolation {
    pub metric: String,
    pub actual: u64,
    pub limit: u64,
    pub message: String,
}

/// Result of evaluating all configured thresholds against a build's metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThresholdReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    pub configured_thresholds: ThresholdsConfig,
    pub passed: bool,
    pub violations: Vec<ThresholdViolation>,
}

/// Discover a default config file in `project_root` if one exists.
pub fn discover_config_path(project_root: &Path) -> Option<PathBuf> {
    for filename in DEFAULT_CONFIG_FILENAMES {
        let candidate = project_root.join(filename);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Load a threshold config from an explicit path or auto-discover one in `project_root`.
pub fn load_thresholds_config(
    explicit_path: Option<&Path>,
    project_root: &Path,
) -> Result<(Option<PathBuf>, ThresholdsConfig), ConfigError> {
    let resolved = match explicit_path {
        Some(path) => Some(path.to_path_buf()),
        None => discover_config_path(project_root),
    };

    let Some(path) = resolved else {
        return Ok((None, ThresholdsConfig::default()));
    };

    let content = fs::read_to_string(&path).map_err(|source| ConfigError::Io {
        path: path.display().to_string(),
        source,
    })?;

    let is_toml = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("toml"))
        .unwrap_or(false);

    let parsed: RawMetricsConfig = if is_toml {
        toml::from_str(&content).map_err(|e| ConfigError::Parse {
            path: path.display().to_string(),
            message: e.to_string(),
        })?
    } else {
        serde_json::from_str(&content).map_err(|e| ConfigError::Parse {
            path: path.display().to_string(),
            message: e.to_string(),
        })?
    };

    let config = match parsed {
        RawMetricsConfig::Nested { thresholds } => thresholds,
        RawMetricsConfig::Flat(thresholds) => thresholds,
    };

    Ok((Some(path), config))
}

/// Evaluate all configured thresholds against the extracted WASM and fee metrics.
pub fn evaluate_thresholds(
    wasm: &WasmMetrics,
    fee: &ResourceFeeEstimate,
    config: &ThresholdsConfig,
    config_path: Option<String>,
) -> ThresholdReport {
    let mut violations = Vec::new();

    if let Some(limit) = config.max_wasm_size_bytes {
        if wasm.wasm_size_bytes > limit {
            violations.push(ThresholdViolation {
                metric: "wasm_size_bytes".to_string(),
                actual: wasm.wasm_size_bytes,
                limit,
                message: format!(
                    "WASM size ({} bytes) exceeds configured threshold ({} bytes)",
                    wasm.wasm_size_bytes, limit
                ),
            });
        }
    }

    if let Some(limit) = config.max_function_count {
        if wasm.function_count > limit {
            violations.push(ThresholdViolation {
                metric: "function_count".to_string(),
                actual: wasm.function_count as u64,
                limit: limit as u64,
                message: format!(
                    "Function count ({}) exceeds configured threshold ({})",
                    wasm.function_count, limit
                ),
            });
        }
    }

    if let Some(limit) = config.max_exported_function_count {
        if wasm.exported_function_count > limit {
            violations.push(ThresholdViolation {
                metric: "exported_function_count".to_string(),
                actual: wasm.exported_function_count as u64,
                limit: limit as u64,
                message: format!(
                    "Exported function count ({}) exceeds configured threshold ({})",
                    wasm.exported_function_count, limit
                ),
            });
        }
    }

    if let Some(limit) = config.max_instruction_count {
        if wasm.instruction_count > limit {
            violations.push(ThresholdViolation {
                metric: "instruction_count".to_string(),
                actual: wasm.instruction_count,
                limit,
                message: format!(
                    "Instruction count ({}) exceeds configured threshold ({})",
                    wasm.instruction_count, limit
                ),
            });
        }
    }

    if let Some(limit) = config.max_branch_instruction_count {
        if wasm.branch_instruction_count > limit {
            violations.push(ThresholdViolation {
                metric: "branch_instruction_count".to_string(),
                actual: wasm.branch_instruction_count,
                limit,
                message: format!(
                    "Branch instruction count ({}) exceeds configured threshold ({})",
                    wasm.branch_instruction_count, limit
                ),
            });
        }
    }

    if let Some(limit) = config.max_memory_sections {
        if wasm.memory_section_count > limit {
            violations.push(ThresholdViolation {
                metric: "memory_section_count".to_string(),
                actual: wasm.memory_section_count as u64,
                limit: limit as u64,
                message: format!(
                    "Memory section count ({}) exceeds configured threshold ({})",
                    wasm.memory_section_count, limit
                ),
            });
        }
    }

    if let Some(limit) = config.max_memory_pages {
        if wasm.total_initial_memory_pages > limit {
            violations.push(ThresholdViolation {
                metric: "total_initial_memory_pages".to_string(),
                actual: wasm.total_initial_memory_pages,
                limit,
                message: format!(
                    "Initial memory pages ({}) exceeds configured threshold ({})",
                    wasm.total_initial_memory_pages, limit
                ),
            });
        }
    }

    if let Some(limit) = config.max_estimated_resource_fee_stroops {
        if fee.estimated_resource_fee_stroops > limit {
            violations.push(ThresholdViolation {
                metric: "estimated_resource_fee_stroops".to_string(),
                actual: fee.estimated_resource_fee_stroops,
                limit,
                message: format!(
                    "Estimated resource fee ({} stroops) exceeds configured threshold ({} stroops)",
                    fee.estimated_resource_fee_stroops, limit
                ),
            });
        }
    }

    let passed = violations.is_empty();
    ThresholdReport {
        config_path,
        configured_thresholds: config.clone(),
        passed,
        violations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::rpc::estimate_local_resource_fee;
    use crate::telemetry::wasm::parse_wasm_bytes;

    fn sample_metrics() -> (WasmMetrics, ResourceFeeEstimate) {
        let minimal = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        let mut wasm = parse_wasm_bytes(&minimal).unwrap();
        wasm.wasm_size_bytes = 50_000;
        wasm.function_count = 40;
        wasm.exported_function_count = 12;
        wasm.instruction_count = 10_000;
        wasm.branch_instruction_count = 400;
        wasm.memory_section_count = 1;
        wasm.total_initial_memory_pages = 16;
        let fee = estimate_local_resource_fee(&wasm);
        (wasm, fee)
    }

    #[test]
    fn passes_when_all_metrics_within_limits() {
        let (wasm, fee) = sample_metrics();
        let cfg = ThresholdsConfig {
            max_wasm_size_bytes: Some(65_536),
            max_function_count: Some(100),
            max_exported_function_count: Some(20),
            max_instruction_count: Some(25_000),
            max_branch_instruction_count: Some(1_000),
            max_memory_sections: Some(1),
            max_memory_pages: Some(16),
            max_estimated_resource_fee_stroops: Some(2_000_000),
        };

        let report = evaluate_thresholds(&wasm, &fee, &cfg, None);
        assert!(report.passed);
        assert!(report.violations.is_empty());
    }

    #[test]
    fn detects_multiple_threshold_violations() {
        let (wasm, fee) = sample_metrics();
        let cfg = ThresholdsConfig {
            max_wasm_size_bytes: Some(32_768),
            max_instruction_count: Some(5_000),
            max_estimated_resource_fee_stroops: Some(1_000),
            ..Default::default()
        };

        let report = evaluate_thresholds(&wasm, &fee, &cfg, None);
        assert!(!report.passed);
        assert_eq!(report.violations.len(), 3);
        let violated_names: Vec<&str> = report.violations.iter().map(|v| v.metric.as_str()).collect();
        assert_eq!(
            violated_names,
            vec![
                "wasm_size_bytes",
                "instruction_count",
                "estimated_resource_fee_stroops"
            ]
        );
    }

    #[test]
    fn loads_nested_json_and_toml_configs() {
        let dir = std::env::temp_dir().join(format!(
            "sharif_soroban_cfg_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let json_path = dir.join(".soroban-metrics.config.json");
        fs::write(
            &json_path,
            r#"{"thresholds":{"max_wasm_size_bytes":65536,"max_instruction_count":10000}}"#,
        )
        .unwrap();

        let (found_path, cfg) = load_thresholds_config(None, &dir).unwrap();
        assert_eq!(found_path, Some(json_path));
        assert_eq!(cfg.max_wasm_size_bytes, Some(65_536));
        assert_eq!(cfg.max_instruction_count, Some(10_000));

        let toml_path = dir.join("custom.toml");
        fs::write(
            &toml_path,
            "[thresholds]\nmax_exported_function_count = 15\nmax_memory_pages = 8\n",
        )
        .unwrap();

        let (_, toml_cfg) = load_thresholds_config(Some(&toml_path), &dir).unwrap();
        assert_eq!(toml_cfg.max_exported_function_count, Some(15));
        assert_eq!(toml_cfg.max_memory_pages, Some(8));

        let _ = fs::remove_dir_all(&dir);
    }
}
