//! Deterministic fake-desktop tests for the MCP stdio adapter.
//!
//! Every test drives the real stdio loop with in-memory streams and a fake `DesktopTransport`.
//! The fake records the typed `IpcRequest` values so forwarding, idempotency keys, pagination,
//! and error mapping are checked at the protocol boundary rather than through the desktop app.

use std::collections::HashSet;
use std::io::Cursor;

use calmtoad::desktop_mcp::{
    AuditReport, CoverageSummary, CrawlState, CrawlStatus, CrawlSummary, DesktopCommand,
    DesktopError, DesktopPayload, ErrorCode, EvidenceFact, EvidenceMode, EvidencePage,
    ExportFormat, ExportState, ExportStatus, FindingCategory, FindingPage, FindingPriority,
    FindingSummary, IpcRequest, IpcResponse, OverviewCounts, UrlEvidence,
};
use calmtoad::desktop_mcp_adapter::{
    AdapterConfig, DEFAULT_MCP_PROTOCOL_VERSION, DEFAULT_START_PAGE_LIMIT, DesktopTransport,
    MAX_PAGE_ITEMS, MAX_TOOL_RESULT_BYTES, SessionFileTransport, TransportFailure, serve,
};
use serde_json::{Value, json};

struct FakeDesktop<F> {
    requests: Vec<IpcRequest>,
    handler: F,
}

impl<F> DesktopTransport for FakeDesktop<F>
where
    F: FnMut(&IpcRequest) -> Result<IpcResponse, TransportFailure>,
{
    fn exchange(&mut self, request: IpcRequest) -> Result<IpcResponse, TransportFailure> {
        self.requests.push(request.clone());
        (self.handler)(&request)
    }
}

struct Run {
    responses: Vec<Value>,
    stdout: String,
    stderr: String,
    requests: Vec<IpcRequest>,
}

fn initialize(id: i64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": DEFAULT_MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "desktop-mcp-test", "version": "1"},
        },
    })
}

fn initialized_notification() -> Value {
    json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
}

fn call(id: i64, name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments},
    })
}

fn with_init(rest: Vec<Value>) -> Vec<String> {
    let mut messages = vec![initialize(1), initialized_notification()];
    messages.extend(rest);
    messages.iter().map(Value::to_string).collect()
}

fn run_lines<F>(lines: Vec<String>, handler: F) -> Run
where
    F: FnMut(&IpcRequest) -> Result<IpcResponse, TransportFailure>,
{
    run_lines_with_config(lines, handler, AdapterConfig::new("test-token"))
}

fn run_lines_with_config<F>(lines: Vec<String>, handler: F, config: AdapterConfig) -> Run
where
    F: FnMut(&IpcRequest) -> Result<IpcResponse, TransportFailure>,
{
    let mut input = String::new();
    for line in lines {
        input.push_str(&line);
        input.push('\n');
    }
    let mut reader = Cursor::new(input.into_bytes());
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut fake = FakeDesktop {
        requests: Vec::new(),
        handler,
    };
    serve(&mut reader, &mut stdout, &mut stderr, &mut fake, config).expect("adapter loop");

    let stdout = String::from_utf8(stdout).expect("stdout is utf-8");
    let responses = parse_stdout(&stdout);
    Run {
        responses,
        stdout,
        stderr: String::from_utf8(stderr).expect("stderr is utf-8"),
        requests: fake.requests,
    }
}

fn parse_stdout(stdout: &str) -> Vec<Value> {
    assert!(
        stdout.is_empty() || stdout.ends_with('\n'),
        "stdout must end with a newline: {stdout:?}"
    );
    let mut responses = Vec::new();
    for line in stdout.lines() {
        assert!(!line.is_empty(), "stdout must not contain blank lines");
        let value: Value = serde_json::from_str(line)
            .unwrap_or_else(|error| panic!("stdout line is not JSON: {line:?}: {error}"));
        assert_eq!(value["jsonrpc"], "2.0", "not a JSON-RPC message: {line}");
        assert!(value.get("id").is_some(), "response has no id: {line}");
        let has_result = value.get("result").is_some();
        let has_error = value.get("error").is_some();
        assert!(
            has_result ^ has_error,
            "response needs exactly one of result or error: {line}"
        );
        responses.push(value);
    }
    responses
}

fn tool_result(response: &Value) -> &Value {
    response
        .get("result")
        .unwrap_or_else(|| panic!("expected a tool result: {response}"))
}

fn tool_data(response: &Value) -> &Value {
    let result = tool_result(response);
    assert_eq!(result["isError"], false, "tool failed: {response}");
    let data = &result["structuredContent"]["data"];
    assert!(data.is_object(), "unexpected tool data: {response}");
    data
}

fn success(request: &IpcRequest, payload: DesktopPayload) -> Result<IpcResponse, TransportFailure> {
    Ok(IpcResponse::Success {
        request_id: request.request_id.clone(),
        payload,
    })
}

fn failure(
    request: &IpcRequest,
    code: ErrorCode,
    message: &str,
) -> Result<IpcResponse, TransportFailure> {
    Ok(IpcResponse::Failure {
        request_id: request.request_id.clone(),
        error: DesktopError {
            code,
            message: message.to_string(),
        },
    })
}

fn status(request_id: &str, state: CrawlState) -> CrawlStatus {
    CrawlStatus {
        request_id: request_id.to_string(),
        state,
        run_id: None,
        site: "https://example.com/".to_string(),
        page_limit: 40,
        captured_pages: 0,
        stop_reason: None,
    }
}

