//! go-review-actions — Basalt plugin providing review-time actions for Go modules.
//!
//! Provides test / build / vet / gofmt actions for `go.mod` workspaces.

use basalt_plugin_sdk::prelude::*;

const FILE_BUF_OFFSET: usize = 8 * 1024 * 1024;
const FILE_BUF_CAP: usize = 256 * 1024;

#[link(wasm_import_module = "env")]
extern "C" {
    fn basalt_read_file(path_ptr: i32, path_len: i32, out_ptr: i32, out_cap: i32) -> i32;
}

basalt_plugin_meta! {
    name:              "go-review-actions",
    version:           env!("CARGO_PKG_VERSION"),
    hook_flags:        CAP_REVIEW_ACTIONS,
    provides:          "review-action:test:go",
    requires:          "project-model:go",
    file_globs:        "",
    activates_on:      "",
    activation_events: "",
}

#[basalt_plugin]
fn review_actions(workspace_root: &str, _session_workspace: &str) -> Vec<ReviewActionDescriptor> {
    if !has_go_module(workspace_root) {
        return Vec::new();
    }

    vec![
        ReviewActionDescriptor {
            id: "go-test".into(),
            title: "Run Tests".into(),
            kind: ReviewActionKind::Test,
            ecosystem: "go".into(),
            command_preview: "go test ./...".into(),
            mutates_workspace: false,
            priority: 100,
        },
        ReviewActionDescriptor {
            id: "go-build".into(),
            title: "Build".into(),
            kind: ReviewActionKind::Build,
            ecosystem: "go".into(),
            command_preview: "go build ./...".into(),
            mutates_workspace: false,
            priority: 90,
        },
        ReviewActionDescriptor {
            id: "go-vet".into(),
            title: "Vet".into(),
            kind: ReviewActionKind::Lint,
            ecosystem: "go".into(),
            command_preview: "go vet ./...".into(),
            mutates_workspace: false,
            priority: 80,
        },
        ReviewActionDescriptor {
            id: "gofmt-check".into(),
            title: "Check Formatting".into(),
            kind: ReviewActionKind::FormatCheck,
            ecosystem: "go".into(),
            command_preview: "gofmt -l .".into(),
            mutates_workspace: false,
            priority: 70,
        },
    ]
}

#[basalt_plugin]
fn review_action_plan(
    action_id: &str,
    _workspace_root: &str,
    _session_workspace: &str,
) -> Option<ReviewActionExecutionPlan> {
    // Discovery (`review_actions`) already gated on a Go module being present,
    // so only known action ids reach here. The plan is resolved against the
    // real workspace root, which the wasm read sandbox cannot always read from,
    // so do not re-gate on `go.mod` here.
    match action_id {
        "go-test" => Some(ReviewActionExecutionPlan {
            executable: "go".into(),
            args: vec!["test".into(), "./...".into()],
            env: Vec::new(),
            cwd_mode: ReviewActionCwdMode::SessionWorkspace,
            output_category: "test".into(),
        }),
        // The host appends the focused file to non-project runners, so build
        // and vet take no explicit package argument: `go build` / `go vet`
        // (whole package) or `go build file.go` / `go vet file.go` when scoped.
        "go-build" => Some(ReviewActionExecutionPlan {
            executable: "go".into(),
            args: vec!["build".into()],
            env: Vec::new(),
            cwd_mode: ReviewActionCwdMode::SessionWorkspace,
            output_category: "build".into(),
        }),
        "go-vet" => Some(ReviewActionExecutionPlan {
            executable: "go".into(),
            args: vec!["vet".into()],
            env: Vec::new(),
            cwd_mode: ReviewActionCwdMode::SessionWorkspace,
            output_category: "lint".into(),
        }),
        "gofmt-check" => Some(ReviewActionExecutionPlan {
            executable: "gofmt".into(),
            args: vec!["-l".into(), ".".into()],
            env: Vec::new(),
            cwd_mode: ReviewActionCwdMode::SessionWorkspace,
            output_category: "format".into(),
        }),
        _ => None,
    }
}

