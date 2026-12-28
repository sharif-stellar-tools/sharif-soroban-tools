use std::fmt;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::wasm::WasmMetrics;

/// Number of stroops in 1 XLM.
pub const STROOPS_PER_XLM: f64 = 10_000_000.0;

/// Base Stellar transaction inclusion fee in stroops.
const BASE_INCLUSION_FEE_STROOPS: u64 = 100;

/// Indicates whether the resource fee came from a live Soroban RPC simulation
/// or the deterministic offline heuristic model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FeeEstimationSource {
    SorobanRpc,
    LocalHeuristic,
}

impl fmt::Display for FeeEstimationSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FeeEstimationSource::SorobanRpc => write!(f, "soroban-rpc"),
            FeeEstimationSource::LocalHeuristic => write!(f, "local-heuristic"),
        }
    }
}

/// Resource fee estimation output produced from Soroban RPC simulation or local fallback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceFeeEstimate {
    pub estimated_resource_fee_stroops: u64,
    pub estimated_resource_fee_xlm: f64,
    pub source: FeeEstimationSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpc_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simulated_cpu_instructions: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simulated_memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
}

/// Options controlling Soroban RPC resource fee estimation.
#[derive(Debug, Clone, Default)]
pub struct RpcFeeOptions {
    pub rpc_url: Option<String>,
    pub source_account: Option<String>,
    pub simulate_tx_xdr: Option<String>,
    pub require_rpc: bool,
    pub timeout_secs: u64,
}

/// Errors returned during Soroban RPC fee estimation.
#[derive(Debug)]
pub enum RpcEstimateError {
    InvalidSourceAccount(String),
    Http(String),
    RpcProtocol(String),
    SimulationFailed(String),
}

impl fmt::Display for RpcEstimateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RpcEstimateError::InvalidSourceAccount(msg) => {
                write!(f, "Invalid Stellar source account: {}", msg)
            }
            RpcEstimateError::Http(msg) => write!(f, "Soroban RPC HTTP error: {}", msg),
            RpcEstimateError::RpcProtocol(msg) => {
                write!(f, "Soroban RPC protocol error: {}", msg)
            }
            RpcEstimateError::SimulationFailed(msg) => {
                write!(f, "Soroban simulation failed: {}", msg)
            }
        }
    }
}

impl std::error::Error for RpcEstimateError {}

/// Estimate Soroban resource fees using simulation RPC when configured,
/// falling back to a deterministic offline heuristic when offline unless `require_rpc` is set.
pub async fn estimate_resource_fee(
    wasm_bytes: &[u8],
    metrics: &WasmMetrics,
    options: &RpcFeeOptions,
) -> Result<ResourceFeeEstimate, RpcEstimateError> {
    if let Some(ref rpc_url) = options.rpc_url {
        match simulate_via_soroban_rpc(rpc_url, wasm_bytes, options).await {
            Ok(estimate) => return Ok(estimate),
            Err(err) if options.require_rpc => return Err(err),
            Err(err) => {
                let mut fallback = estimate_local_resource_fee(metrics);
                fallback.rpc_url = Some(rpc_url.clone());
                fallback.fallback_reason = Some(err.to_string());
                return Ok(fallback);
            }
        }
    }

    if options.require_rpc {
        return Err(RpcEstimateError::RpcProtocol(
            "`--require-rpc` was specified, but no `--rpc-url` or `SOROBAN_RPC_URL` was provided"
                .to_string(),
        ));
    }

    Ok(estimate_local_resource_fee(metrics))
}

