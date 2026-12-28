use std::fmt;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use wasmparser::{ExternalKind, MemoryType, Operator, Parser, Payload, TypeRef};

/// Standard WebAssembly linear memory page size (64 KiB).
pub const WASM_PAGE_SIZE_BYTES: u64 = 65_536;

/// Errors that can occur while reading or parsing a compiled WASM binary.
#[derive(Debug)]
pub enum WasmParseError {
    Io {
        path: String,
        source: std::io::Error,
    },
    InvalidBinary(String),
}

impl fmt::Display for WasmParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WasmParseError::Io { path, source } => {
                write!(f, "Failed to read WASM file '{}': {}", path, source)
            }
            WasmParseError::InvalidBinary(msg) => {
                write!(f, "Invalid WebAssembly binary: {}", msg)
            }
        }
    }
}

impl std::error::Error for WasmParseError {}

/// Metadata describing a single linear memory section declared or imported by a WASM module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySectionInfo {
    pub index: usize,
    pub initial_pages: u64,
    pub maximum_pages: Option<u64>,
    pub initial_bytes: u64,
    pub maximum_bytes: Option<u64>,
    pub memory64: bool,
    pub shared: bool,
    pub imported: bool,
}

impl MemorySectionInfo {
    fn from_memory_type(index: usize, mem: MemoryType, imported: bool) -> Self {
        let initial_pages = mem.initial;
        let maximum_pages = mem.maximum;
        Self {
            index,
            initial_pages,
            maximum_pages,
            initial_bytes: initial_pages.saturating_mul(WASM_PAGE_SIZE_BYTES),
            maximum_bytes: maximum_pages.map(|m| m.saturating_mul(WASM_PAGE_SIZE_BYTES)),
            memory64: mem.memory64,
            shared: mem.shared,
            imported,
        }
    }
}

/// Static complexity and footprint metrics extracted from a compiled WASM binary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WasmMetrics {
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
}

/// Read a `.wasm` file from disk and extract static complexity metrics.
pub fn parse_wasm_file(path: &Path) -> Result<WasmMetrics, WasmParseError> {
    let bytes = fs::read(path).map_err(|source| WasmParseError::Io {
        path: path.display().to_string(),
        source,
    })?;
    parse_wasm_bytes(&bytes)
}

