//! Semantic-facts-go — parser-derived semantic facts for Go.
//!
//! Provides `semantic-facts@go/v1` by consuming:
//! - `parse.call-sites@go/v1`
//! - `parse.retrieval@go/v1`
//!
//! Request format from core (capability handle):
//! `[src_len u32][src][path_len u32][path][root_len u32][root]`

#![no_std]
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[cfg(target_arch = "wasm32")]
use basalt_plugin_sdk::facts::serialize_facts;
use basalt_plugin_sdk::facts::{IOKind, SemanticFact, SymbolKind};
use basalt_plugin_sdk::prelude::*;

basalt_plugin_meta! {
    name:              "semantic-facts-go",
    version:           env!("CARGO_PKG_VERSION"),
    hook_flags:        CAP_CAPABILITY_HANDLE | CAP_SEMANTIC_FACTS,
    provides:          "semantic-facts@go/v1",
    requires:          "parse.call-sites@go/v1\nparse.retrieval@go/v1",
    optional_requires: "",
    file_globs:        "**/*.go",
    activates_on:      "",
    activation_events: "",
}

// ── Capability handle ───────────────────────────────────────────────────────

#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn basalt_capability_handle(
    cap_ptr: *const u8,
    cap_len: usize,
    req_ptr: *const u8,
    req_len: usize,
) -> i64 {
    let _ = (cap_ptr, cap_len);
    if req_ptr.is_null() || req_len < 4 {
        return pack_empty();
    }
    let request = unsafe { core::slice::from_raw_parts(req_ptr, req_len) };
    let Some((src, path)) = parse_request(request) else {
        return pack_error(-1002);
    };
    if src.is_empty() {
        return pack_empty();
    }

    match derive_semantic_facts(src, path) {
        Ok(facts) => pack_success(facts),
        Err(code) => pack_error(code),
    }
}

/// Decode `[src_len][src][path_len][path][root_len][root]`.
fn parse_request(request: &[u8]) -> Option<(&[u8], &str)> {
    if request.len() < 4 {
        return None;
    }
    let src_len = u32::from_le_bytes([request[0], request[1], request[2], request[3]]) as usize;
    if request.len() < 4 + src_len {
        return None;
    }
    let src = &request[4..4 + src_len];

    let mut pos = 4 + src_len;
    let mut path = "";
    if request.len() >= pos + 4 {
        let len = u32::from_le_bytes([
            request[pos],
            request[pos + 1],
            request[pos + 2],
            request[pos + 3],
        ]) as usize;
        pos += 4;
        if request.len() >= pos + len {
            path = core::str::from_utf8(&request[pos..pos + len]).unwrap_or("");
        }
    }
    Some((src, path))
}

// ── Fact derivation ─────────────────────────────────────────────────────────

#[cfg(target_arch = "wasm32")]
fn derive_semantic_facts(src: &[u8], _path: &str) -> Result<Vec<u8>, i64> {
    let call_sites_raw = invoke_parse_call_sites(src).map_err(|_| -1003)?;
    let retrieval_raw = invoke_parse_retrieval(src).map_err(|_| -1003)?;

    let call_sites = decode_call_sites(&call_sites_raw);
    let retrieval = decode_retrieval(&retrieval_raw);
    let package = package_name(src);

    let mut facts: Vec<SemanticFact> = Vec::new();
    derive_declarations(&retrieval, &package, &mut facts);
    derive_call_edges(&call_sites, &mut facts);
    derive_imports(src, &mut facts);

    Ok(serialize_facts(&facts))
}

#[cfg(target_arch = "wasm32")]
fn invoke_parse_call_sites(src: &[u8]) -> Result<Vec<u8>, i64> {
    let mut request = Vec::with_capacity(4 + src.len() + 4);
    request.extend_from_slice(&(src.len() as u32).to_le_bytes());
    request.extend_from_slice(src);
    request.extend_from_slice(&16384u32.to_le_bytes());
    invoke_capability("parse.call-sites@go/v1", &request).map_err(|_| -1003)
}

#[cfg(target_arch = "wasm32")]
fn invoke_parse_retrieval(src: &[u8]) -> Result<Vec<u8>, i64> {
    let mut request = Vec::with_capacity(4 + src.len() + 4);
    request.extend_from_slice(&(src.len() as u32).to_le_bytes());
    request.extend_from_slice(src);
    request.extend_from_slice(&8192u32.to_le_bytes());
    invoke_capability("parse.retrieval@go/v1", &request).map_err(|_| -1003)
}

// ── Parser response decoding ────────────────────────────────────────────────

fn decode_call_sites(data: &[u8]) -> Vec<(u32, &str)> {
    language_core::facts_wire::decode_call_sites(data)
}

/// `(offset, length, label, kind)` from a 104-byte v1 retrieval record.
fn decode_retrieval(data: &[u8]) -> Vec<(u32, u32, &str, u8)> {
    language_core::facts_wire::decode_retrieval(data)
}