/// Compute a deterministic offline resource fee estimate (in stroops) based on Soroban's
/// fee components: ledger write bytes (WASM size), static instruction complexity, and
/// initial linear memory allocation.
pub fn estimate_local_resource_fee(metrics: &WasmMetrics) -> ResourceFeeEstimate {
    // Approximate Soroban fee components (stroops):
    // - Ledger write/upload fee: ~12 stroops per byte (~12,288 stroops / KiB)
    // - Instruction execution overhead: ~2 stroops per static instruction + 5 stroops per branch
    // - Memory allocation overhead: ~1,500 stroops per 64 KiB initial page
    // - Export table / entry-point dispatch overhead: ~250 stroops per exported function
    let write_fee = metrics.wasm_size_bytes.saturating_mul(12);
    let instruction_fee = metrics
        .instruction_count
        .saturating_mul(2)
        .saturating_add(metrics.branch_instruction_count.saturating_mul(5));
    let memory_fee = metrics.total_initial_memory_pages.saturating_mul(1_500);
    let export_fee = (metrics.exported_function_count as u64).saturating_mul(250);

    let total_stroops = BASE_INCLUSION_FEE_STROOPS
        .saturating_add(write_fee)
        .saturating_add(instruction_fee)
        .saturating_add(memory_fee)
        .saturating_add(export_fee);

    ResourceFeeEstimate {
        estimated_resource_fee_stroops: total_stroops,
        estimated_resource_fee_xlm: stroops_to_xlm(total_stroops),
        source: FeeEstimationSource::LocalHeuristic,
        rpc_url: None,
        simulated_cpu_instructions: None,
        simulated_memory_bytes: None,
        fallback_reason: None,
    }
}

/// Convert stroops to XLM rounded to 7 decimal places (Stellar's native precision).
pub fn stroops_to_xlm(stroops: u64) -> f64 {
    ((stroops as f64 / STROOPS_PER_XLM) * 10_000_000.0).round() / 10_000_000.0
}

/// Submit a `simulateTransaction` JSON-RPC 2.0 request to a Soroban RPC endpoint.
async fn simulate_via_soroban_rpc(
    rpc_url: &str,
    wasm_bytes: &[u8],
    options: &RpcFeeOptions,
) -> Result<ResourceFeeEstimate, RpcEstimateError> {
    let tx_xdr_b64 = match &options.simulate_tx_xdr {
        Some(custom_xdr) => custom_xdr.clone(),
        None => {
            let source_key = match &options.source_account {
                Some(addr) => decode_stellar_ed25519_public_key(addr)?,
                None => [0u8; 32],
            };
            let xdr_bytes = build_upload_wasm_tx_envelope_xdr(&source_key, wasm_bytes);
            BASE64_STANDARD.encode(&xdr_bytes)
        }
    };

    let timeout = Duration::from_secs(if options.timeout_secs == 0 {
        15
    } else {
        options.timeout_secs
    });

    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| RpcEstimateError::Http(e.to_string()))?;

    let payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "simulateTransaction",
        "params": {
            "transaction": tx_xdr_b64
        }
    });

    let response = client
        .post(rpc_url)
        .json(&payload)
        .send()
        .await
        .map_err(|e| RpcEstimateError::Http(e.to_string()))?;

    if !response.status().is_success() {
        return Err(RpcEstimateError::Http(format!(
            "HTTP {} from {}",
            response.status(),
            rpc_url
        )));
    }

    let body: Value = response
        .json()
        .await
        .map_err(|e| RpcEstimateError::RpcProtocol(format!("Invalid JSON response: {}", e)))?;

    parse_simulate_transaction_response(&body, rpc_url)
}

/// Parse a Soroban JSON-RPC `simulateTransaction` response body into a [`ResourceFeeEstimate`].
pub fn parse_simulate_transaction_response(
    body: &Value,
    rpc_url: &str,
) -> Result<ResourceFeeEstimate, RpcEstimateError> {
    if let Some(error_obj) = body.get("error") {
        let msg = error_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Unknown JSON-RPC error");
        return Err(RpcEstimateError::RpcProtocol(msg.to_string()));
    }

    let result = body.get("result").ok_or_else(|| {
        RpcEstimateError::RpcProtocol("Missing `result` field in JSON-RPC response".to_string())
    })?;

    if let Some(sim_err) = result.get("error").and_then(Value::as_str) {
        return Err(RpcEstimateError::SimulationFailed(sim_err.to_string()));
    }

    let min_resource_fee = parse_json_u64(result.get("minResourceFee")).ok_or_else(|| {
        RpcEstimateError::RpcProtocol(
            "Missing or invalid `result.minResourceFee` in simulation response".to_string(),
        )
    })?;

    let cost = result.get("cost");
    let simulated_cpu_instructions = cost.and_then(|c| parse_json_u64(c.get("cpuInsns")));
    let simulated_memory_bytes = cost.and_then(|c| parse_json_u64(c.get("memBytes")));

    Ok(ResourceFeeEstimate {
        estimated_resource_fee_stroops: min_resource_fee,
        estimated_resource_fee_xlm: stroops_to_xlm(min_resource_fee),
        source: FeeEstimationSource::SorobanRpc,
        rpc_url: Some(rpc_url.to_string()),
        simulated_cpu_instructions,
        simulated_memory_bytes,
        fallback_reason: None,
    })
}

