//! rust-review-actions — Basalt plugin providing review-time actions for Rust workspaces.
//!
//! Provides: review-action:build:rust, review-action:test:rust

use basalt_plugin_sdk::prelude::*;

const FILE_BUF_OFFSET: usize = 8 * 1024 * 1024;
const FILE_BUF_CAP: usize = 256 * 1024;

#[link(wasm_import_module = "env")]
extern "C" {
    fn basalt_read_file(path_ptr: i32, path_len: i32, out_ptr: i32, out_cap: i32) -> i32;
}

basalt_plugin_meta! {
    name:              "rust-review-actions",
    version:           env!("CARGO_PKG_VERSION"),
    hook_flags:        CAP_REVIEW_ACTIONS,
    provides:          "review-action:build:rust\nreview-action:test:rust",
    requires:          "project-model:cargo",
    file_globs:        "",
    activates_on:      "",
    activation_events: "",
}

fn action_descriptors() -> Vec<ReviewActionDescriptor> {
    vec![
        ReviewActionDescriptor {
            id: "cargo-check".into(),
            title: "Cargo Check (Rust)".into(),
            kind: ReviewActionKind::Build,
            ecosystem: "rust".into(),
            command_preview: "cargo check --message-format=json".into(),
            mutates_workspace: false,
            priority: 100,
        },
        ReviewActionDescriptor {
            id: "cargo-test".into(),
            title: "Run Tests".into(),
            kind: ReviewActionKind::Test,
            ecosystem: "rust".into(),
            command_preview: "cargo test --color=never".into(),
            mutates_workspace: false,
            priority: 100,
        },
    ]
}

#[basalt_plugin]
fn review_actions(workspace_root: &str, _session_workspace: &str) -> Vec<ReviewActionDescriptor> {
    if !has_cargo_manifest(workspace_root) {
        return Vec::new();
    }

    action_descriptors()
}

fn plan_for_action(action_id: &str) -> Option<ReviewActionExecutionPlan> {
    match action_id {
        "cargo-check" => Some(ReviewActionExecutionPlan {
            executable: "cargo".into(),
            args: vec!["check".into(), "--message-format=json".into()],
            env: Vec::new(),
            cwd_mode: ReviewActionCwdMode::SessionWorkspace,
            output_category: "build".into(),
        }),
        "cargo-test" => Some(ReviewActionExecutionPlan {
            executable: "cargo".into(),
            args: vec!["test".into(), "--color=never".into()],
            env: Vec::new(),
            cwd_mode: ReviewActionCwdMode::SessionWorkspace,
            output_category: "test".into(),
        }),
        _ => None,
    }
}

#[basalt_plugin]
fn review_action_plan(
    action_id: &str,
    _workspace_root: &str,
    _session_workspace: &str,
) -> Option<ReviewActionExecutionPlan> {
    plan_for_action(action_id)
}

#[derive(Default)]
struct ParseState {
    opened: bool,
}

impl ParseState {
    fn decode(bytes: &[u8]) -> Self {
        Self {
            opened: bytes.first().copied().unwrap_or(0) != 0,
        }
    }

    fn encode(&self) -> Vec<u8> {
        vec![self.opened as u8]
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

    match action_id {
        "cargo-check" => (state.to_vec(), parse_cargo_check_line(trimmed)),
        "cargo-test" => parse_cargo_test_line(trimmed, state),
        _ => (state.to_vec(), Vec::new()),
    }
}

/// Parse one line of `cargo check --message-format=json` output into a
/// DiagnosticItem JSON payload consumed by the core build runner.
fn parse_cargo_check_line(trimmed: &str) -> Vec<AgentEvent> {
    if !trimmed.starts_with('{') {
        return Vec::new();
    }

    let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return Vec::new();
    };
    if value.get("reason").and_then(|r| r.as_str()) != Some("compiler-message") {
        return Vec::new();
    }
    let Some(message) = value.get("message") else {
        return Vec::new();
    };
    let level = message
        .get("level")
        .and_then(|l| l.as_str())
        .unwrap_or("error");
    if level != "error" && level != "warning" {
        return Vec::new();
    }
    let text = message
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("");
    if text.is_empty() {
        return Vec::new();
    }
    let code = message
        .get("code")
        .and_then(|c| c.get("code"))
        .and_then(|c| c.as_str());
    let spans = message.get("spans").and_then(|s| s.as_array());
    let primary = spans.and_then(|spans| {
        spans
            .iter()
            .find(|s| {
                s.get("is_primary")
                    .and_then(|p| p.as_bool())
                    .unwrap_or(false)
            })
            .or_else(|| spans.first())
    });
    let file = primary
        .and_then(|s| s.get("file_name"))
        .and_then(|f| f.as_str())
        .unwrap_or("");
    let line_no = primary
        .and_then(|s| s.get("line_start"))
        .and_then(|l| l.as_u64())
        .unwrap_or(1);
    let col_no = primary
        .and_then(|s| s.get("column_start"))
        .and_then(|c| c.as_u64())
        .unwrap_or(1);
    let label = primary
        .and_then(|s| s.get("label"))
        .and_then(|l| l.as_str());