fn summary(run_id: &str) -> CrawlSummary {
    CrawlSummary {
        run_id: run_id.to_string(),
        site: "https://example.com/".to_string(),
        page_limit: 40,
        outcome: "completed".to_string(),
        counts: OverviewCounts {
            pages: 12,
            response: 1,
            indexing: 0,
            titles: 2,
            meta_descriptions: 1,
            h1: 0,
            canonicals: 0,
            images: 3,
            links: 4,
            sitemaps: 0,
            accessibility: 0,
            structured_data: 0,
            content: 0,
        },
        coverage: CoverageSummary {
            incomplete: false,
            notes: Vec::new(),
        },
        findings: vec![calmtoad::desktop_mcp::FindingCount {
            key: "missing_title".to_string(),
            category: FindingCategory::Titles,
            title: "2 pages are missing titles".to_string(),
            affected_urls: 2,
            priority: FindingPriority::FixNext,
        }],
    }
}

#[test]
fn initialize_and_tools_list_advertises_the_desktop_tools_and_seo_skills() {
    let mut lines = with_init(vec![json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
    })]);
    lines.push(
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list",
            "params": {"cursor": null},
        })
        .to_string(),
    );

    let run = run_lines(lines, |_| Err(TransportFailure::Unavailable));
    assert!(run.requests.is_empty(), "tools/list must not reach desktop");

    let init = &run.responses[0]["result"];
    assert_eq!(init["protocolVersion"], DEFAULT_MCP_PROTOCOL_VERSION);
    assert_eq!(init["capabilities"]["tools"]["listChanged"], false);
    assert_eq!(init["capabilities"]["resources"], json!({}));
    assert!(
        init["instructions"]
            .as_str()
            .unwrap()
            .contains("get_seo_skill")
    );
    assert_eq!(init["serverInfo"]["name"], "calmtoad-desktop-mcp");

    let tools = run.responses[1]["result"]["tools"]
        .as_array()
        .expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(
        names,
        [
            "start_crawl",
            "get_crawl_status",
            "cancel_crawl",
            "get_crawl_summary",
            "list_findings",
            "get_finding_evidence",
            "get_audit_report",
            "export_crawl",
            "get_export_status",
            "get_seo_skill",
        ]
    );

    for tool in tools {
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert!(schema["required"].is_array());
        assert!(
            tool["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
        let output_schema = &tool["outputSchema"];
        assert_eq!(output_schema["type"], "object", "{tool}");
        assert_eq!(output_schema["required"], json!(["ok"]), "{tool}");
        assert!(
            output_schema["properties"]["error"].is_object(),
            "output schema must describe the error envelope"
        );
    }

    let start = tools
        .iter()
        .find(|tool| tool["name"] == "start_crawl")
        .expect("start_crawl");
    assert_eq!(
        start["inputSchema"]["required"],
        json!(["seed_url", "request_key"])
    );
    assert_eq!(
        start["inputSchema"]["properties"]["page_limit"]["default"],
        DEFAULT_START_PAGE_LIMIT
    );
    let status = tools
        .iter()
        .find(|tool| tool["name"] == "get_crawl_status")
        .expect("get_crawl_status");
    assert_eq!(
        status["inputSchema"]["properties"]["wait_seconds"]["maximum"],
        30
    );
    let report = tools
        .iter()
        .find(|tool| tool["name"] == "get_audit_report")
        .expect("get_audit_report");
    assert_eq!(report["annotations"]["readOnlyHint"], true);
    assert_eq!(report["inputSchema"]["required"], json!(["run_id"]));
    let list = tools
        .iter()
        .find(|tool| tool["name"] == "list_findings")
        .expect("list_findings");
    assert_eq!(list["inputSchema"]["required"], json!(["run_id"]));
    assert_eq!(
        list["inputSchema"]["properties"]["limit"]["maximum"],
        MAX_PAGE_ITEMS
    );
    assert_eq!(
        run.responses[2]["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        10
    );
}

#[test]
fn seo_skills_are_discoverable_and_readable_without_a_desktop_session() {
    let skill_names = [
        "technical-seo-audit",
        "indexability-diagnosis",
        "redirect-and-link-qa",
        "on-page-seo",
        "aeo-readiness",
        "verify-seo-fixes",
    ];
    let mut requests = vec![
        json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "resources/templates/list"}),
        call(4, "get_seo_skill", json!({})),
    ];
    for (index, name) in skill_names.iter().enumerate() {
        let id = 5 + 2 * index as i64;
        requests.push(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "resources/read",
            "params": {"uri": format!("calmtoad://skills/{name}/SKILL.md")},
        }));
        requests.push(call(id + 1, "get_seo_skill", json!({"name": name})));
    }
    let run = run_lines(with_init(requests), |_| Err(TransportFailure::Unavailable));
    assert!(run.requests.is_empty());

    let resources = run.responses[1]["result"]["resources"].as_array().unwrap();
    assert_eq!(resources.len(), skill_names.len());
    assert_eq!(run.responses[2]["result"], json!({"resourceTemplates": []}));
    assert_eq!(tool_data(&run.responses[3])["skills"], json!(resources));
    for (index, name) in skill_names.iter().enumerate() {
        let resource = &resources[index];
        let read = &run.responses[4 + 2 * index]["result"]["contents"][0];
        let result = &run.responses[5 + 2 * index];
        let data = tool_data(result);
        assert_eq!(resource["name"], *name);
        assert_eq!(resource["mimeType"], "text/markdown");
        assert_eq!(read["uri"], resource["uri"]);
        assert_eq!(read["mimeType"], resource["mimeType"]);
        assert_eq!(&data["skill"], resource);
        assert_eq!(read["text"], data["markdown"]);
        assert_eq!(tool_result(result)["content"][0]["text"], read["text"]);

        let markdown = read["text"].as_str().unwrap();
        let mut lines = markdown.lines();
        assert_eq!(lines.next(), Some("---"));
        assert_eq!(lines.next(), Some(format!("name: {name}").as_str()));
        assert!(markdown.contains("## Working with Calm Toad Desktop MCP"));
        assert!(serde_json::to_vec(tool_result(result)).unwrap().len() < MAX_TOOL_RESULT_BYTES);
    }
}