/// Parse raw WebAssembly binary bytes and extract static complexity metrics.
///
/// Instruction counting counts every WebAssembly operator inside defined function
/// bodies, excluding only the implicit function-closing `end` delimiter at block depth 0.
pub fn parse_wasm_bytes(bytes: &[u8]) -> Result<WasmMetrics, WasmParseError> {
    if bytes.len() < 8 || &bytes[..4] != b"\0asm" {
        return Err(WasmParseError::InvalidBinary(
            "Missing WebAssembly magic header (`\\0asm`) or truncated module".to_string(),
        ));
    }

    let wasm_size_bytes = bytes.len() as u64;
    let wasm_size_kb = ((wasm_size_bytes as f64 / 1024.0) * 100.0).round() / 100.0;

    let mut function_count: u32 = 0;
    let mut code_body_count: u32 = 0;
    let mut imported_function_count: u32 = 0;
    let mut exported_functions: Vec<String> = Vec::new();
    let mut instruction_count: u64 = 0;
    let mut branch_instruction_count: u64 = 0;
    let mut memory_sections: Vec<MemorySectionInfo> = Vec::new();
    let mut data_section_bytes: u64 = 0;
    let mut custom_sections: Vec<String> = Vec::new();

    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.map_err(|e| WasmParseError::InvalidBinary(e.to_string()))?;

        match payload {
            Payload::ImportSection(reader) => {
                for import in reader {
                    let import =
                        import.map_err(|e| WasmParseError::InvalidBinary(e.to_string()))?;
                    match import.ty {
                        TypeRef::Func(_) => imported_function_count += 1,
                        TypeRef::Memory(mem) => {
                            let idx = memory_sections.len();
                            memory_sections.push(MemorySectionInfo::from_memory_type(
                                idx, mem, true,
                            ));
                        }
                        _ => {}
                    }
                }
            }
            Payload::FunctionSection(reader) => {
                function_count = function_count.saturating_add(reader.count());
            }
            Payload::MemorySection(reader) => {
                for mem in reader {
                    let mem = mem.map_err(|e| WasmParseError::InvalidBinary(e.to_string()))?;
                    let idx = memory_sections.len();
                    memory_sections.push(MemorySectionInfo::from_memory_type(idx, mem, false));
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export =
                        export.map_err(|e| WasmParseError::InvalidBinary(e.to_string()))?;
                    if export.kind == ExternalKind::Func {
                        exported_functions.push(export.name.to_string());
                    }
                }
            }
            Payload::DataSection(reader) => {
                for data in reader {
                    let data = data.map_err(|e| WasmParseError::InvalidBinary(e.to_string()))?;
                    data_section_bytes = data_section_bytes.saturating_add(data.data.len() as u64);
                }
            }
            Payload::CustomSection(reader) => {
                let name = reader.name().to_string();
                if !name.is_empty() {
                    custom_sections.push(name);
                }
            }
            Payload::CodeSectionEntry(body) => {
                code_body_count += 1;
                let mut ops = body
                    .get_operators_reader()
                    .map_err(|e| WasmParseError::InvalidBinary(e.to_string()))?;
                let mut block_depth: usize = 0;

                while !ops.eof() {
                    let op = ops
                        .read()
                        .map_err(|e| WasmParseError::InvalidBinary(e.to_string()))?;

                    match op {
                        Operator::End => {
                            if block_depth == 0 {
                                // Function body terminator; not counted as an executable instruction.
                                continue;
                            }
                            block_depth -= 1;
                            instruction_count += 1;
                        }
                        Operator::Block { .. } | Operator::Try { .. } => {
                            block_depth += 1;
                            instruction_count += 1;
                        }
                        Operator::Loop { .. } | Operator::If { .. } => {
                            block_depth += 1;
                            instruction_count += 1;
                            branch_instruction_count += 1;
                        }
                        Operator::Br { .. } | Operator::BrIf { .. } | Operator::BrTable { .. } => {
                            instruction_count += 1;
                            branch_instruction_count += 1;
                        }
                        _ => {
                            instruction_count += 1;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if function_count == 0 && code_body_count > 0 {
        function_count = code_body_count;
    }

    let exported_function_count = exported_functions.len() as u32;
    let memory_section_count = memory_sections.len();
    let total_initial_memory_pages: u64 = memory_sections
        .iter()
        .map(|m| m.initial_pages)
        .fold(0u64, u64::saturating_add);
    let total_initial_memory_bytes =
        total_initial_memory_pages.saturating_mul(WASM_PAGE_SIZE_BYTES);

    Ok(WasmMetrics {
        wasm_size_bytes,
        wasm_size_kb,
        function_count,
        imported_function_count,
        exported_function_count,
        exported_functions,
        instruction_count,
        branch_instruction_count,
        memory_section_count,
        memory_sections,
        total_initial_memory_pages,
        total_initial_memory_bytes,
        data_section_bytes,
        custom_sections,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper to encode an unsigned LEB128 integer.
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

    /// Helper to wrap a section payload with its section ID and LEB128 byte length.
    fn push_section(wasm: &mut Vec<u8>, section_id: u8, payload: &[u8]) {
        wasm.push(section_id);
        encode_u32_leb(payload.len() as u32, wasm);
        wasm.extend_from_slice(payload);
    }

    /// Build a deterministic reference WebAssembly module with known exact metrics:
    /// - 1 imported function (`env.host_log`)
    /// - 2 defined functions:
    ///   - `add(a: i32, b: i32) -> i32`: `local.get 0`, `local.get 1`, `i32.add` (3 instructions, 0 branches)
    ///   - `clamp_positive(x: i32) -> i32`: `local.get 0`, `i32.const 0`, `i32.gt_s`, `if (result i32)`, `local.get 0`, `else`, `i32.const 0`, `end` (8 instructions, 1 branch)
    /// - 2 exported functions (`add`, `clamp_positive`)
    /// - 1 memory section: initial=2 pages, max=16 pages
    /// - 1 data segment of 5 bytes (`"hello"`)
    /// - 1 custom section named `"contractspecv0"`
    pub(crate) fn build_reference_wasm() -> Vec<u8> {
        let mut wasm = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

        // Type section (id=1):
        // type 0: (i32) -> ()
        // type 1: (i32, i32) -> (i32)
        // type 2: (i32) -> (i32)
        let type_sec = vec![
            0x03, // 3 types
            0x60, 0x01, 0x7f, 0x00, // func (i32) -> ()
            0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f, // func (i32, i32) -> (i32)
            0x60, 0x01, 0x7f, 0x01, 0x7f, // func (i32) -> (i32)
        ];
        push_section(&mut wasm, 1, &type_sec);

        // Import section (id=2): 1 imported function env.host_log (type 0)
        let mut import_sec = vec![0x01]; // 1 import
        import_sec.push(3);
        import_sec.extend_from_slice(b"env");
        import_sec.push(8);
        import_sec.extend_from_slice(b"host_log");
        import_sec.push(0x00); // func kind
        import_sec.push(0x00); // type index 0
        push_section(&mut wasm, 2, &import_sec);

        // Function section (id=3): 2 defined functions (types 1 and 2)
        let func_sec = vec![0x02, 0x01, 0x02];
        push_section(&mut wasm, 3, &func_sec);

        // Memory section (id=5): 1 memory with min=2, max=16
        let mem_sec = vec![0x01, 0x01, 0x02, 0x10];
        push_section(&mut wasm, 5, &mem_sec);

        // Export section (id=7): export "add" (func idx 1) and "clamp_positive" (func idx 2)
        let mut export_sec = vec![0x02];
        export_sec.push(3);
        export_sec.extend_from_slice(b"add");
        export_sec.push(0x00); // func
        export_sec.push(0x01); // func index 1 (0 is imported)
        export_sec.push(14);
        export_sec.extend_from_slice(b"clamp_positive");
        export_sec.push(0x00); // func
        export_sec.push(0x02); // func index 2
        push_section(&mut wasm, 7, &export_sec);

        // Code section (id=10): 2 function bodies
        // Body 1 (`add`): 0 locals, local.get 0, local.get 1, i32.add, end
        let body1 = vec![0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b];
        // Body 2 (`clamp_positive`): 0 locals, local.get 0, i32.const 0, i32.gt_s, if (i32), local.get 0, else, i32.const 0, end, end
        let body2 = vec![
            0x00, 0x20, 0x00, 0x41, 0x00, 0x4a, 0x04, 0x7f, 0x20, 0x00, 0x05, 0x41, 0x00, 0x0b,
            0x0b,
        ];
        let mut code_sec = vec![0x02];
        encode_u32_leb(body1.len() as u32, &mut code_sec);
        code_sec.extend_from_slice(&body1);
        encode_u32_leb(body2.len() as u32, &mut code_sec);
        code_sec.extend_from_slice(&body2);
        push_section(&mut wasm, 10, &code_sec);

        // Data section (id=11): 1 active data segment at offset 0 with "hello" (5 bytes)
        let mut data_sec = vec![0x01, 0x00, 0x41, 0x00, 0x0b, 0x05];
        data_sec.extend_from_slice(b"hello");
        push_section(&mut wasm, 11, &data_sec);

        // Custom section (id=0): "contractspecv0"
        let mut custom_sec = vec![14];
        custom_sec.extend_from_slice(b"contractspecv0");
        custom_sec.extend_from_slice(&[0x01, 0x02, 0x03]);
        push_section(&mut wasm, 0, &custom_sec);

        wasm
    }

    #[test]
    fn parses_minimal_wasm_module() {
        let minimal = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        let metrics = parse_wasm_bytes(&minimal).expect("valid minimal wasm");

        assert_eq!(metrics.wasm_size_bytes, 8);
        assert_eq!(metrics.function_count, 0);
        assert_eq!(metrics.imported_function_count, 0);
        assert_eq!(metrics.exported_function_count, 0);
        assert_eq!(metrics.instruction_count, 0);
        assert_eq!(metrics.branch_instruction_count, 0);
        assert_eq!(metrics.memory_section_count, 0);
        assert_eq!(metrics.total_initial_memory_pages, 0);
    }

    #[test]
    fn parses_reference_wasm_contract_accurately() {
        let wasm = build_reference_wasm();
        let metrics = parse_wasm_bytes(&wasm).expect("valid reference wasm");

        assert_eq!(metrics.wasm_size_bytes, wasm.len() as u64);
        assert_eq!(metrics.imported_function_count, 1);
        assert_eq!(metrics.function_count, 2);
        assert_eq!(metrics.exported_function_count, 2);
        assert_eq!(metrics.exported_functions, vec!["add", "clamp_positive"]);
        // body1: 3 instructions; body2: 8 instructions (local.get, i32.const, i32.gt_s, if, local.get, else, i32.const, end)
        assert_eq!(metrics.instruction_count, 11);
        assert_eq!(metrics.branch_instruction_count, 1);
        assert_eq!(metrics.memory_section_count, 1);
        assert_eq!(metrics.memory_sections[0].initial_pages, 2);
        assert_eq!(metrics.memory_sections[0].maximum_pages, Some(16));
        assert_eq!(metrics.memory_sections[0].initial_bytes, 2 * WASM_PAGE_SIZE_BYTES);
        assert_eq!(metrics.memory_sections[0].maximum_bytes, Some(16 * WASM_PAGE_SIZE_BYTES));
        assert!(!metrics.memory_sections[0].imported);
        assert_eq!(metrics.total_initial_memory_pages, 2);
        assert_eq!(metrics.data_section_bytes, 5);
        assert_eq!(metrics.custom_sections, vec!["contractspecv0"]);
    }

    #[test]
    fn rejects_invalid_wasm_bytes() {
        let err = parse_wasm_bytes(b"not a wasm file").unwrap_err();
        assert!(err.to_string().contains("Invalid WebAssembly binary"));
    }
}