    let diagnostic = serde_json::json!({
        "file": file,
        "line": line_no,
        "col": col_no,
        "severity": level,
        "code": code,
        "message": text,
        "label": label,
    });

    vec![AgentEvent::NewEntry {
        vendor_id: format!("cargo-check-{}", trimmed.len()),
        tool: "cargo check".into(),
        category: "build".into(),
        raw_cmd: diagnostic.to_string(),
        file_paths: if file.is_empty() {
            Vec::new()
        } else {
            vec![file.to_string()]
        },
    }]
}

fn parse_cargo_test_line(trimmed: &str, state: &[u8]) -> (Vec<u8>, Vec<AgentEvent>) {
    let mut parse_state = ParseState::decode(state);
    let mut events = Vec::new();
    if !parse_state.opened {
        parse_state.opened = true;
        events.push(AgentEvent::NewEntry {
            vendor_id: "cargo-test".into(),
            tool: "cargo test".into(),
            category: "test".into(),
            raw_cmd: "cargo test --color=never".into(),
            file_paths: vec![],
        });
    }

    if let Some(summary) = trimmed.strip_prefix("test result:") {
        events.push(AgentEvent::AppendToEntry {
            vendor_id: "cargo-test".into(),
            text: format!("test result:{}", summary),
        });
    }

    (parse_state.encode(), events)
}

fn has_cargo_manifest(root: &str) -> bool {
    let manifest = if root.ends_with('/') {
        format!("{root}Cargo.toml")
    } else {
        format!("{root}/Cargo.toml")
    };
    read_host_file(&manifest).is_some()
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
    fn descriptors_expose_build_and_test() {
        let actions = action_descriptors();
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].id, "cargo-check");
        assert_eq!(actions[0].kind, ReviewActionKind::Build);
        assert_eq!(actions[1].id, "cargo-test");
        assert_eq!(actions[1].kind, ReviewActionKind::Test);
    }

    #[test]
    fn plans_for_build_and_test() {
        let build = plan_for_action("cargo-check").unwrap();
        assert_eq!(build.executable, "cargo");
        assert_eq!(build.args, vec!["check", "--message-format=json"]);
        assert_eq!(build.output_category, "build");

        let test = plan_for_action("cargo-test").unwrap();
        assert_eq!(test.executable, "cargo");
        assert_eq!(test.args, vec!["test", "--color=never"]);
        assert_eq!(test.output_category, "test");

        assert!(plan_for_action("unknown").is_none());
    }

    #[test]
    fn parses_cargo_json_diagnostics() {
        let line = br#"{"reason":"compiler-message","message":{"level":"error","message":"mismatched types","code":{"code":"E0308"},"spans":[{"file_name":"src/main.rs","line_start":10,"column_start":5,"is_primary":true,"label":"expected u32"}]}}"#;
        let events = parse_cargo_check_line(std::str::from_utf8(line).unwrap());
        assert_eq!(events.len(), 1);
        match &events[0] {
            AgentEvent::NewEntry {
                raw_cmd,
                category,
                file_paths,
                ..
            } => {
                assert_eq!(category, "build");
                assert!(raw_cmd.contains("\"severity\":\"error\""));
                assert!(raw_cmd.contains("E0308"));
                assert!(raw_cmd.contains("mismatched types"));
                assert_eq!(file_paths, &vec!["src/main.rs".to_string()]);
            }
            _ => panic!("expected NewEntry with parsed JSON diagnostic"),
        }
    }

    #[test]
    fn ignores_non_diagnostic_lines() {
        assert!(
            parse_cargo_check_line(r#"{"reason":"compiler-artifact","package_id":"foo"}"#)
                .is_empty()
        );
        assert!(parse_cargo_check_line("    Finished dev profile").is_empty());
        assert!(parse_cargo_check_line("error: could not compile `foo`").is_empty());
    }
}