#[test]
fn seo_skill_discovery_rejects_unknown_resources_and_invalid_arguments() {
    let requests = vec![
        json!({"jsonrpc": "2.0", "id": 2, "method": "resources/read", "params": {"uri": "file:///etc/hosts"}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "resources/read", "params": {"uri": 1}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "resources/list", "params": {"cursor": "unknown"}}),
        call(5, "get_seo_skill", json!({"name": "unknown"})),
        call(6, "get_seo_skill", json!({"name": true})),
        call(7, "get_seo_skill", json!({"path": "/etc/hosts"})),
    ];
    let run = run_lines(with_init(requests), |_| Err(TransportFailure::Unavailable));
    assert!(run.requests.is_empty());
    assert_eq!(run.responses[1]["error"]["code"], -32002);
    for response in &run.responses[2..=3] {
        assert_eq!(response["error"]["code"], -32602);
    }
    for response in &run.responses[4..] {
        let result = tool_result(response);
        assert_eq!(result["isError"], true);
        assert_eq!(
            result["structuredContent"]["error"]["code"],
            "invalid_params"
        );
        assert!(
            result["structuredContent"]["error"]["field"]
                .as_str()
                .is_some()
        );
    }
    assert_eq!(
        run.responses[4]["result"]["structuredContent"]["error"]["field"],
        "name"
    );
    assert_eq!(
        run.responses[6]["result"]["structuredContent"]["error"]["field"],
        "path"
    );
}

#[test]
fn start_crawl_forwards_the_typed_request_and_preserves_the_idempotency_key() {
    let lines = with_init(vec![
        call(
            2,
            "start_crawl",
            json!({
                "seed_url": "https://example.com/",
                "page_limit": 40,
                "request_key": "client-key-1",
            }),
        ),
        call(
            3,
            "start_crawl",
            json!({
                "seed_url": "https://example.com/",
                "page_limit": 40,
                "request_key": "client-key-1",
            }),
        ),
    ]);

    let run = run_lines(lines, |request| {
        let DesktopCommand::StartCrawl {
            request_key,
            seed_url,
            page_limit,
        } = &request.command
        else {
            panic!("unexpected command: {:?}", request.command);
        };
        assert_eq!(request_key, "client-key-1");
        assert_eq!(seed_url, "https://example.com/");
        assert_eq!(*page_limit, 40);
        success(
            request,
            DesktopPayload::CrawlRequest {
                request_id: "crawl-1".to_string(),
                status: status("crawl-1", CrawlState::Running),
                replaces_run_id: Some("run-0".to_string()),
            },
        )
    });

    assert_eq!(run.requests.len(), 2);
    assert_eq!(run.requests[0].protocol_version, 1);
    assert_eq!(run.requests[0].access_token, "test-token");
    assert_ne!(run.requests[0].request_id, run.requests[1].request_id);
    assert!(matches!(
        run.requests[0].command,
        DesktopCommand::StartCrawl {
            request_key: ref key,
            ..
        } if key == "client-key-1"
    ));
    assert!(matches!(
        run.requests[1].command,
        DesktopCommand::StartCrawl {
            request_key: ref key,
            ..
        } if key == "client-key-1"
    ));

    let first = tool_data(&run.responses[1]);
    assert_eq!(first["request_id"], "crawl-1");
    assert_eq!(first["status"]["state"], "running");
    assert_eq!(first["replaces_run_id"], "run-0");
    assert_eq!(tool_data(&run.responses[2])["request_id"], "crawl-1");
    assert!(!run.stdout.contains("test-token"));
}

#[test]
fn start_crawl_defaults_page_limit_and_accepts_a_missing_replaces_run() {
    let lines = with_init(vec![call(
        2,
        "start_crawl",
        json!({"seed_url": "https://example.com/", "request_key": "key-default"}),
    )]);
    let run = run_lines(lines, |request| {
        let DesktopCommand::StartCrawl { page_limit, .. } = &request.command else {
            panic!("unexpected command: {:?}", request.command);
        };
        assert_eq!(*page_limit, DEFAULT_START_PAGE_LIMIT);
        success(
            request,
            DesktopPayload::CrawlRequest {
                request_id: "crawl-1".to_string(),
                status: status("crawl-1", CrawlState::Running),
                replaces_run_id: None,
            },
        )
    });
    let data = tool_data(&run.responses[1]);
    assert_eq!(data["replaces_run_id"], Value::Null);
    assert_eq!(data["status"]["state"], "running");
}

fn findings(count: usize) -> Vec<FindingSummary> {
    (0..count)
        .map(|index| FindingSummary {
            id: format!("finding-{index:03}"),
            category: FindingCategory::Titles,
            url: format!("https://example.com/page/{index}"),
            title: Some(format!("Page {index}")),
            summary: "Title is missing or empty.".to_string(),
            affected_urls: 1,
            priority: FindingPriority::FixNext,
            fix_steps: vec!["Add a unique title.".to_string()],
            evidence_mode: EvidenceMode::Urls,
        })
        .collect()
}

fn findings_reply(
    request: &IpcRequest,
    all: &[FindingSummary],
) -> Result<IpcResponse, TransportFailure> {
    let DesktopCommand::ListFindings { cursor, .. } = &request.command else {
        panic!("unexpected command: {:?}", request.command);
    };
    let (start, end, next) = match cursor.as_deref() {
        None => (0, 100, Some("desk-1")),
        Some("desk-1") => (100, 200, Some("desk-2")),
        Some("desk-2") => (200, 250, None),
        other => panic!("unexpected desktop cursor: {other:?}"),
    };
    success(
        request,
        DesktopPayload::Findings {
            page: FindingPage {
                run_id: "run-1".to_string(),
                items: all[start..end].to_vec(),
                next_cursor: next.map(str::to_string),
            },
        },
    )
}