fn parse_json_u64(val: Option<&Value>) -> Option<u64> {
    match val? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

/// Encode an unsigned Stellar `TransactionEnvelope` (XDR, `ENVELOPE_TYPE_TX` v1)
/// containing a single `InvokeHostFunction` (`HOST_FUNCTION_TYPE_UPLOAD_CONTRACT_WASM`)
/// operation suitable for Soroban RPC `simulateTransaction`.
pub fn build_upload_wasm_tx_envelope_xdr(source_ed25519: &[u8; 32], wasm_bytes: &[u8]) -> Vec<u8> {
    let mut xdr = Vec::with_capacity(128 + wasm_bytes.len());

    // EnvelopeType::ENVELOPE_TYPE_TX = 2
    xdr.extend_from_slice(&2i32.to_be_bytes());

    // TransactionV1Envelope.tx.sourceAccount = MuxedAccount::KEY_TYPE_ED25519 (0) + 32 bytes
    xdr.extend_from_slice(&0i32.to_be_bytes());
    xdr.extend_from_slice(source_ed25519);

    // Transaction.fee = 100 stroops
    xdr.extend_from_slice(&100u32.to_be_bytes());

    // Transaction.seqNum = 1
    xdr.extend_from_slice(&1i64.to_be_bytes());

    // Transaction.cond = Preconditions::PRECOND_NONE (0)
    xdr.extend_from_slice(&0i32.to_be_bytes());

    // Transaction.memo = Memo::MEMO_NONE (0)
    xdr.extend_from_slice(&0i32.to_be_bytes());

    // Transaction.operations length = 1
    xdr.extend_from_slice(&1u32.to_be_bytes());

    // Operation.sourceAccount = None (0)
    xdr.extend_from_slice(&0u32.to_be_bytes());

    // Operation.body = OperationType::INVOKE_HOST_FUNCTION (24)
    xdr.extend_from_slice(&24i32.to_be_bytes());

    // InvokeHostFunctionOp.hostFunction = HOST_FUNCTION_TYPE_UPLOAD_CONTRACT_WASM (2)
    xdr.extend_from_slice(&2i32.to_be_bytes());

    // opaque wasm<>: length (u32) + bytes + 0..3 padding bytes to 4-byte XDR boundary
    xdr.extend_from_slice(&(wasm_bytes.len() as u32).to_be_bytes());
    xdr.extend_from_slice(wasm_bytes);
    let pad = (4 - (wasm_bytes.len() % 4)) % 4;
    xdr.extend(std::iter::repeat_n(0u8, pad));

    // InvokeHostFunctionOp.auth length = 0
    xdr.extend_from_slice(&0u32.to_be_bytes());

    // Transaction.ext = 0 (V0)
    xdr.extend_from_slice(&0i32.to_be_bytes());

    // TransactionV1Envelope.signatures length = 0
    xdr.extend_from_slice(&0u32.to_be_bytes());

    xdr
}

/// Decode a Stellar StrKey Ed25519 public key (`G...`, 56 chars) into its raw 32-byte key.
pub fn decode_stellar_ed25519_public_key(address: &str) -> Result<[u8; 32], RpcEstimateError> {
    let trimmed = address.trim();
    if trimmed.len() != 56 || !trimmed.starts_with('G') {
        return Err(RpcEstimateError::InvalidSourceAccount(format!(
            "Expected 56-character Stellar G-address, got '{}'",
            trimmed
        )));
    }

    let decoded = base32_rfc4648_decode(trimmed).ok_or_else(|| {
        RpcEstimateError::InvalidSourceAccount("Invalid base32 characters in address".to_string())
    })?;

    if decoded.len() != 35 {
        return Err(RpcEstimateError::InvalidSourceAccount(format!(
            "Unexpected decoded StrKey length: {}",
            decoded.len()
        )));
    }

    // Version byte for Ed25519 public key ('G') is 6 << 3 = 48 (0x30)
    if decoded[0] != 0x30 {
        return Err(RpcEstimateError::InvalidSourceAccount(
            "Invalid StrKey version byte for Ed25519 public key".to_string(),
        ));
    }

    let expected_crc = crc16_xmodem(&decoded[..33]);
    let actual_crc = u16::from_le_bytes([decoded[33], decoded[34]]);
    if expected_crc != actual_crc {
        return Err(RpcEstimateError::InvalidSourceAccount(
            "StrKey CRC16 checksum mismatch".to_string(),
        ));
    }

    let mut key = [0u8; 32];
    key.copy_from_slice(&decoded[1..33]);
    Ok(key)
}

fn base32_rfc4648_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 5) / 8);
    let mut buffer: u32 = 0;
    let mut bits_left: u8 = 0;

    for ch in input.bytes() {
        let val = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'2'..=b'7' => (ch - b'2') + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | (val as u32);
        bits_left += 5;
        if bits_left >= 8 {
            bits_left -= 8;
            out.push(((buffer >> bits_left) & 0xff) as u8);
        }
    }

    Some(out)
}

