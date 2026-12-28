# Build Telemetry & Contract Complexity Metrics

`sharif-soroban build --metrics` parses compiled Soroban WebAssembly (`.wasm`) artifacts after each build, estimates Soroban resource fees via simulation RPC (with a deterministic offline heuristic fallback), persists structured telemetry to `.soroban-metrics.json` in the project root, prints a human-readable summary table to stdout, and optionally enforces CI budget thresholds.

---

## Quick Start

```bash
# Compile the contract in the current project and emit telemetry
sharif-soroban build --metrics

# Analyze a pre-built WASM artifact directly
sharif-soroban build --metrics --wasm target/wasm32-unknown-unknown/release/my_contract.wasm

# Query live Soroban RPC for exact simulation resource fees
sharif-soroban build --metrics \
  --wasm target/wasm32-unknown-unknown/release/my_contract.wasm \
  --rpc-url https://soroban-testnet.stellar.org

# Enforce thresholds from an explicit config file (exits non-zero on breach)
sharif-soroban build --metrics \
  --wasm target/wasm32-unknown-unknown/release/my_contract.wasm \
  --config .soroban-metrics.config.json
```

---

## Metrics Reference & Fee Impact

Every Soroban transaction pays a **base inclusion fee** plus a **resource fee** calculated from CPU instructions, linear memory consumption, ledger read/write bytes, and ledger entry rent. Below is each metric emitted by `sharif-soroban build --metrics` and how it affects fees and network acceptance.