#[test]
fn list_findings_pages_are_bounded_and_cover_every_item_once() {
    let all = findings(250);
    let mut cursor: Option<String> = None;
    let mut seen = Vec::new();
    let mut page_count = 0;

    loop {
        let lines = with_init(vec![call(
            2,
            "list_findings",
            json!({"run_id": "run-1", "limit": 30, "cursor": cursor}),
        )]);
        let run = run_lines(lines, |request| findings_reply(request, &all));
        assert_eq!(run.requests.len(), 1);
        assert!(matches!(
            run.requests[0].command,
            DesktopCommand::ListFindings {
                run_id: ref id,
                ..
            } if id == "run-1"
        ));

        let data = tool_data(&run.responses[1]);
        let text = tool_result(&run.responses[1])["content"][0]["text"]
            .as_str()
            .expect("JSON for text-only clients");
        assert_eq!(&serde_json::from_str::<Value>(text).unwrap(), data);
        let items = data["items"].as_array().expect("items");
        for item in items {
            assert_eq!(item["priority"], "fix_next");
            assert_eq!(item["fix_steps"], json!(["Add a unique title."]));
            assert_eq!(item["evidence_mode"], "urls");
        }
        assert!(items.len() <= 30, "page exceeded the requested limit");
        assert!(
            serde_json::to_vec(&run.responses[1]).unwrap().len() <= MAX_TOOL_RESULT_BYTES,
            "tool result exceeded the byte bound"
        );
        for item in items {
            seen.push(item["id"].as_str().expect("finding id").to_string());
        }

        page_count += 1;
        assert!(page_count < 20, "pagination did not terminate");
        cursor = data["next_cursor"].as_str().map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }

    assert_eq!(seen.len(), 250);
    assert_eq!(seen.iter().collect::<HashSet<_>>().len(), 250);
    assert_eq!(page_count, 10);
}

fn evidence_reply(request: &IpcRequest) -> Result<IpcResponse, TransportFailure> {
    let DesktopCommand::GetFindingEvidence { cursor, .. } = &request.command else {
        panic!("unexpected command: {:?}", request.command);
    };
    let (start, end, next) = match cursor.as_deref() {
        None => (0, 5, Some("ev-1")),
        Some("ev-1") => (5, 10, Some("ev-2")),
        Some("ev-2") => (10, 15, None),
        other => panic!("unexpected desktop cursor: {other:?}"),
    };
    let items = (start..end)
        .map(|index| UrlEvidence {
            url: format!("https://example.com/evidence/{index}?q={index}"),
            facts: (0..40)
                .map(|fact| EvidenceFact {
                    label: if fact == 0 {
                        "Authorization".to_string()
                    } else if fact == 1 {
                        "Markup".to_string()
                    } else {
                        format!("Fact {fact}")
                    },
                    value: if fact == 0 {
                        "Bearer secret".to_string()
                    } else if fact == 1 {
                        "<script>alert(1)</script>".to_string()
                    } else {
                        "x".repeat(2000)
                    },
                })
                .collect(),
        })
        .collect();
    success(
        request,
        DesktopPayload::FindingEvidence {
            page: EvidencePage {
                run_id: "run-1".to_string(),
                finding_id: "finding-001".to_string(),
                items,
                next_cursor: next.map(str::to_string),
                evidence_mode: EvidenceMode::Urls,
            },
        },
    )
}

#[test]
fn evidence_pages_bound_urls_facts_and_string_lengths() {
    let mut cursor: Option<String> = None;
    let mut urls = Vec::new();
    let mut page_count = 0;

    loop {
        let lines = with_init(vec![call(
            2,
            "get_finding_evidence",
            json!({
                "run_id": "run-1",
                "finding_id": "finding-001",
                "limit": 2,
                "cursor": cursor,
            }),
        )]);
        let run = run_lines(lines, evidence_reply);
        assert!(!run.stdout.contains("<script"));
        assert!(!run.stdout.contains("Bearer secret"));
        assert!(!run.stdout.contains("alert(1)"));
        let data = tool_data(&run.responses[1]);
        let text = tool_result(&run.responses[1])["content"][0]["text"]
            .as_str()
            .expect("JSON for text-only clients");
        assert_eq!(&serde_json::from_str::<Value>(text).unwrap(), data);
        assert_eq!(data["evidence_mode"], "urls");
        let items = data["items"].as_array().expect("evidence items");
        assert!(items.len() <= 2);
        assert!(serde_json::to_vec(&run.responses[1]).unwrap().len() <= MAX_TOOL_RESULT_BYTES);

        for item in items {
            urls.push(item["url"].as_str().expect("evidence url").to_string());
            let facts = item["facts"].as_array().expect("facts");
            assert!(facts.len() <= 32, "facts per URL must be bounded");
            for fact in facts {
                let value = fact["value"].as_str().expect("fact value");
                assert!(value.chars().count() <= 512, "fact value must be bounded");
            }
        }

        page_count += 1;
        assert!(page_count < 20, "pagination did not terminate");
        cursor = data["next_cursor"].as_str().map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }

    assert_eq!(urls.len(), 15);
    assert_eq!(urls.iter().collect::<HashSet<_>>().len(), 15);
    assert_eq!(page_count, 9);
}

