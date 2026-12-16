//! Tier-0 project-model plugin for Go modules.
//!
//! Emits the shared generic project-model JSON schema under
//! `project-model:go`, reading `go.mod` / `go.work`.

#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use basalt_plugin_sdk::prelude::*;

basalt_plugin_meta! {
    name:         "go-project-model",
    version:      env!("CARGO_PKG_VERSION"),
    hook_flags:   CAP_PROJECT_MODEL | CAP_SHADOW_EXCLUDES | CAP_SHADOW_SYMLINKS,
    provides:     "project-model:go",
    requires:     "",
    file_globs:   "",
    activates_on: "go.mod\ngo.work\n**/go.mod\n**/go.work\n**/*.go",
    activation_events: "",
}

/// Go keeps its build cache in `$GOCACHE`, not in the repo, so there is no
/// in-tree build output to exclude.
#[basalt_plugin]
fn shadow_excludes(_root: &str) -> Vec<u8> {
    br#"[]"#.to_vec()
}

/// `vendor/` holds vendored dependency sources; link it from the host instead of
/// copying it into every shadow workspace.
#[basalt_plugin]
fn shadow_symlinks(_root: &str) -> Vec<u8> {
    br#"["vendor","**/vendor"]"#.to_vec()
}

#[cfg(target_arch = "wasm32")]
extern "C" {
    fn basalt_read_file(path_ptr: i32, path_len: i32, out_ptr: i32, out_cap: i32) -> i32;
}

#[cfg(not(target_arch = "wasm32"))]
#[no_mangle]
unsafe extern "C" fn basalt_read_file(
    _path_ptr: i32,
    _path_len: i32,
    _out_ptr: i32,
    _out_cap: i32,
) -> i32 {
    -1
}

const FILE_BUF_SIZE: usize = 256 * 1024;
static mut FILE_BUF: [u8; FILE_BUF_SIZE] = [0u8; FILE_BUF_SIZE];

// ── Project model ───────────────────────────────────────────────────────────

#[basalt_plugin]
fn build_project_model(root: &str) -> Vec<u8> {
    let Some(manifest) = resolve_manifest(root) else {
        return Vec::new();
    };
    let contents = read_host_file(&manifest).unwrap_or_default();
    let module = parse_module_name(&contents).unwrap_or_else(|| workspace_name(root));

    emit_model(root, &manifest, &module).into_bytes()
}

/// `root` may be the workspace root, a package directory, or the manifest
/// itself. Returns the absolute `go.mod` path, preferring `go.work` at the root.
fn resolve_manifest(root: &str) -> Option<String> {
    let normalized = root.replace('\\', "/");
    if normalized.ends_with("go.mod") || normalized.ends_with("go.work") {
        return Some(root.to_string());
    }

    let go_work = join_path(root, "go.work");
    if read_host_file(&go_work).is_some() {
        return Some(go_work);
    }
    let go_mod = join_path(root, "go.mod");
    if read_host_file(&go_mod).is_some() {
        return Some(go_mod);
    }
    None
}