| Metric (`metrics.*`) | Description | Impact on Soroban Resource Fees & Network Limits |
| --- | --- | --- |
| `wasm_size_bytes` / `wasm_size_kb` | Exact byte length of the compiled `.wasm` binary. | **Direct impact on deployment, ledger write, and rent fees.** Uploading contract bytecode writes `wasm_size_bytes` to ledger storage and charges ongoing archival rent proportional to bytecode size. Soroban networks enforce a hard max contract size limit (typically **64 KiB** on mainnet/testnet). Every invocation that loads the contract also incurs ledger read bytes proportional to WASM size. |
| `function_count` | Number of functions defined inside the WASM module (`Function` / `Code` sections). | **Indirect impact on instantiation CPU & memory.** Each defined function adds compilation/instantiation overhead in the Soroban VM (Wasmi) when the contract is loaded, increasing baseline CPU instructions per transaction. |
| `imported_function_count` | Number of host functions imported from the Soroban environment (`Import` section). | **Host-boundary call overhead.** Host functions (storage reads/writes, crypto, auth, events) are billed individually by the Soroban cost model. A high import count signals broad host surface area and higher runtime fee sensitivity. |
| `exported_function_count` & `exported_functions` | Count and names of exported contract functions (`Export` section, kind `Func`). | **ABI surface area & dispatch overhead.** Each exported entry point increases contract spec metadata (`contractspecv0`), export table size, and attack surface. Keeping internal helpers unexported reduces binary size and instantiation cost. |
| `instruction_count` | Total static WebAssembly operators across all defined function bodies (excluding each function's closing `end` delimiter). | **Primary proxy for CPU instruction budget.** Soroban meters every VM instruction executed during a call against the per-transaction CPU limit (e.g., 100M instructions). Higher static instruction counts correlate with higher execution CPU fees and larger bytecode. |
| `branch_instruction_count` | Count of control-flow branching operators (`if`, `br`, `br_if`, `br_table`, `loop`). | **Runtime CPU variance & loop amplification.** Loops and deeply nested branches amplify dynamic CPU instruction counts far beyond static code size, creating fee spikes or out-of-budget transaction failures under load. |
| `memory_section_count` & `memory_sections` | Number of linear memory sections and per-section initial/maximum page limits (1 WASM page = **64 KiB**). | **Direct impact on memory resource fee & instantiation.** Soroban charges for linear memory allocated when instantiating a contract (`initial_pages * 65,536` bytes). Oversized initial memory allocations consume the per-transaction memory budget even for lightweight read-only calls. |
| `total_initial_memory_pages` / `total_initial_memory_bytes` | Sum of initial linear memory pages (and bytes) across all memory sections. | **Baseline per-invocation memory footprint.** Reducing unnecessary static buffers or heap pre-allocation lowers this value and directly saves memory resource fees. |
| `data_section_bytes` | Total bytes stored in WASM `Data` segments (static strings, lookup tables, constants). | **Increases both WASM size and initialization CPU.** Active data segments must be copied into linear memory at instantiation time, adding to both bytecode storage rent and per-call startup cost. |
| `custom_sections` | Names of WASM custom sections (e.g., `contractspecv0`, `contractenvmetav0`). | **Storage & read-byte impact.** Required Soroban metadata sections are small, whereas unstripped debug sections (`name`, DWARF) bloat `wasm_size_bytes` and waste upload/rent fees. |
| `estimated_resource_fee_stroops` / `estimated_resource_fee_xlm` | Estimated Soroban resource fee in stroops (`1 XLM = 10,000,000 stroops`). | **End-to-end cost indicator.** Sourced directly from Soroban RPC `simulateTransaction` (`result.minResourceFee`) when `--rpc-url` / `SOROBAN_RPC_URL` is configured, or computed via the deterministic local heuristic when running offline (`fee_estimation_source: "local-heuristic"`). |
| `simulated_cpu_instructions` / `simulated_memory_bytes` | Exact CPU instructions and memory bytes returned by Soroban RPC simulation (`result.cost`), when available. | **Authoritative network metering.** Reflects the exact host + VM cost charged by the target Soroban network for uploading the compiled WASM binary. |

---

## Resource Fee Estimation Modes

1. **Live Soroban RPC Simulation (`soroban-rpc`)**:
   - Enabled when `--rpc-url <URL>` or the `SOROBAN_RPC_URL` environment variable is set.
   - Builds an unsigned Stellar `TransactionEnvelope` XDR containing `InvokeHostFunction(UploadContractWasm)` (or uses a custom XDR passed via `--simulate-tx`), submits a JSON-RPC 2.0 `simulateTransaction` request, and records `minResourceFee` along with `cost.cpuInsns` and `cost.memBytes` when returned.
   - Pass `--require-rpc` in CI if you want builds to fail rather than fall back when the RPC node is unreachable.
2. **Offline Local Heuristic (`local-heuristic`)**:
   - Used automatically when no RPC URL is configured (or when RPC is unreachable and `--require-rpc` is not set).
   - Computes a deterministic stroop estimate from base inclusion fee (`100` stroops), ledger write/upload cost (`12` stroops/byte), static instruction complexity (`2` stroops/instruction + `5` stroops/branch), initial memory pages (`1,500` stroops/page), and exported function dispatch (`250` stroops/export).

---

## Output Schema (`.soroban-metrics.json`)

Running `sharif-soroban build --metrics` writes `.soroban-metrics.json` to the project root (or the path passed to `--output`). Previous build snapshots are automatically preserved in `history` (up to 50 entries) so teams can track regressions over time, and stdout displays deltas against the previous run.

```json
{
  "schema_version": "1.0",
  "generated_at": "2026-12-27T09:00:00Z",
  "contract_name": "my_contract",
  "wasm_path": "target/wasm32-unknown-unknown/release/my_contract.wasm",
  "metrics": {
    "wasm_size_bytes": 18432,
    "wasm_size_kb": 18.0,
    "function_count": 42,
    "imported_function_count": 14,
    "exported_function_count": 6,
    "exported_functions": ["initialize", "deposit", "withdraw"],
    "instruction_count": 3210,
    "branch_instruction_count": 185,
    "memory_section_count": 1,
    "memory_sections": [
      {
        "index": 0,
        "initial_pages": 16,
        "maximum_pages": 16,
        "initial_bytes": 1048576,
        "maximum_bytes": 1048576,
        "memory64": false,
        "shared": false,
        "imported": false
      }
    ],
    "total_initial_memory_pages": 16,
    "total_initial_memory_bytes": 1048576,
    "data_section_bytes": 512,
    "custom_sections": ["contractenvmetav0", "contractspecv0"],
    "estimated_resource_fee_stroops": 254120,
    "estimated_resource_fee_xlm": 0.025412,
    "fee_estimation_source": "soroban-rpc",
    "simulated_cpu_instructions": 1482000,
    "simulated_memory_bytes": 524288
  },
  "thresholds": {
    "config_path": ".soroban-metrics.config.json",
    "configured_thresholds": {
      "max_wasm_size_bytes": 65536,
      "max_instruction_count": 50000
    },
    "passed": true,
    "violations": []
  },
  "history": [
    {
      "generated_at": "2026-12-27T09:00:00Z",
      "contract_name": "my_contract",
      "wasm_size_bytes": 18432,
      "function_count": 42,
      "exported_function_count": 6,
      "instruction_count": 3210,
      "total_initial_memory_pages": 16,
      "estimated_resource_fee_stroops": 254120,
      "thresholds_passed": true
    }
  ]
}
```

---

## Threshold Configuration & CI Gating

`sharif-soroban build --metrics` automatically discovers any of these config files in the project root (or uses `--config <path>`):

- `.soroban-metrics.config.json`
- `soroban-metrics.config.json`
- `.soroban-metrics.toml`
- `soroban-metrics.toml`

### JSON Example (`.soroban-metrics.config.json`)

```json
{
  "thresholds": {
    "max_wasm_size_bytes": 65536,
    "max_function_count": 150,
    "max_exported_function_count": 25,
    "max_instruction_count": 50000,
    "max_branch_instruction_count": 5000,
    "max_memory_sections": 1,
    "max_memory_pages": 16,
    "max_estimated_resource_fee_stroops": 1000000
  }
}
```

### TOML Example (`soroban-metrics.toml`)

```toml
[thresholds]
max_wasm_size_bytes = 65536
max_function_count = 150
max_exported_function_count = 25
max_instruction_count = 50000
max_branch_instruction_count = 5000
max_memory_sections = 1
max_memory_pages = 16
max_estimated_resource_fee_stroops = 1000000
```

All threshold keys are optional. When any configured metric exceeds its limit:
1. `.soroban-metrics.json` is still written with `"passed": false` and the full `violations` list for CI artifact inspection.
2. Each violation is highlighted as `FAIL` in stdout and printed to stderr.
3. The process exits with code `1`, failing the CI workflow.

### GitHub Actions Example

```yaml
- name: Build & Verify Soroban Contract Metrics
  run: |
    sharif-soroban build --metrics \
      --wasm target/wasm32-unknown-unknown/release/my_contract.wasm \
      --config .soroban-metrics.config.json \
      --rpc-url https://soroban-testnet.stellar.org
```

---

## Optimization Tips

- **Shrink WASM size**: Compile with `opt-level = "z"`, `lto = true`, `strip = "symbols"`, and run `stellar contract optimize` / `wasm-opt -Oz`.
- **Reduce instruction & branch density**: Avoid panicking string formatting (`format!`), flatten deeply nested conditionals, and cache repeated storage reads in local variables.
- **Keep memory lean**: Avoid large static byte arrays or unnecessary heap allocations that inflate initial memory pages and data segments.