// ── Go source helpers ───────────────────────────────────────────────────────

/// Extract the package name from a `package <name>` clause.
fn package_name(src: &[u8]) -> String {
    let text = String::from_utf8_lossy(src);
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("package ") {
            if let Some(ident) = rest.split_whitespace().next() {
                return ident.trim_end_matches(';').to_string();
            }
        }
    }
    String::new()
}

fn qualified(package: &str, name: &str) -> Option<String> {
    if package.is_empty() {
        None
    } else {
        Some(format!("{package}.{name}"))
    }
}

fn label_name<'a>(label: &'a str, kind: &str) -> &'a str {
    language_core::facts_wire::label_name(label, kind)
}

// ── Declarations ────────────────────────────────────────────────────────────

/// Derive `DeclareSymbol` facts from retrieval chunks. The Go parser emits
/// `chunk.type` (kind 2) and `chunk.function` (kind 3) only.
fn derive_declarations(
    retrieval: &[(u32, u32, &str, u8)],
    package: &str,
    facts: &mut Vec<SemanticFact>,
) {
    for &(offset, length, label, kind) in retrieval {
        match kind {
            2 => {
                let name = label_name(label, "type");
                if name.is_empty() {
                    continue;
                }
                facts.push(SemanticFact::DeclareSymbol {
                    kind: SymbolKind::Type,
                    offset,
                    length,
                    name: name.to_string(),
                    qualified_name: qualified(package, name),
                });
            }
            3 => {
                let name = label_name(label, "function");
                if name.is_empty() {
                    continue;
                }
                facts.push(SemanticFact::DeclareSymbol {
                    kind: SymbolKind::Function,
                    offset,
                    length,
                    name: name.to_string(),
                    qualified_name: qualified(package, name),
                });
            }
            _ => {}
        }
    }
}

// ── Call edges ──────────────────────────────────────────────────────────────

fn derive_call_edges(call_sites: &[(u32, &str)], facts: &mut Vec<SemanticFact>) {
    for &(offset, callee) in call_sites {
        let length = callee.len() as u32;
        facts.push(SemanticFact::Calls {
            caller_offset: offset,
            caller_length: length,
            callee: callee.to_string(),
        });
        if let Some(io_kind) = classify_io(callee) {
            facts.push(SemanticFact::IOOperation {
                io_kind,
                offset,
                length,
                descriptor: Some(callee.to_string()),
            });
        }
    }
}

/// Go-specific I/O classification over callee names. Call sites carry the
/// short name (identifier or selector field), so this is a best-effort
/// heuristic over distinctive stdlib names.
fn classify_io(callee: &str) -> Option<IOKind> {
    const STDIO: &[&str] = &[
        "Println", "Printf", "Print", "Fprintln", "Fprintf", "Fprint", "Sprint",
        "Sprintf", "Sprintln", "Errorf", "Fatalf", "Fatal", "Panic", "Panicf",
        "Panicln", "Logf", "Logln", "Log",
    ];
    const FILE_READ: &[&str] = &[
        "ReadFile", "ReadAll", "ReadDir", "ReadString", "ReadFull", "ReadAt",
        "ReadBytes", "ReadLine",
    ];
    const FILE_WRITE: &[&str] = &[
        "WriteFile", "WriteString", "WriteAt", "Create", "Mkdir", "MkdirAll",
        "MkdirTemp", "Remove", "RemoveAll", "Rename",
    ];
    const NETWORK: &[&str] = &[
        "ListenAndServe", "Listen", "Dial", "DialTimeout", "Fetch", "Get", "Post",
        "Put", "Head", "Patch", "Delete", "Do",
    ];

    if STDIO.contains(&callee) {
        Some(IOKind::StdIO)
    } else if FILE_READ.contains(&callee) {
        Some(IOKind::FileRead)
    } else if FILE_WRITE.contains(&callee) {
        Some(IOKind::FileWrite)
    } else if NETWORK.contains(&callee) {
        Some(IOKind::Network)
    } else {
        None
    }
}

// ── Imports ─────────────────────────────────────────────────────────────────