#[basalt_plugin]
fn review_action_parse_line(
    action_id: &str,
    line: &[u8],
    state: &[u8],
) -> (Vec<u8>, Vec<AgentEvent>) {
    let Ok(line_str) = std::str::from_utf8(line) else {
        return (state.to_vec(), Vec::new());
    };
    let trimmed = line_str.trim();
    if trimmed.is_empty() {
        return (state.to_vec(), Vec::new());
    }
    // Package headers from `go build`/`go vet` (`# example.com/pkg`) are noise.
    if trimmed.starts_with('#') || trimmed.starts_with("vet: #") {
        return (state.to_vec(), Vec::new());
    }

    let mut events = Vec::new();

    match action_id {
        "go-build" | "go-vet" => {
            // `./file.go:5:14: message` (go build / go vet diagnostics).
            if let Some((path, line_no, col, message)) = parse_go_location(trimmed) {
                events.push(AgentEvent::NewEntry {
                    vendor_id: format!("go-{action_id}"),
                    tool: action_id.to_string(),
                    category: "build".into(),
                    raw_cmd: diagnostic_json(&path, line_no, col, "error", &message),
                    file_paths: Vec::new(),
                });
            }
        }
        "go-test" => {
            // Individual test failure locations and the package summary lines.
            if let Some((path, line_no, col, message)) = parse_go_location(trimmed) {
                events.push(AgentEvent::NewEntry {
                    vendor_id: "go-test".into(),
                    tool: "go test".into(),
                    category: "build".into(),
                    raw_cmd: diagnostic_json(&path, line_no, col, "error", &message),
                    file_paths: Vec::new(),
                });
            } else if trimmed.starts_with("--- FAIL:")
                || trimmed.starts_with("ok ")
                || trimmed.starts_with("FAIL\t")
                || trimmed == "FAIL"
                || trimmed.starts_with("PASS")
            {
                events.push(AgentEvent::NewEntry {
                    vendor_id: "go-test".into(),
                    tool: "go test".into(),
                    category: "test".into(),
                    raw_cmd: trimmed.to_string(),
                    file_paths: Vec::new(),
                });
            }
        }
        _ => {}
    }

    (state.to_vec(), events)
}

/// Parse a Go compiler/vet location line: `path:line:col: message`.
/// Returns `(path, line, col, message)`. Tolerates a leading `vet: ` and
/// `./`-relative or absolute paths.
fn parse_go_location(line: &str) -> Option<(String, u32, u32, String)> {
    let s = line.strip_prefix("vet: ").unwrap_or(line).trim();
    let bytes = s.as_bytes();
    let mut search = 0usize;
    while search < bytes.len() {
        let rel = s[search..].find(':')?;
        let colon = search + rel;
        // Digits after the colon = line number.
        let rest = &s[colon + 1..];
        let line_end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        if line_end > 0 {
            if let Ok(line_no) = rest[..line_end].parse::<u32>() {
                let after_line = &rest[line_end..];
                if let Some(after_colon) = after_line.strip_prefix(':') {
                    let col_end = after_colon
                        .find(|c: char| !c.is_ascii_digit())
                        .unwrap_or(after_colon.len());
                    if col_end > 0 {
                        if let Ok(col) = after_colon[..col_end].parse::<u32>() {
                            if let Some(msg) = after_colon[col_end..].strip_prefix(':') {
                                let path = s[..colon].trim();
                                if !path.is_empty() {
                                    return Some((
                                        path.to_string(),
                                        line_no,
                                        col,
                                        msg.trim().to_string(),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        search = colon + 1;
    }
    None
}

/// `DiagnosticItem` JSON understood by `basalt_core::build_runner`.
fn diagnostic_json(file: &str, line: u32, col: u32, severity: &str, message: &str) -> String {
    format!(
        "{{\"file\":\"{}\",\"line\":{},\"col\":{},\"severity\":\"{}\",\"message\":\"{}\"}}",
        escape_json(file),
        line,
        col,
        severity,
        escape_json(message),
    )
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

fn has_go_module(root: &str) -> bool {
    let path = if root.ends_with('/') {
        format!("{root}go.mod")
    } else {
        format!("{root}/go.mod")
    };
    read_host_file(&path).is_some()
}

fn read_host_file(path: &str) -> Option<Vec<u8>> {
    let n = unsafe {
        basalt_read_file(
            path.as_ptr() as i32,
            path.len() as i32,
            FILE_BUF_OFFSET as i32,
            FILE_BUF_CAP as i32,
        )
    };
    if n <= 0 {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(FILE_BUF_OFFSET as *const u8, n as usize) };
    Some(bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_build_error_location() {
        let (path, line, col, msg) =
            parse_go_location("./broken.go:5:14: cannot use \"x\" as int").unwrap();
        assert_eq!(path, "./broken.go");
        assert_eq!(line, 5);
        assert_eq!(col, 14);
        assert!(msg.contains("cannot use"));
    }

    #[test]
    fn parses_vet_prefix_and_absolute_path() {
        let (path, line, col, _) =
            parse_go_location("vet: /tmp/m/app.go:12:3: unreachable code").unwrap();
        assert_eq!(path, "/tmp/m/app.go");
        assert_eq!(line, 12);
        assert_eq!(col, 3);
    }

    #[test]
    fn ignores_package_header_and_plain_text() {
        assert!(parse_go_location("# example.com/sanity").is_none());
        assert!(parse_go_location("ok  \texample.com/sanity\t0.002s").is_none());
        assert!(parse_go_location("--- FAIL: TestRun (0.00s)").is_none());
    }

    #[test]
    fn diagnostic_json_escapes() {
        let json = diagnostic_json("a.go", 1, 2, "error", "bad \"x\"\nnext");
        assert!(json.contains("\"file\":\"a.go\""));
        assert!(json.contains("\"line\":1,\"col\":2"));
        assert!(json.contains("bad \\\"x\\\"\\nnext"));
    }
}