#[test]
fn get_crawl_status_long_polls_until_the_crawl_stops() {
    let lines = with_init(vec![call(
        2,
        "get_crawl_status",
        json!({"request_id": "crawl-1", "wait_seconds": 5}),
    )]);
    let mut polls = 0;
    let run = run_lines(lines, |request| {
        polls += 1;
        let state = if polls < 3 {
            CrawlState::Running
        } else {
            CrawlState::Completed
        };
        success(
            request,
            DesktopPayload::CrawlStatus {
                status: status("crawl-1", state),
            },
        )
    });
    let data = tool_data(&run.responses[1]);
    assert_eq!(data["status"]["state"], "completed");
    assert_eq!(data["timed_out"], false);
    assert_eq!(run.requests.len(), 3);

    let lines = with_init(vec![call(
        2,
        "get_crawl_status",
        json!({"request_id": "crawl-1"}),
    )]);
    let mut polls = 0;
    let run = run_lines(lines, |request| {
        polls += 1;
        success(
            request,
            DesktopPayload::CrawlStatus {
                status: status("crawl-1", CrawlState::Running),
            },
        )
    });
    assert_eq!(run.requests.len(), 1, "wait_seconds 0 must not long-poll");
    assert_eq!(polls, 1);
    assert_eq!(tool_data(&run.responses[1])["timed_out"], false);
}

#[test]
fn get_audit_report_returns_inline_markdown_and_structured_content() {
    let lines = with_init(vec![call(
        2,
        "get_audit_report",
        json!({"run_id": "run-1"}),
    )]);
    let markdown = "# SEO audit report — https://example.com/\n\nNo findings.\n";
    let run = run_lines(lines, |request| {
        let DesktopCommand::GetAuditReport { run_id } = &request.command else {
            panic!("unexpected command: {:?}", request.command);
        };
        assert_eq!(run_id, "run-1");
        success(
            request,
            DesktopPayload::AuditReport {
                report: AuditReport {
                    run_id: "run-1".to_string(),
                    markdown: markdown.to_string(),
                    truncated: false,
                },
            },
        )
    });
    let result = tool_result(&run.responses[1]);
    assert_eq!(result["isError"], false);
    assert_eq!(result["content"][0]["text"], markdown);
    let data = tool_data(&run.responses[1]);
    assert_eq!(data["run_id"], "run-1");
    assert_eq!(data["markdown"], markdown);
    assert_eq!(data["truncated"], false);
}

#[test]
fn summary_only_evidence_is_labelled_in_the_response() {
    let lines = with_init(vec![call(
        2,
        "get_finding_evidence",
        json!({"run_id": "run-1", "finding_id": "run-1:content_same"}),
    )]);
    let run = run_lines(lines, |request| {
        success(
            request,
            DesktopPayload::FindingEvidence {
                page: EvidencePage {
                    run_id: "run-1".to_string(),
                    finding_id: "run-1:content_same".to_string(),
                    items: Vec::new(),
                    next_cursor: None,
                    evidence_mode: EvidenceMode::SummaryOnly,
                },
            },
        )
    });
    let data = tool_data(&run.responses[1]);
    assert_eq!(data["evidence_mode"], "summary_only");
    assert_eq!(data["items"], json!([]));
}

