//! End-to-end checks for bundled SEO skills through the built MCP executable.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const SKILLS: &[&str] = &[
    "technical-seo-audit",
    "indexability-diagnosis",
    "redirect-and-link-qa",
    "on-page-seo",
    "aeo-readiness",
    "verify-seo-fixes",
];

#[test]
fn built_binary_discovers_and_serves_every_seo_skill_over_stdio() {
    let app_data = tempfile::tempdir().expect("isolated app data");
    let mut child = Command::new(env!("CARGO_BIN_EXE_calmtoad"))
        .arg("--mcp-stdio")
        .env("CALMTOAD_DATA_DIR", app_data.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("launch built Calm Toad executable");

    let mut requests = vec![
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26", "capabilities": {},
                "clientInfo": {"name": "skill-e2e-test", "version": "1"},
            },
        }),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}),
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "get_seo_skill"},
        }),
    ];
    for (index, name) in SKILLS.iter().enumerate() {
        let id = 4 + 2 * index;
        requests.push(json!({
            "jsonrpc": "2.0", "id": id, "method": "resources/read",
            "params": {"uri": format!("calmtoad://skills/{name}/SKILL.md")},
        }));
        requests.push(json!({
            "jsonrpc": "2.0", "id": id + 1, "method": "tools/call",
            "params": {"name": "get_seo_skill", "arguments": {"name": name}},
        }));
    }

    let mut stdin = child.stdin.take().expect("child stdin");
    let writer = std::thread::spawn(move || {
        for request in requests {
            writeln!(stdin, "{request}").expect("write MCP request");
        }
    });
    let output = child.wait_with_output().expect("wait for MCP process");
    writer.join().expect("send MCP requests");
    assert!(
        output.status.success(),
        "MCP process failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("stdout is UTF-8");
    let responses: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("stdout is JSON-RPC only"))
        .collect();
    assert_eq!(responses.len(), 3 + 2 * SKILLS.len());
    for (index, response) in responses.iter().enumerate() {
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(response["id"], index + 1);
        assert!(
            response["result"].is_object(),
            "unexpected response: {response}"
        );
    }
    let init = &responses[0]["result"];
    assert_eq!(init["serverInfo"]["name"], "calmtoad-desktop-mcp");
    assert_eq!(init["protocolVersion"], "2025-03-26");
    assert_eq!(init["capabilities"]["resources"], json!({}));

    let resources = &responses[1]["result"]["resources"];
    let catalog = &responses[2]["result"]["structuredContent"]["data"]["skills"];
    assert_eq!(resources, catalog);
    let resources = resources.as_array().expect("resource list");
    assert_eq!(resources.len(), SKILLS.len());
    for (index, name) in SKILLS.iter().enumerate() {
        let resource = &resources[index];
        let read = &responses[3 + 2 * index]["result"]["contents"][0];
        let skill = &responses[4 + 2 * index]["result"];
        assert_eq!(resource["name"], *name);
        assert_eq!(read["uri"], resource["uri"]);
        assert_eq!(read["mimeType"], "text/markdown");

        let markdown = read["text"].as_str().expect("resource Markdown");
        let mut lines = markdown.lines();
        assert_eq!(lines.next(), Some("---"));
        assert_eq!(lines.next(), Some(format!("name: {name}").as_str()));
        assert!(markdown.contains("Working with Calm Toad Desktop MCP"));
        assert_eq!(skill["content"][0]["text"], markdown);
    }
}
