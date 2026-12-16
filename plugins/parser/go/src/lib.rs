// basalt-plugin-parser-go/src/lib.rs — tree-sitter Go parser WASM plugin for Basalt
//
// Memory layout (within the plugin's own MEMORY buffer):
//   MEMORY[SRC_OFFSET..] — host writes source bytes here
//   MEMORY[OUT_OFFSET..] — plugin writes output records here
//
// Exports:
//   basalt_lang()                     → i32 ptr to "go\0"
//   basalt_src_ptr()                  → i32 linear-memory address for source input
//   basalt_out_ptr()                  → i32 linear-memory address for output
//   basalt_parse(src,len,out,max)     → i32 span count   (12-byte ScopeSpan)
//   basalt_retrieval_chunks(...)      → i32 chunk count  (104-byte RetrievalChunk)
//   basalt_retrieval_chunks_v2(...)   → i32 chunk count  (106-byte RetrievalChunk)
//   basalt_call_sites(...)            → i32 site count   (68-byte CallSite)
//   basalt_lexical_profile()          → i32 ptr to JSON lexical profile

use tree_sitter::{Language, Node, Parser, Query, QueryCursor};
use language_core::wire;

// ── Retrieval-chunk v2 contract ─────────────────────────────────────────────
// Mirrors the host contract in basalt-core/src/parser.rs. v2 records are
// 106 bytes: the v1 104-byte record plus a flags byte at offset 104 and a
// reserved byte at 105. Flags: low 2 bits = visibility, bit 0x04 = test symbol.
const CHUNK_BYTES_V2: usize = 106;
const VIS_PUBLIC: u8 = 1;
const VIS_PRIVATE: u8 = 3;
const FLAG_TEST: u8 = 0x04;

fn encode_chunk_flags(visibility: u8, is_test: bool) -> u8 {
    (visibility & 0x03) | if is_test { FLAG_TEST } else { 0 }
}

const SRC_OFFSET: usize = 0;
const OUT_OFFSET: usize = 6 * 1024 * 1024;
const MEMORY_BYTES: usize = 12 * 1024 * 1024;

const SCOPE_KEYWORD:   u8 = 1;
const SCOPE_STRING:    u8 = 2;
const SCOPE_NUMBER:    u8 = 3;
const SCOPE_COMMENT:   u8 = 4;
const SCOPE_TYPE:      u8 = 5;
const SCOPE_FUNCTION:  u8 = 6;
const SCOPE_OPERATOR:  u8 = 7;
const SCOPE_VARIABLE:  u8 = 10;
const SCOPE_NAMESPACE: u8 = 11;

static mut MEMORY: [u8; MEMORY_BYTES] = [0u8; MEMORY_BYTES];
static LANG_EXT: &[u8] = b"go\0";

extern "C" { fn tree_sitter_go() -> Language; }

// ── Queries ─────────────────────────────────────────────────────────────────

const PARSE_QUERY_SRC: &str = r#"
    "break" @keyword "case" @keyword "chan" @keyword "const" @keyword
    "continue" @keyword "default" @keyword "defer" @keyword "else" @keyword
    "fallthrough" @keyword "for" @keyword "func" @keyword "go" @keyword
    "goto" @keyword "if" @keyword "import" @keyword "interface" @keyword
    "map" @keyword "package" @keyword "range" @keyword "return" @keyword
    "select" @keyword "struct" @keyword "switch" @keyword "type" @keyword
    "var" @keyword
    (comment) @comment
    (interpreted_string_literal) @string
    (raw_string_literal) @string
    (rune_literal) @string
    (int_literal) @number
    (float_literal) @number
    (imaginary_literal) @number
    (type_identifier) @type
    (function_declaration name: (identifier) @function)
    (method_declaration name: (field_identifier) @function)
    (func_literal) @function
    (call_expression function: (identifier) @function)
    (call_expression
      function: (selector_expression field: (field_identifier) @function))
    (parameter_declaration name: (identifier) @variable)
    (short_var_declaration left: (expression_list (identifier) @variable))
    (range_clause left: (expression_list (identifier) @variable))
    "+" @operator "-" @operator "*" @operator "/" @operator "%" @operator
    "=" @operator ":=" @operator "==" @operator "!=" @operator
    "<" @operator ">" @operator "<=" @operator ">=" @operator
    "&&" @operator "||" @operator "!" @operator
    "<-" @operator "&" @operator "|" @operator "^" @operator
    "<<" @operator ">>" @operator
"#;

