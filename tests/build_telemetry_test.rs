use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use sharif_soroban_tools::build::{execute_build, BuildError, BuildOptions};
use sharif_soroban_tools::telemetry::{
    BuildTelemetryReport, FeeEstimationSource, DEFAULT_METRICS_FILENAME, WASM_PAGE_SIZE_BYTES,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_temp_dir(label: &str) -> PathBuf {
    let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sharif_soroban_telemetry_{}_{}_{}",
        label,
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn encode_u32_leb(mut value: u32, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn push_section(wasm: &mut Vec<u8>, section_id: u8, payload: &[u8]) {
    wasm.push(section_id);
    encode_u32_leb(payload.len() as u32, wasm);
    wasm.extend_from_slice(payload);
}

/// Deterministic Soroban-like reference contract WASM binary with exact, verifiable metrics:
/// - 1 imported host function (`env.storage_get`)
/// - 3 defined functions:
///   - `increment(n: i32) -> i32`: `local.get 0`, `i32.const 1`, `i32.add` (3 instructions, 0 branches)
///   - `bounded_add(a: i32, b: i32) -> i32`: `local.get 0`, `local.get 1`, `i32.add`, `local.tee 0`, `i32.const 100`, `i32.gt_s`, `if (i32)`, `i32.const 100`, `else`, `local.get 0`, `end` (11 instructions, 1 branch)
///   - internal helper `zero() -> i32`: `i32.const 0` (1 instruction, 0 branches)
/// - 2 exported functions (`increment`, `bounded_add`)
/// - 1 linear memory section: initial=4 pages (256 KiB), max=16 pages (1024 KiB)
/// - 1 data segment: 12 bytes (`"soroban_ref!"`)
/// - 2 custom sections: `"contractenvmetav0"`, `"contractspecv0"`
///
/// Total static instructions = 3 + 11 + 1 = 15, branch instructions = 1.
fn reference_contract_wasm() -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

    // Type section (id=1):
    // 0: (i32) -> (i32)
    // 1: (i32, i32) -> (i32)
    // 2: () -> (i32)
    let type_sec = vec![
        0x03,
        0x60, 0x01, 0x7f, 0x01, 0x7f,
        0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f,
        0x60, 0x00, 0x01, 0x7f,
    ];
    push_section(&mut wasm, 1, &type_sec);

    // Import section (id=2): env.storage_get (type 0) -> func idx 0
    let mut import_sec = vec![0x01];
    import_sec.push(3);
    import_sec.extend_from_slice(b"env");
    import_sec.push(11);
    import_sec.extend_from_slice(b"storage_get");
    import_sec.push(0x00);
    import_sec.push(0x00);
    push_section(&mut wasm, 2, &import_sec);

    // Function section (id=3): 3 defined functions (types 0, 1, 2) -> func indices 1, 2, 3
    let func_sec = vec![0x03, 0x00, 0x01, 0x02];
    push_section(&mut wasm, 3, &func_sec);

    // Memory section (id=5): 1 memory min=4, max=16
    let mem_sec = vec![0x01, 0x01, 0x04, 0x10];
    push_section(&mut wasm, 5, &mem_sec);

    // Export section (id=7): "increment" (func 1), "bounded_add" (func 2)
    let mut export_sec = vec![0x02];
    export_sec.push(9);
    export_sec.extend_from_slice(b"increment");
    export_sec.push(0x00);
    export_sec.push(0x01);
    export_sec.push(11);
    export_sec.extend_from_slice(b"bounded_add");
    export_sec.push(0x00);
    export_sec.push(0x02);
    push_section(&mut wasm, 7, &export_sec);

    // Code section (id=10):
    // Body 1: local.get 0, i32.const 1, i32.add, end
    let body1 = vec![0x00, 0x20, 0x00, 0x41, 0x01, 0x6a, 0x0b];
    // Body 2: local.get 0, local.get 1, i32.add, local.tee 0, i32.const 100 (SLEB 0xe4 0x00),
    //         i32.gt_s, if (i32), i32.const 100 (0xe4 0x00), else, local.get 0, end, end
    let body2 = vec![
        0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x22, 0x00, 0x41, 0xe4, 0x00, 0x4a, 0x04, 0x7f, 0x41,
        0xe4, 0x00, 0x05, 0x20, 0x00, 0x0b, 0x0b,
    ];
    // Body 3: i32.const 0, end
    let body3 = vec![0x00, 0x41, 0x00, 0x0b];

    let mut code_sec = vec![0x03];
    for body in [&body1, &body2, &body3] {
        encode_u32_leb(body.len() as u32, &mut code_sec);
        code_sec.extend_from_slice(body);
    }
    push_section(&mut wasm, 10, &code_sec);

    // Data section (id=11): 12 bytes
    let mut data_sec = vec![0x01, 0x00, 0x41, 0x00, 0x0b, 12];
    data_sec.extend_from_slice(b"soroban_ref!");
    push_section(&mut wasm, 11, &data_sec);

    // Custom sections (id=0)
    for name in ["contractenvmetav0", "contractspecv0"] {
        let mut custom = vec![name.len() as u8];
        custom.extend_from_slice(name.as_bytes());
        custom.extend_from_slice(&[0x00, 0x01]);
        push_section(&mut wasm, 0, &custom);
    }

    wasm
}

#[tokio::test]
async fn emits_accurate_metrics_file_and_tracks_history_across_builds() {
    let dir = fresh_temp_dir("reference_metrics");
    let wasm_bytes = reference_contract_wasm();
    let wasm_path = dir.join("counter_contract.wasm");
    fs::write(&wasm_path, &wasm_bytes).unwrap();

    let opts = BuildOptions {
        metrics: true,
        wasm: Some(wasm_path.clone()),
        project_root: Some(dir.clone()),
        ..Default::default()
    };

    // First build invocation
    let report1 = execute_build(&opts)
        .await
        .expect("build with --metrics should succeed")
        .expect("report should be returned");

    let metrics_file = dir.join(DEFAULT_METRICS_FILENAME);
    assert!(metrics_file.is_file(), ".soroban-metrics.json must be generated");

    let persisted: BuildTelemetryReport =
        serde_json::from_str(&fs::read_to_string(&metrics_file).unwrap())
            .expect("valid JSON report");

    assert_eq!(persisted.contract_name, "counter_contract");
    assert_eq!(persisted.metrics.wasm_size_bytes, wasm_bytes.len() as u64);
    assert_eq!(persisted.metrics.imported_function_count, 1);
    assert_eq!(persisted.metrics.function_count, 3);
    assert_eq!(persisted.metrics.exported_function_count, 2);
    assert_eq!(
        persisted.metrics.exported_functions,
        vec!["increment", "bounded_add"]
    );
    assert_eq!(persisted.metrics.instruction_count, 15);
    assert_eq!(persisted.metrics.branch_instruction_count, 1);
    assert_eq!(persisted.metrics.memory_section_count, 1);
    assert_eq!(persisted.metrics.total_initial_memory_pages, 4);
    assert_eq!(
        persisted.metrics.total_initial_memory_bytes,
        4 * WASM_PAGE_SIZE_BYTES
    );
    assert_eq!(persisted.metrics.data_section_bytes, 12);
    assert_eq!(
        persisted.metrics.custom_sections,
        vec!["contractenvmetav0", "contractspecv0"]
    );
    assert_eq!(
        persisted.metrics.fee_estimation_source,
        FeeEstimationSource::LocalHeuristic.to_string()
    );
    assert!(persisted.metrics.estimated_resource_fee_stroops > 0);
    assert!(persisted.thresholds.passed);
    assert_eq!(persisted.history.len(), 1);
    assert_eq!(report1.metrics, persisted.metrics);

    // Second build invocation should append to history
    let report2 = execute_build(&opts).await.unwrap().unwrap();
    assert_eq!(report2.history.len(), 2);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn uses_soroban_simulation_rpc_when_configured() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 8192];
        let n = socket.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]);
        assert!(req.contains("simulateTransaction"));

        let body = r#"{"jsonrpc":"2.0","id":1,"result":{"minResourceFee":"485200","cost":{"cpuInsns":"2150000","memBytes":"262144"}}}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(resp.as_bytes()).await.unwrap();
    });

    let dir = fresh_temp_dir("rpc_simulation");
    let wasm_path = dir.join("vault.wasm");
    fs::write(&wasm_path, reference_contract_wasm()).unwrap();

    let opts = BuildOptions {
        metrics: true,
        wasm: Some(wasm_path),
        project_root: Some(dir.clone()),
        rpc_url: Some(format!("http://{}", addr)),
        require_rpc: true,
        ..Default::default()
    };

    let report = execute_build(&opts).await.unwrap().unwrap();
    server.await.unwrap();

    assert_eq!(report.metrics.fee_estimation_source, "soroban-rpc");
    assert_eq!(report.metrics.estimated_resource_fee_stroops, 485_200);
    assert_eq!(report.metrics.estimated_resource_fee_xlm, 0.04852);
    assert_eq!(report.metrics.simulated_cpu_instructions, Some(2_150_000));
    assert_eq!(report.metrics.simulated_memory_bytes, Some(262_144));

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn fails_build_when_metrics_exceed_configured_thresholds() {
    let dir = fresh_temp_dir("threshold_fail");
    let wasm_path = dir.join("heavy_contract.wasm");
    fs::write(&wasm_path, reference_contract_wasm()).unwrap();

    // Auto-discovered project root threshold config with tight instruction & export caps
    let config_path = dir.join(".soroban-metrics.config.json");
    fs::write(
        &config_path,
        r#"{
            "thresholds": {
                "max_wasm_size_bytes": 10000,
                "max_instruction_count": 10,
                "max_exported_function_count": 1
            }
        }"#,
    )
    .unwrap();

    let opts = BuildOptions {
        metrics: true,
        wasm: Some(wasm_path),
        project_root: Some(dir.clone()),
        ..Default::default()
    };

    let err = execute_build(&opts)
        .await
        .expect_err("build must fail when thresholds are exceeded");

    match err {
        BuildError::ThresholdsExceeded { violations, report } => {
            assert!(!report.thresholds.passed);
            assert_eq!(violations.len(), 2);
            let names: Vec<&str> = violations.iter().map(|v| v.metric.as_str()).collect();
            assert_eq!(names, vec!["exported_function_count", "instruction_count"]);
        }
        other => panic!("Expected ThresholdsExceeded error, got: {}", other),
    }

    // Metrics file must still be written so CI can inspect/upload it as an artifact
    let metrics_file = dir.join(DEFAULT_METRICS_FILENAME);
    assert!(metrics_file.is_file());
    let persisted: BuildTelemetryReport =
        serde_json::from_str(&fs::read_to_string(&metrics_file).unwrap()).unwrap();
    assert!(!persisted.thresholds.passed);
    assert_eq!(persisted.thresholds.violations.len(), 2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_build_with_metrics_prints_table_and_enforces_ci_exit_codes() {
    let dir = fresh_temp_dir("cli_e2e");
    let wasm_path = dir.join("token.wasm");
    fs::write(&wasm_path, reference_contract_wasm()).unwrap();

    let pass_cfg = dir.join("pass.toml");
    fs::write(
        &pass_cfg,
        "[thresholds]\nmax_wasm_size_bytes = 65536\nmax_instruction_count = 100\nmax_memory_pages = 16\n",
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_sharif-soroban-tools");

    // 1. Passing run: exit 0, human-readable table on stdout, .soroban-metrics.json created
    let pass_out = Command::new(bin)
        .args([
            "build",
            "--metrics",
            "--wasm",
            wasm_path.to_str().unwrap(),
            "--project-root",
            dir.to_str().unwrap(),
            "--config",
            pass_cfg.to_str().unwrap(),
        ])
        .output()
        .expect("run sharif-soroban build");

    assert!(
        pass_out.status.success(),
        "expected exit 0, stderr: {}",
        String::from_utf8_lossy(&pass_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&pass_out.stdout);
    assert!(stdout.contains("Soroban Contract Build Telemetry"));
    assert!(stdout.contains("WASM Size"));
    assert!(stdout.contains("Exported Functions"));
    assert!(stdout.contains("Instruction Count"));
    assert!(stdout.contains("Est. Resource Fee"));
    assert!(stdout.contains("Threshold Check: PASSED"));
    assert!(dir.join(DEFAULT_METRICS_FILENAME).is_file());

    // 2. Failing run: exit non-zero when threshold exceeded
    let fail_cfg = dir.join("fail.toml");
    fs::write(&fail_cfg, "[thresholds]\nmax_wasm_size_bytes = 16\n").unwrap();

    let fail_out = Command::new(bin)
        .args([
            "build",
            "--metrics",
            "--wasm",
            wasm_path.to_str().unwrap(),
            "--project-root",
            dir.to_str().unwrap(),
            "--config",
            fail_cfg.to_str().unwrap(),
        ])
        .output()
        .expect("run sharif-soroban build (fail case)");

    assert!(
        !fail_out.status.success(),
        "expected non-zero exit code when threshold exceeded"
    );
    let fail_stdout = String::from_utf8_lossy(&fail_out.stdout);
    let fail_stderr = String::from_utf8_lossy(&fail_out.stderr);
    assert!(fail_stdout.contains("Threshold Check: FAILED"));
    assert!(fail_stderr.contains("exceeded"));

    let _ = fs::remove_dir_all(&dir);
}