fn crc16_xmodem(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0x0000;
    for &b in bytes {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::wasm::parse_wasm_bytes;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn encodes_upload_wasm_tx_envelope_xdr_with_padding() {
        let wasm = [0x00, 0x61, 0x73, 0x6d, 0x01]; // 5 bytes -> needs 3 padding bytes
        let xdr = build_upload_wasm_tx_envelope_xdr(&[7u8; 32], &wasm);

        assert_eq!(xdr.len() % 4, 0, "XDR payload must be 4-byte aligned");
        // Starts with EnvelopeType::ENVELOPE_TYPE_TX (2)
        assert_eq!(&xdr[0..4], &2i32.to_be_bytes());
        // Source key follows KEY_TYPE_ED25519 (0)
        assert_eq!(&xdr[4..8], &0i32.to_be_bytes());
        assert_eq!(&xdr[8..40], &[7u8; 32]);
    }

    #[test]
    fn decodes_valid_stellar_g_address() {
        // Known Stellar zero Ed25519 public key address: GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF
        let addr = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";
        let key = decode_stellar_ed25519_public_key(addr).expect("valid zero G-address");
        assert_eq!(key, [0u8; 32]);
    }

    #[test]
    fn rejects_invalid_stellar_address_checksum() {
        let bad = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHA";
        assert!(decode_stellar_ed25519_public_key(bad).is_err());
    }

    #[test]
    fn parses_soroban_rpc_simulation_response() {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "minResourceFee": "245890",
                "cost": {
                    "cpuInsns": "1482000",
                    "memBytes": "524288"
                }
            }
        });

        let estimate =
            parse_simulate_transaction_response(&body, "https://soroban-testnet.stellar.org")
                .expect("valid simulation response");

        assert_eq!(estimate.estimated_resource_fee_stroops, 245_890);
        assert_eq!(estimate.estimated_resource_fee_xlm, 0.024589);
        assert_eq!(estimate.source, FeeEstimationSource::SorobanRpc);
        assert_eq!(estimate.simulated_cpu_instructions, Some(1_482_000));
        assert_eq!(estimate.simulated_memory_bytes, Some(524_288));
    }

    #[tokio::test]
    async fn queries_mock_soroban_rpc_endpoint() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]);
            assert!(req_text.contains("\"method\":\"simulateTransaction\""));

            let json_body = r#"{"jsonrpc":"2.0","id":1,"result":{"minResourceFee":"312500","cost":{"cpuInsns":"950000","memBytes":"131072"}}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                json_body.len(),
                json_body
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
        });

        let wasm = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        let metrics = parse_wasm_bytes(&wasm).unwrap();
        let opts = RpcFeeOptions {
            rpc_url: Some(format!("http://{}", addr)),
            require_rpc: true,
            ..Default::default()
        };

        let estimate = estimate_resource_fee(&wasm, &metrics, &opts)
            .await
            .expect("mock RPC simulation should succeed");

        server.await.unwrap();
        assert_eq!(estimate.source, FeeEstimationSource::SorobanRpc);
        assert_eq!(estimate.estimated_resource_fee_stroops, 312_500);
        assert_eq!(estimate.simulated_cpu_instructions, Some(950_000));
        assert_eq!(estimate.simulated_memory_bytes, Some(131_072));
    }
}