const RETRIEVAL_QUERY_SRC: &str = r#"
    (function_declaration name: (identifier) @name.function) @chunk.function
    (method_declaration name: (field_identifier) @name.function) @chunk.function
    (type_spec name: (type_identifier) @name.type) @chunk.type
"#;

const CALL_SITES_QUERY_SRC: &str = r#"
    (call_expression function: (identifier) @callee)
    (call_expression
      function: (selector_expression field: (field_identifier) @callee))
"#;

// ── Static parser + query cache (WASM is single-threaded; safe to use static mut)
// ───────────────────────────────────────────────────────────────────────────

struct ParserState {
    parser: Parser,
    parse_query: Query,
    retrieval_query: Query,
    call_sites_query: Query,
    parse_cap_names: Vec<String>,
    retrieval_cap_names: Vec<String>,
}

static mut STATE: Option<ParserState> = None;

unsafe fn get_state() -> Option<&'static mut ParserState> {
    if STATE.is_none() {
        let lang = tree_sitter_go();
        let mut parser = Parser::new();
        parser.set_language(lang).ok()?;

        let parse_query = Query::new(lang, PARSE_QUERY_SRC).ok()?;
        let parse_cap_names: Vec<String> =
            parse_query.capture_names().iter().map(|s| s.to_string()).collect();

        let retrieval_query = Query::new(lang, RETRIEVAL_QUERY_SRC).ok()?;
        let retrieval_cap_names: Vec<String> =
            retrieval_query.capture_names().iter().map(|s| s.to_string()).collect();

        let call_sites_query = Query::new(lang, CALL_SITES_QUERY_SRC).ok()?;

        STATE = Some(ParserState {
            parser,
            parse_query,
            retrieval_query,
            call_sites_query,
            parse_cap_names,
            retrieval_cap_names,
        });
    }
    STATE.as_mut()
}

// ── Go naming conventions ───────────────────────────────────────────────────
// Exported identifiers start with an uppercase letter (Unicode upper class);
// unexported start lowercase. Go test functions follow the Test/Benchmark/
// Example/Fuzz prefix convention.

fn go_visibility(name: &str) -> u8 {
    if name.chars().next().is_some_and(|c| c.is_uppercase()) {
        VIS_PUBLIC
    } else {
        VIS_PRIVATE
    }
}

fn go_is_test(name: &str) -> bool {
    // Go test functions are `Test`/`Benchmark`/`Example`/`Fuzz` followed by a
    // non-lowercase character (`TestXxx`, not `Testify`).
    ["Test", "Benchmark", "Example", "Fuzz"]
        .iter()
        .any(|prefix| {
            name.strip_prefix(prefix)
                .and_then(|rest| rest.chars().next())
                .is_some_and(|c| !c.is_lowercase())
        })
}

// ── Exports ─────────────────────────────────────────────────────────────────

#[no_mangle]
pub extern "C" fn basalt_lang() -> i32 {
    LANG_EXT.as_ptr() as i32
}

/// Declarative lexical profile for the Phantom Safety Net delimiter validation.
static LEXICAL_PROFILE: &[u8] = b"{\
  \"version\": 1,\
  \"extensions\": [\"go\"],\
  \"line_comments\": [\"//\"],\
  \"block_comment\": [\"/*\", \"*/\"],\
  \"strings\": [\
    {\"open\": \"`\", \"close\": \"`\"},\
    {\"open\": \"\\\"\", \"close\": \"\\\"\"},\
    {\"open\": \"'\", \"close\": \"'\"}\
  ]\
}\0";

#[no_mangle]
pub extern "C" fn basalt_lexical_profile() -> i32 {
    LEXICAL_PROFILE.as_ptr() as i32
}

/// Returns the linear-memory address the host should write source bytes into.
#[no_mangle]
pub unsafe extern "C" fn basalt_src_ptr() -> i32 {
    MEMORY[SRC_OFFSET..].as_ptr() as i32
}

/// Returns the linear-memory address the host should read output records from.
#[no_mangle]
pub unsafe extern "C" fn basalt_out_ptr() -> i32 {
    MEMORY[OUT_OFFSET..].as_ptr() as i32
}