#[test]
fn desktop_error_codes_are_preserved_and_messages_are_redacted() {
    let codes = vec![
        ErrorCode::InvalidRequest,
        ErrorCode::UnsupportedVersion,
        ErrorCode::Unauthenticated,
        ErrorCode::Disconnected,
        ErrorCode::AppUnavailable,
        ErrorCode::AppNotRunning,
        ErrorCode::McpDisabled,
        ErrorCode::Busy,
        ErrorCode::Declined,
        ErrorCode::Expired,
        ErrorCode::StaleRun,
        ErrorCode::NotFound,
        ErrorCode::Unsupported,
        ErrorCode::Internal,
    ];
    let expected: Vec<String> = codes
        .iter()
        .map(|code| {
            serde_json::to_value(code)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    let calls: Vec<Value> = (0..codes.len())
        .map(|index| {
            call(
                index as i64 + 2,
                "get_crawl_status",
                json!({"request_id": "crawl-1"}),
            )
        })
        .collect();
    let lines = with_init(calls);
    let mut queue = codes;
    let run = run_lines(lines, move |request| {
        let code = queue.remove(0);
        failure(request, code, "<b>bad</b> token=secret")
    });

    assert_eq!(run.requests.len(), expected.len());
    for (index, expected_code) in expected.iter().enumerate() {
        let response = &run.responses[index + 1];
        let result = tool_result(response);
        assert_eq!(
            result["isError"], true,
            "desktop error must be a tool error"
        );
        assert_eq!(result["structuredContent"]["ok"], false);
        assert_eq!(
            result["structuredContent"]["error"]["code"], *expected_code,
            "typed error code must be preserved"
        );
        assert_eq!(
            result["structuredContent"]["error"]["message"],
            "[redacted: html]"
        );
    }
    assert!(!run.stdout.contains("secret"));
    assert!(!run.stdout.contains("<b>"));
    assert!(!run.stdout.contains("test-token"));
}

#[test]
fn transport_and_payload_failures_map_to_stable_typed_errors() {
    let lines = with_init(vec![
        call(2, "get_crawl_status", json!({"request_id": "crawl-1"})),
        call(3, "get_crawl_status", json!({"request_id": "crawl-1"})),
        call(4, "get_crawl_status", json!({"request_id": "crawl-1"})),
        call(5, "get_crawl_status", json!({"request_id": "crawl-1"})),
        call(6, "get_crawl_status", json!({"request_id": "crawl-1"})),
    ]);
    let mut call_index = 0;
    let run = run_lines(lines, move |request| {
        call_index += 1;
        match call_index {
            1 => Err(TransportFailure::Unavailable),
            2 => Err(TransportFailure::Disconnected),
            3 => Err(TransportFailure::Protocol("socket said no".into())),
            4 => Ok(IpcResponse::Success {
                request_id: "wrong-request-id".to_string(),
                payload: DesktopPayload::CrawlStatus {
                    status: status("crawl-1", CrawlState::Running),
                },
            }),
            _ => success(
                request,
                DesktopPayload::CrawlSummary {
                    summary: summary("run-1"),
                },
            ),
        }
    });

    let expected = [
        "app_not_running",
        "disconnected",
        "internal",
        "internal",
        "internal",
    ];
    for (index, code) in expected.iter().enumerate() {
        let result = tool_result(&run.responses[index + 1]);
        assert_eq!(result["isError"], true);
        assert_eq!(result["structuredContent"]["error"]["code"], *code);
    }
}

#[test]
fn missing_session_file_explains_whether_mcp_is_disabled_or_the_app_is_not_running() {
    let dir = tempfile::tempdir().expect("temp dir");
    let request = IpcRequest {
        protocol_version: 1,
        request_id: "req-1".to_string(),
        access_token: "placeholder".to_string(),
        command: DesktopCommand::GetCrawlStatus {
            request_id: "crawl-1".to_string(),
        },
    };
    let mut transport = SessionFileTransport::new(dir.path().join("missing.json"));
    assert_eq!(
        transport.exchange(request.clone()).unwrap_err(),
        TransportFailure::McpDisabled,
        "no settings means the app was never opened with AI access on"
    );

    let settings_dir = dir.path().join("updates");
    std::fs::create_dir_all(&settings_dir).expect("settings dir");
    std::fs::write(
        settings_dir.join("updates.json"),
        json!({"desktop_mcp_enabled": false}).to_string(),
    )
    .expect("disabled settings");
    assert_eq!(
        transport.exchange(request.clone()).unwrap_err(),
        TransportFailure::McpDisabled
    );

    std::fs::write(
        settings_dir.join("updates.json"),
        json!({"desktop_mcp_enabled": true}).to_string(),
    )
    .expect("enabled settings");
    assert_eq!(
        transport.exchange(request).unwrap_err(),
        TransportFailure::Unavailable
    );
}

#[test]
fn invalid_arguments_are_rejected_before_forwarding() {
    let mut lines = with_init(vec![
        call(
            2,
            "start_crawl",
            json!({"page_limit": 40, "request_key": "key-1"}),
        ),
        call(
            3,
            "start_crawl",
            json!({"seed_url": "ftp://example.com/", "page_limit": 40, "request_key": "key-1"}),
        ),
        call(
            4,
            "start_crawl",
            json!({"seed_url": "https://user:pass@example.com/", "page_limit": 40, "request_key": "key-1"}),
        ),
        call(
            5,
            "start_crawl",
            json!({"seed_url": "https://example.com/", "page_limit": 0, "request_key": "key-1"}),
        ),
        call(
            6,
            "start_crawl",
            json!({"seed_url": "https://example.com/", "page_limit": 1.5, "request_key": "key-1"}),
        ),
        call(
            7,
            "start_crawl",
            json!({"seed_url": "https://example.com/", "page_limit": 40, "request_key": ""}),
        ),
        call(
            8,
            "start_crawl",
            json!({"seed_url": "https://example.com/", "page_limit": 40, "request_key": "key-1", "extra": true}),
        ),
        call(9, "get_crawl_status", json!({"request_id": "has space"})),
        call(
            10,
            "list_findings",
            json!({"run_id": "run-1", "filter": "nope"}),
        ),
        call(
            11,
            "list_findings",
            json!({"run_id": "run-1", "limit": 101}),
        ),
        call(
            12,
            "list_findings",
            json!({"run_id": "run-1", "cursor": "not-base64"}),
        ),
        call(
            13,
            "export_crawl",
            json!({"run_id": "run-1", "format": "pdf"}),
        ),
        call(14, "get_export_status", json!({})),
        call(15, "not_a_tool", json!({})),
    ]);
    lines.push(
        json!({
            "jsonrpc": "2.0",
            "id": 16,
            "method": "tools/call",
            "params": {"name": "get_crawl_status", "arguments": []},
        })
        .to_string(),
    );
    lines.push(
        json!({
            "jsonrpc": "2.0",
            "id": 17,
            "method": "tools/call",
            "params": {"arguments": {}},
        })
        .to_string(),
    );

    let run = run_lines(lines, |_| {
        panic!("invalid arguments must not reach the desktop")
    });
    assert!(run.requests.is_empty());
    assert_eq!(run.responses.len(), 17);
    for response in &run.responses[1..=14] {
        let result = tool_result(response);
        assert_eq!(result["isError"], true, "{response}");
        assert_eq!(result["structuredContent"]["ok"], false, "{response}");
        assert_eq!(
            result["structuredContent"]["error"]["code"], "invalid_params",
            "{response}"
        );
        assert!(
            result["structuredContent"]["error"]["message"]
                .as_str()
                .is_some_and(|message| !message.is_empty()),
            "{response}"
        );
        assert!(
            result["structuredContent"]["error"]["field"]
                .as_str()
                .is_some_and(|field| !field.is_empty()),
            "argument errors must name the field: {response}"
        );
    }
    let field_of = |index: usize| {
        run.responses[index + 1]["result"]["structuredContent"]["error"]["field"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(field_of(0), "seed_url");
    assert_eq!(field_of(1), "seed_url");
    assert_eq!(field_of(6), "extra");
    assert_eq!(field_of(8), "filter");
    assert_eq!(field_of(11), "format");
    assert_eq!(field_of(13), "name");
    // Protocol-level envelope errors remain JSON-RPC `Invalid params`.
    for response in &run.responses[15..] {
        assert_eq!(response["error"]["code"], -32602, "{response}");
        assert_eq!(response["error"]["data"]["code"], "invalid_request");
    }
}

#[test]
fn stdout_contains_only_json_rpc_messages() {
    let mut lines = with_init(vec![
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "unknown/method"}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "ping"}),
        call(5, "get_crawl_status", json!({"request_id": "crawl-1"})),
    ]);
    lines.push("{".to_string());
    lines.push(String::new());
    lines.push("[]".to_string());
    lines.push(json!({"jsonrpc": "2.0", "method": "notifications/unknown"}).to_string());
    lines.push(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string());

    let run = run_lines(lines, |request| {
        success(
            request,
            DesktopPayload::CrawlStatus {
                status: status("crawl-1", CrawlState::Running),
            },
        )
    });

    assert!(!run.stdout.contains("calmtoad-mcp:"));
    assert!(!run.stdout.contains("test-token"));
    assert!(run.stderr.contains("calmtoad-mcp:"));
    assert!(run.stderr.contains("not valid JSON"));
    assert!(run.stderr.contains("Method not found"));

    assert_eq!(run.responses.len(), 7);
    let parse_error = run
        .responses
        .iter()
        .find(|response| response["error"]["code"] == -32700)
        .expect("parse error response");
    assert!(parse_error["id"].is_null());
    let batch_error = run
        .responses
        .iter()
        .find(|response| response["error"]["code"] == -32600)
        .expect("batch rejection");
    assert!(batch_error["id"].is_null());
    let method_error = run
        .responses
        .iter()
        .find(|response| response["error"]["code"] == -32601)
        .expect("method not found");
    assert_eq!(method_error["error"]["data"]["code"], "method_not_found");
    let ping = run
        .responses
        .iter()
        .find(|response| response["id"] == 4)
        .expect("ping response");
    assert_eq!(ping["result"], json!({}));
}

#[test]
fn successful_tool_output_has_no_html_cookies_or_credentials() {
    let lines = with_init(vec![
        call(2, "get_crawl_summary", json!({"run_id": "run-1"})),
        call(3, "list_findings", json!({"run_id": "run-1"})),
        call(
            4,
            "get_finding_evidence",
            json!({"run_id": "run-1", "finding_id": "finding-1"}),
        ),
    ]);

    let run = run_lines(lines, |request| match &request.command {
        DesktopCommand::GetCrawlSummary { .. } => success(
            request,
            DesktopPayload::CrawlSummary {
                summary: CrawlSummary {
                    run_id: "run-1".to_string(),
                    site: "https://user:pass@example.com/?token=abc&ok=1".to_string(),
                    page_limit: 40,
                    outcome: "<script>alert(1)</script>".to_string(),
                    counts: OverviewCounts::default(),
                    coverage: CoverageSummary {
                        incomplete: true,
                        notes: vec![
                            "<div>note</div>".to_string(),
                            "Authorization: Bearer abc".to_string(),
                        ],
                    },
                    findings: Vec::new(),
                },
            },
        ),
        DesktopCommand::ListFindings { .. } => success(
            request,
            DesktopPayload::Findings {
                page: FindingPage {
                    run_id: "run-1".to_string(),
                    items: vec![FindingSummary {
                        id: "finding-1".to_string(),
                        category: FindingCategory::Titles,
                        url: "https://example.com/?api_key=secret&q=1".to_string(),
                        title: Some("<img src=x onerror=alert(1)>".to_string()),
                        summary: "Cookie: session=abc".to_string(),
                        affected_urls: 1,
                        priority: FindingPriority::FixNext,
                        fix_steps: vec!["Use <b>safe</b> text".to_string()],
                        evidence_mode: EvidenceMode::Urls,
                    }],
                    next_cursor: None,
                },
            },
        ),
        DesktopCommand::GetFindingEvidence { .. } => success(
            request,
            DesktopPayload::FindingEvidence {
                page: EvidencePage {
                    run_id: "run-1".to_string(),
                    finding_id: "finding-1".to_string(),
                    items: vec![UrlEvidence {
                        url: "https://example.com/?token=abc".to_string(),
                        facts: vec![
                            EvidenceFact {
                                label: "Authorization".to_string(),
                                value: "Bearer abc".to_string(),
                            },
                            EvidenceFact {
                                label: "Title".to_string(),
                                value: "<b>hi</b>".to_string(),
                            },
                            EvidenceFact {
                                label: "Note".to_string(),
                                value: "token=abc".to_string(),
                            },
                            EvidenceFact {
                                label: "Plain".to_string(),
                                value: "safe".to_string(),
                            },
                        ],
                    }],
                    next_cursor: None,
                    evidence_mode: EvidenceMode::Urls,
                },
            },
        ),
        other => panic!("unexpected command: {other:?}"),
    });

    assert_eq!(run.responses.len(), 4);
    for response in &run.responses[1..] {
        assert_eq!(tool_result(response)["isError"], false);
    }
    for forbidden in [
        "<script",
        "<div",
        "<img",
        "<b>",
        "alert(1)",
        "session=abc",
        "Bearer abc",
        "api_key=secret",
        "user:pass",
    ] {
        assert!(
            !run.stdout.contains(forbidden),
            "stdout leaked {forbidden:?}: {}",
            run.stdout
        );
    }
    assert!(run.stdout.contains("[redacted: html]"));
    assert!(run.stdout.contains("[redacted: credential]"));
    assert!(run.stdout.contains("safe"));
}

#[test]
fn export_and_status_forward_the_typed_format_and_request() {
    let lines = with_init(vec![
        call(
            2,
            "export_crawl",
            json!({"run_id": "run-1", "format": "html"}),
        ),
        call(
            3,
            "get_export_status",
            json!({"export_request_id": "export-1"}),
        ),
        call(4, "cancel_crawl", json!({"request_id": "crawl-1"})),
        call(5, "get_crawl_summary", json!({"run_id": "run-1"})),
    ]);
    let run = run_lines(lines, |request| match &request.command {
        DesktopCommand::ExportCrawl { run_id, format } => {
            assert_eq!(run_id, "run-1");
            assert_eq!(*format, ExportFormat::Html);
            success(
                request,
                DesktopPayload::ExportRequest {
                    request_id: "export-1".to_string(),
                    status: ExportStatus {
                        request_id: "export-1".to_string(),
                        run_id: "run-1".to_string(),
                        format: ExportFormat::Html,
                        state: ExportState::AwaitingDestination,
                        message: None,
                    },
                },
            )
        }
        DesktopCommand::GetExportStatus { export_request_id } => {
            assert_eq!(export_request_id, "export-1");
            success(
                request,
                DesktopPayload::ExportStatus {
                    status: ExportStatus {
                        request_id: "export-1".to_string(),
                        run_id: "run-1".to_string(),
                        format: ExportFormat::Csv,
                        state: ExportState::Completed,
                        message: Some("Saved".to_string()),
                    },
                },
            )
        }
        DesktopCommand::CancelCrawl { request_id } => {
            assert_eq!(request_id, "crawl-1");
            success(
                request,
                DesktopPayload::Cancellation {
                    status: status("crawl-1", CrawlState::Stopped),
                },
            )
        }
        DesktopCommand::GetCrawlSummary { run_id } => {
            assert_eq!(run_id, "run-1");
            success(
                request,
                DesktopPayload::CrawlSummary {
                    summary: summary("run-1"),
                },
            )
        }
        other => panic!("unexpected command: {other:?}"),
    });

    assert_eq!(run.requests.len(), 4);
    assert_eq!(tool_data(&run.responses[1])["request_id"], "export-1");
    assert_eq!(
        tool_data(&run.responses[1])["status"]["state"],
        "awaiting_destination"
    );
    assert_eq!(tool_data(&run.responses[2])["status"]["state"], "completed");
    assert_eq!(tool_data(&run.responses[3])["status"]["state"], "stopped");
    let summary = &tool_data(&run.responses[4])["summary"];
    assert_eq!(summary["run_id"], "run-1");
    assert_eq!(summary["counts"]["sitemaps"], 0);
    assert_eq!(summary["counts"]["content"], 0);
    assert_eq!(summary["findings"][0]["key"], "missing_title");
    assert_eq!(summary["findings"][0]["priority"], "fix_next");
}

#[test]
fn initialize_negotiates_supported_versions_and_requires_initialization() {
    let lines = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "initialize",
            "params": {"protocolVersion": "9999-01-01", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}},
        })
        .to_string(),
        json!({"jsonrpc": "2.0", "id": 3, "method": "ping"}).to_string(),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}).to_string(),
    ];
    let run = run_lines(lines, |_| Err(TransportFailure::Unavailable));

    assert_eq!(run.responses.len(), 4);
    assert_eq!(run.responses[0]["error"]["code"], -32600);
    assert_eq!(run.responses[0]["error"]["data"]["code"], "not_initialized");
    assert_eq!(
        run.responses[1]["result"]["protocolVersion"],
        DEFAULT_MCP_PROTOCOL_VERSION
    );
    assert_eq!(run.responses[2]["result"], json!({}));
    assert_eq!(
        run.responses[3]["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        10
    );
}