/// Extract the `module <path>` line from a `go.mod` / `go.work` file.
fn parse_module_name(contents: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("module ") {
            let name = rest.split("//").next().unwrap_or(rest).trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

fn emit_model(root: &str, manifest: &str, module: &str) -> String {
    let project_id = sanitize_id(module);
    let mut json = String::new();
    json.push('{');
    json.push_str("\"schema_version\":1,");
    push_string_field(&mut json, "ecosystem", "go");
    json.push(',');
    push_string_field(&mut json, "root", root);
    json.push(',');
    push_string_field(&mut json, "display_name", module);
    json.push(',');
    push_string_field(&mut json, "primary_manifest_path", manifest);
    json.push(',');

    json.push_str("\"projects\":[");
    json.push('{');
    push_string_field(&mut json, "id", &project_id);
    json.push(',');
    push_string_field(&mut json, "name", module);
    json.push(',');
    push_string_field(&mut json, "kind", "library");
    json.push(',');
    push_optional_string_field(&mut json, "subtype", Some("go-module"));
    json.push(',');
    push_string_array_field(&mut json, "capabilities", &["is-library".to_string()]);
    json.push(',');
    push_string_field(&mut json, "manifest_path", manifest);
    json.push(',');
    push_string_array_field(&mut json, "source_roots", &[".".to_string()]);
    json.push(',');
    push_string_array_field(&mut json, "test_roots", &[".".to_string()]);
    json.push(',');
    push_string_array_field(&mut json, "build_roots", &[]);
    json.push(',');
    json.push_str("\"targets\":[{");
    push_string_field(&mut json, "id", &project_id);
    json.push(',');
    push_string_field(&mut json, "name", module);
    json.push(',');
    push_string_field(&mut json, "kind", "library");
    json.push(',');
    push_optional_string_field(&mut json, "subtype", Some("go-module"));
    json.push(',');
    push_string_array_field(&mut json, "capabilities", &["is-library".to_string()]);
    json.push(',');
    push_string_field(&mut json, "language", "go");
    json.push(',');
    push_string_array_field(&mut json, "source_roots", &[".".to_string()]);
    json.push(',');
    push_string_array_field(&mut json, "test_roots", &[".".to_string()]);
    json.push(',');
    push_string_array_field(&mut json, "build_roots", &[]);
    json.push_str("}]");
    json.push('}');
    json.push_str("],");

    json.push_str("\"owners\":[");
    push_owner(&mut json, "go.mod", "exact", module, &project_id, "manifest");
    json.push(',');
    push_owner(&mut json, "go.work", "exact", module, &project_id, "manifest");
    json.push(',');
    push_owner(&mut json, ".", "prefix", module, &project_id, "source");
    json.push_str("]}");

    json
}

fn push_owner(out: &mut String, path: &str, match_kind: &str, label: &str, project_id: &str, kind: &str) {
    out.push('{');
    push_string_field(out, "path", path);
    out.push(',');
    push_string_field(out, "match_kind", match_kind);
    out.push(',');
    push_string_field(out, "label", label);
    out.push(',');
    push_string_field(out, "project_id", project_id);
    out.push(',');
    push_string_field(out, "target_id", project_id);
    out.push(',');
    push_string_field(out, "kind", kind);
    out.push('}');
}

// ── Host helpers ────────────────────────────────────────────────────────────

fn read_host_file(path: &str) -> Option<String> {
    let n = unsafe {
        basalt_read_file(
            path.as_ptr() as i32,
            path.len() as i32,
            FILE_BUF.as_mut_ptr() as i32,
            FILE_BUF_SIZE as i32,
        )
    };
    if n <= 0 {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(FILE_BUF.as_ptr(), n as usize) };
    Some(String::from_utf8_lossy(bytes).into_owned())
}

fn workspace_name(root: &str) -> String {
    let trimmed = root.trim_end_matches('/');
    trimmed
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("workspace")
        .to_string()
}

fn sanitize_id(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return "workspace".to_string();
    }
    trimmed
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' || ch == '/' {
                ch
            } else {
                '-'
            }
        })
        .collect()
}

fn join_path(root: &str, child: &str) -> String {
    if root.ends_with('/') {
        format!("{root}{child}")
    } else {
        format!("{root}/{child}")
    }
}

// ── JSON helpers ────────────────────────────────────────────────────────────

fn push_string_field(out: &mut String, key: &str, value: &str) {
    out.push('"');
    out.push_str(key);
    out.push_str("\":\"");
    out.push_str(&escape_json(value));
    out.push('"');
}

fn push_optional_string_field(out: &mut String, key: &str, value: Option<&str>) {
    out.push('"');
    out.push_str(key);
    out.push_str("\":");
    match value {
        Some(value) => {
            out.push('"');
            out.push_str(&escape_json(value));
            out.push('"');
        }
        None => out.push_str("null"),
    }
}

fn push_string_array_field(out: &mut String, key: &str, values: &[String]) {
    out.push('"');
    out.push_str(key);
    out.push_str("\":[");
    for (idx, value) in values.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push('"');
        out.push_str(&escape_json(value));
        out.push('"');
    }
    out.push(']');
}

fn escape_json(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_module_name() {
        let go_mod = "module github.com/example/app\n\ngo 1.21\n\nrequire (\n\tgithub.com/x/y v1.0.0\n)\n";
        assert_eq!(
            parse_module_name(go_mod),
            Some("github.com/example/app".to_string())
        );
    }

    #[test]
    fn module_name_with_comment_is_stripped() {
        let go_mod = "module example.com/app // trailing comment\n";
        assert_eq!(parse_module_name(go_mod), Some("example.com/app".to_string()));
    }

    #[test]
    fn model_emits_go_ecosystem() {
        let json = emit_model("/repo", "/repo/go.mod", "github.com/example/app");
        assert!(json.contains("\"schema_version\":1"), "{json}");
        assert!(json.contains("\"ecosystem\":\"go\""), "{json}");
        assert!(json.contains("\"language\":\"go\""), "{json}");
        assert!(json.contains("github.com/example/app"), "{json}");
        assert!(json.contains("\"source_roots\":[\".\"]"), "{json}");
    }

    #[test]
    fn workspace_name_falls_back_to_dir() {
        assert_eq!(workspace_name("/repo/myapp"), "myapp");
        assert_eq!(workspace_name("/repo/myapp/"), "myapp");
        assert_eq!(workspace_name(""), "workspace");
    }
}