#[no_mangle]
pub unsafe extern "C" fn basalt_parse(
    src_ptr: i32, src_len: i32, out_ptr: i32, max_spans: i32,
) -> i32 {
    let src = std::slice::from_raw_parts(src_ptr as usize as *const u8, src_len as usize);
    let out = std::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, (max_spans as usize) * 12);

    let state = match get_state() { Some(s) => s, None => return 0 };
    state.parser.reset();
    let Some(tree) = state.parser.parse(src, None) else { return 0 };

    let mut cursor = QueryCursor::new();
    let matches = cursor.matches(&state.parse_query, tree.root_node(), src);

    let mut count = 0usize;
    for m in matches {
        for cap in m.captures {
            if count >= max_spans as usize { break; }
            let scope_id = wire::scope_id_for(&state.parse_cap_names[cap.index as usize]);
            let offset = cap.node.start_byte() as u32;
            let length = (cap.node.end_byte() - cap.node.start_byte()) as u32;
            wire::write_span(out, count, offset, length, scope_id);
            count += 1;
        }
    }
    count as i32
}

#[no_mangle]
pub unsafe extern "C" fn basalt_retrieval_chunks(
    src_ptr: i32, src_len: i32, out_ptr: i32, max_chunks: i32,
) -> i32 {
    let src = std::slice::from_raw_parts(src_ptr as usize as *const u8, src_len as usize);
    let out = std::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, (max_chunks as usize) * 104);

    let state = match get_state() { Some(s) => s, None => return 0 };
    state.parser.reset();
    let Some(tree) = state.parser.parse(src, None) else { return 0 };

    let mut cursor = QueryCursor::new();
    let matches = cursor.matches(&state.retrieval_query, tree.root_node(), src);

    let mut count = 0usize;
    for m in matches {
        if count >= max_chunks as usize { break; }
        let mut offset = None::<u32>;
        let mut length = None::<u32>;
        let mut kind = None::<&str>;
        let mut name = None::<&str>;
        for cap in m.captures {
            let cn = &state.retrieval_cap_names[cap.index as usize];
            if let Some(k) = cn.strip_prefix("chunk.") {
                offset = Some(cap.node.start_byte() as u32);
                length = Some((cap.node.end_byte() - cap.node.start_byte()) as u32);
                kind = Some(k);
            } else if cn.starts_with("name.") {
                if let Ok(t) = cap.node.utf8_text(src) { name = Some(t.trim()); }
            }
        }
        let (Some(off), Some(len), Some(k)) = (offset, length, kind) else { continue };
        let label = if let Some(n) = name {
            let mut s = k.to_string(); s.push(' '); s.push_str(n); s
        } else { k.to_string() };
        wire::write_chunk(out, count, off, len, &label, wire::kind_byte(k));
        count += 1;
    }
    count as i32
}

/// v2 retrieval chunks: the v1 104-byte record plus the flags byte at offset
/// 104 (visibility low 2 bits, `FLAG_TEST`) and reserved byte at 105. Go
/// visibility is name-case derived (exported = uppercase) and test symbols
/// follow the `Test*`/`Benchmark*`/`Example*`/`Fuzz*` naming convention.
#[no_mangle]
pub unsafe extern "C" fn basalt_retrieval_chunks_v2(
    src_ptr: i32, src_len: i32, out_ptr: i32, max_chunks: i32,
) -> i32 {
    let src = std::slice::from_raw_parts(src_ptr as usize as *const u8, src_len as usize);
    let out = std::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, (max_chunks as usize) * CHUNK_BYTES_V2);

    let state = match get_state() { Some(s) => s, None => return 0 };
    state.parser.reset();
    let Some(tree) = state.parser.parse(src, None) else { return 0 };

    let mut cursor = QueryCursor::new();
    let matches = cursor.matches(&state.retrieval_query, tree.root_node(), src);

    let mut count = 0usize;
    for m in matches {
        if count >= max_chunks as usize { break; }
        let mut offset = None::<u32>;
        let mut length = None::<u32>;
        let mut kind = None::<&str>;
        let mut name = None::<&str>;
        for cap in m.captures {
            let cn = &state.retrieval_cap_names[cap.index as usize];
            if let Some(k) = cn.strip_prefix("chunk.") {
                offset = Some(cap.node.start_byte() as u32);
                length = Some((cap.node.end_byte() - cap.node.start_byte()) as u32);
                kind = Some(k);
            } else if cn.starts_with("name.") {
                if let Ok(t) = cap.node.utf8_text(src) { name = Some(t.trim()); }
            }
        }
        let (Some(off), Some(len), Some(k)) = (offset, length, kind) else { continue };
        let label = if let Some(n) = name {
            let mut s = k.to_string(); s.push(' '); s.push_str(n); s
        } else { k.to_string() };
        let flags = encode_chunk_flags(
            name.map(go_visibility).unwrap_or(VIS_PRIVATE),
            name.map(go_is_test).unwrap_or(false),
        );
        wire::write_chunk_v2(out, count, off, len, &label, wire::kind_byte(k), flags);
        count += 1;
    }
    count as i32
}