#[cfg(unix)]
#[test]
fn session_file_transport_connects_and_uses_the_published_token() {
    use interprocess::TryClone;
    use interprocess::local_socket::traits::Listener as _;
    use interprocess::local_socket::{GenericNamespaced, ListenerOptions, ToNsName};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("temp dir");
    let endpoint = format!("calmtoad-test-{}", std::process::id());
    let name = endpoint
        .clone()
        .to_ns_name::<GenericNamespaced>()
        .expect("local socket name");
    let listener = ListenerOptions::new()
        .name(name)
        .create_sync()
        .expect("bind local socket");
    let server = std::thread::spawn(move || {
        let mut stream = listener.accept().expect("accept");
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
        let mut line = String::new();
        reader.read_line(&mut line).expect("read request");
        let request: IpcRequest = serde_json::from_str(&line).expect("typed request");
        let response = IpcResponse::Success {
            request_id: request.request_id.clone(),
            payload: DesktopPayload::CrawlStatus {
                status: status("crawl-1", CrawlState::Running),
            },
        };
        let mut frame = serde_json::to_vec(&response).expect("encode response");
        frame.push(b'\n');
        stream.write_all(&frame).expect("write response");
        request
    });

    let session_path = dir.path().join("desktop-mcp-session.json");
    std::fs::write(
        &session_path,
        json!({
            "socket_name": endpoint,
            "access_token": "session-token",
            "protocol_version": 1,
        })
        .to_string(),
    )
    .expect("write session");
    std::fs::set_permissions(&session_path, std::fs::Permissions::from_mode(0o600))
        .expect("private session permissions");

    let mut transport = SessionFileTransport::new(session_path);
    let response = transport
        .exchange(IpcRequest {
            protocol_version: 1,
            request_id: "req-1".to_string(),
            access_token: "placeholder".to_string(),
            command: DesktopCommand::GetCrawlStatus {
                request_id: "crawl-1".to_string(),
            },
        })
        .expect("exchange");
    let seen = server.join().expect("server thread");

    assert_eq!(seen.access_token, "session-token");
    assert_eq!(seen.request_id, "req-1");
    assert_eq!(seen.protocol_version, 1);
    assert!(matches!(
        response,
        IpcResponse::Success {
            payload: DesktopPayload::CrawlStatus { .. },
            ..
        }
    ));
}

#[cfg(unix)]
#[test]
fn session_file_transport_rejects_loose_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("temp dir");
    let session_path = dir.path().join("desktop-mcp-session.json");
    std::fs::write(
        &session_path,
        json!({"endpoint": "/tmp/unused.sock", "access_token": "token"}).to_string(),
    )
    .expect("write session");
    std::fs::set_permissions(&session_path, std::fs::Permissions::from_mode(0o644))
        .expect("set permissions");

    let mut transport = SessionFileTransport::new(session_path);
    let error = transport
        .exchange(IpcRequest {
            protocol_version: 1,
            request_id: "req-1".to_string(),
            access_token: "placeholder".to_string(),
            command: DesktopCommand::GetCrawlStatus {
                request_id: "crawl-1".to_string(),
            },
        })
        .unwrap_err();
    assert!(
        matches!(error, TransportFailure::Protocol(message) if message.contains("permissions"))
    );
}