/// Extract `import "path"`, `import alias "path"`, and import blocks.
fn derive_imports(src: &[u8], facts: &mut Vec<SemanticFact>) {
    let text = String::from_utf8_lossy(src);
    let base_ptr = text.as_ptr() as usize;
    let mut in_block = false;

    for line in text.lines() {
        let line_offset = (line.as_ptr() as usize).saturating_sub(base_ptr) as u32;
        let trimmed = line.trim();

        if in_block {
            if trimmed.starts_with(')') {
                in_block = false;
            } else if !trimmed.is_empty() {
                let indent = (line.len() - line.trim_start().len()) as u32;
                extract_import_spec(trimmed, line_offset + indent, facts);
            }
            continue;
        }

        if trimmed.starts_with("import (") {
            in_block = true;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("import ") {
            let indent = (line.len() - line.trim_start().len()) as u32;
            extract_import_spec(rest.trim(), line_offset + indent + "import ".len() as u32, facts);
        }
    }
}

/// Extract one import spec (`"path"` or `alias "path"`) and emit an
/// `ImportModule` plus a `DependsOn` fact.
fn extract_import_spec(spec: &str, base_offset: u32, facts: &mut Vec<SemanticFact>) {
    let Some(start) = spec.find('"') else { return };
    let rest = &spec[start + 1..];
    let Some(end) = rest.find('"') else { return };
    let path = &rest[..end];
    if path.is_empty() {
        return;
    }

    let alias = {
        let prefix = spec[..start].trim();
        if prefix.is_empty() {
            None
        } else {
            Some(prefix.to_string())
        }
    };

    let offset = base_offset + start as u32 + 1;
    let length = path.len() as u32;
    facts.push(SemanticFact::ImportModule {
        offset,
        length,
        module_path: path.to_string(),
        alias,
    });
    facts.push(SemanticFact::DependsOn {
        offset,
        length,
        dependency: path.to_string(),
    });
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn fixture() -> Vec<(u32, u32, &'static str, u8)> {
        vec![
            (0, 40, "type Item", 2),
            (50, 50, "function NewStore", 3),
            (120, 45, "function Summarize", 3),
        ]
    }

    #[test]
    fn declarations_carry_package_qualified_names() {
        let mut facts = Vec::new();
        derive_declarations(&fixture(), "inventory", &mut facts);

        let qualified_name = |name: &str| {
            facts.iter().find_map(|fact| match fact {
                SemanticFact::DeclareSymbol {
                    name: n,
                    qualified_name,
                    ..
                } if n == name => qualified_name.clone(),
                _ => None,
            })
        };

        assert_eq!(qualified_name("Item"), Some("inventory.Item".to_string()));
        assert_eq!(
            qualified_name("NewStore"),
            Some("inventory.NewStore".to_string())
        );
    }

    #[test]
    fn package_name_extraction() {
        assert_eq!(package_name(b"package inventory\n"), "inventory");
        assert_eq!(package_name(b"// comment\n\npackage main\n"), "main");
        assert_eq!(package_name(b"package main // entrypoint\n"), "main");
        assert_eq!(package_name(b"func x() {}"), "");
    }

    #[test]
    fn imports_emit_module_and_dependency_facts() {
        let src = b"import \"fmt\"\nimport alias \"os\"\n\nimport (\n\t\"sort\"\n\t_ \"example.com/blank\"\n\t. \"example.com/dot\"\n)\n";
        let mut facts = Vec::new();
        derive_imports(src, &mut facts);

        let modules: Vec<&str> = facts
            .iter()
            .filter_map(|fact| match fact {
                SemanticFact::ImportModule { module_path, .. } => Some(module_path.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            modules,
            vec![
                "fmt",
                "os",
                "sort",
                "example.com/blank",
                "example.com/dot"
            ]
        );

        assert!(facts.iter().any(|fact| matches!(
            fact,
            SemanticFact::ImportModule { module_path, alias: Some(alias), .. }
                if module_path == "os" && alias == "alias"
        )));
        assert!(facts.iter().any(|fact| matches!(
            fact,
            SemanticFact::ImportModule { module_path, alias: Some(alias), .. }
                if module_path == "example.com/blank" && alias == "_"
        )));
        assert!(facts.iter().any(|fact| matches!(
            fact,
            SemanticFact::DependsOn { dependency, .. } if dependency == "example.com/dot"
        )));
    }

    #[test]
    fn call_edges_and_io_are_classified() {
        let sites = vec![
            (0u32, "Println"),
            (10u32, "ReadFile"),
            (20u32, "WriteFile"),
            (30u32, "ListenAndServe"),
            (40u32, "NewStore"),
        ];
        let mut facts = Vec::new();
        derive_call_edges(&sites, &mut facts);
        let kinds: Vec<IOKind> = facts
            .iter()
            .filter_map(|fact| match fact {
                SemanticFact::IOOperation { io_kind, .. } => Some(*io_kind),
                _ => None,
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                IOKind::StdIO,
                IOKind::FileRead,
                IOKind::FileWrite,
                IOKind::Network
            ]
        );
        assert_eq!(
            facts
                .iter()
                .filter(|f| matches!(f, SemanticFact::Calls { .. }))
                .count(),
            5
        );
    }

    #[test]
    fn request_decoder_reads_source_and_path() {
        let src = b"package main";
        let path = b"cmd/app/main.go";
        let mut request = Vec::new();
        request.extend_from_slice(&(src.len() as u32).to_le_bytes());
        request.extend_from_slice(src);
        request.extend_from_slice(&(path.len() as u32).to_le_bytes());
        request.extend_from_slice(path);
        let (decoded_src, decoded_path) = parse_request(&request).unwrap();
        assert_eq!(decoded_src, src);
        assert_eq!(decoded_path, "cmd/app/main.go");
    }
}