#[no_mangle]
pub unsafe extern "C" fn basalt_call_sites(
    src_ptr: i32, src_len: i32, out_ptr: i32, max_sites: i32,
) -> i32 {
    let src = std::slice::from_raw_parts(src_ptr as usize as *const u8, src_len as usize);
    let out = std::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, (max_sites as usize) * 68);

    let state = match get_state() { Some(s) => s, None => return 0 };
    state.parser.reset();
    let Some(tree) = state.parser.parse(src, None) else { return 0 };

    let mut cursor = QueryCursor::new();
    let matches = cursor.matches(&state.call_sites_query, tree.root_node(), src);

    let mut count = 0usize;
    for m in matches {
        if count >= max_sites as usize { break; }
        for cap in m.captures {
            let Ok(name) = cap.node.utf8_text(src) else { continue };
            let name = name.trim();
            if name.is_empty() { continue; }
            let offset = cap.node.start_byte() as u32;
            wire::write_call_site(out, count, offset, name);
            count += 1;
        }
    }
    count as i32
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn lang() -> Language {
        tree_sitter_go::language()
    }

    fn parse(src: &str) -> tree_sitter::Tree {
        let mut parser = Parser::new();
        parser.set_language(lang()).expect("go grammar");
        parser.parse(src, None).expect("parse ok")
    }

    const SAMPLE: &str = r#"
package main

import (
    "fmt"
    "os"
)

// Config is a sample struct.
type Config struct {
    Name string
}

type Reader interface {
    Read() error
}

func NewConfig(name string) *Config {
    return &Config{Name: name}
}

func (c *Config) Read() error {
    fmt.Println(c.Name)
    return nil
}

func main() {
    cfg := NewConfig("x")
    if err := cfg.Read(); err != nil {
        os.Exit(1)
    }
    for i := 0; i < 3; i++ {
        fmt.Printf("%d", i)
    }
    go helper()
    defer helper()
}

func helper() {}

func TestHelper(t *testing.T) { helper() }
"#;

    #[test]
    fn queries_compile() {
        assert!(Query::new(lang(), PARSE_QUERY_SRC).is_ok(), "parse query must compile");
        assert!(Query::new(lang(), RETRIEVAL_QUERY_SRC).is_ok(), "retrieval query must compile");
        assert!(Query::new(lang(), CALL_SITES_QUERY_SRC).is_ok(), "call-sites query must compile");
    }

    fn run_query_count(query_src: &str, src: &[u8], tree: &tree_sitter::Tree) -> usize {
        let query = Query::new(lang(), query_src).expect("query");
        let mut cursor = QueryCursor::new();
        let matches = cursor.matches(&query, tree.root_node(), src);
        let mut count = 0usize;
        for m in matches {
            count += m.captures.len();
        }
        count
    }

    fn run_query_match_count(query_src: &str, src: &[u8], tree: &tree_sitter::Tree) -> usize {
        let query = Query::new(lang(), query_src).expect("query");
        let mut cursor = QueryCursor::new();
        cursor.matches(&query, tree.root_node(), src).count()
    }

    #[test]
    fn parse_query_produces_spans() {
        let tree = parse(SAMPLE);
        let n = run_query_count(PARSE_QUERY_SRC, SAMPLE.as_bytes(), &tree);
        assert!(n > 0, "parse query should produce spans, got {n}");
    }

    #[test]
    fn retrieval_query_produces_chunks() {
        let tree = parse(SAMPLE);
        // 4 funcs + 1 method + 2 types = 7 chunks (one match per declaration)
        let n = run_query_match_count(RETRIEVAL_QUERY_SRC, SAMPLE.as_bytes(), &tree);
        assert_eq!(n, 7, "expected 7 retrieval chunks (funcs + method + types), got {n}");
    }

    #[test]
    fn call_sites_query_produces_sites() {
        let tree = parse(SAMPLE);
        let n = run_query_count(CALL_SITES_QUERY_SRC, SAMPLE.as_bytes(), &tree);
        // NewConfig, cfg.Read, os.Exit, fmt.Println, fmt.Printf, helper (x3) = 8
        assert_eq!(n, 8, "expected 8 call sites, got {n}");
    }

    #[test]
    fn go_visibility_and_test_rules() {
        assert_eq!(go_visibility("NewConfig"), VIS_PUBLIC);
        assert_eq!(go_visibility("helper"), VIS_PRIVATE);
        assert!(go_is_test("TestHelper"));
        assert!(go_is_test("BenchmarkHelper"));
        assert!(!go_is_test("helper"));
        assert!(!go_is_test("Testify"));
    }
}
