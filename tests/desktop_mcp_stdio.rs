//! Deterministic fake-desktop tests for the MCP stdio adapter.
//!
//! Every test drives the real stdio loop with in-memory streams and a fake `DesktopTransport`.
//! The fake records the typed `IpcRequest` values so forwarding, idempotency keys, pagination,
//! and error mapping are checked at the protocol boundary rather than through the desktop app.

use std::collections::HashSet;
use std::io::Cursor;

use calmtoad::desktop_mcp::{
    AgentBrief, AgentBriefFormat, AiReadinessSummary, AuditReport, BotAccessBot, BotAccessReport,
    BotAccessRule, BotAccessSnippet, BotAccessSummary, ChangedFinding, CompareFinding,
    ComparisonCoverage, CoverageGap, CoverageGapState, CoverageSummary, CrawlState, CrawlStatus,
    CrawlSummary, DesktopCommand, DesktopError, DesktopPayload, ErrorCode, EvidenceFact,
    EvidenceMode, EvidencePage, ExportFormat, ExportState, ExportStatus, FindingCategory,
    FindingPage, FindingPriority, FindingSummary, IpcRequest, IpcResponse, LinkInfo, LinkPage,
    NextAction, NextActionCounts, NextActionPage, OverviewCounts, PageExtraction, PageInfo,
    PagePage, RobotsMatrixSummary, RunComparison, RunInfo, StartCrawlCapture, UrlEvidence,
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
            ..OverviewCounts::default()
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
            affected: 2,
            unit: "pages".to_string(),
            priority: FindingPriority::FixNext,
        }],
        started_utc: None,
        finished_utc: None,
        stop_reason: None,
        capture: "html".to_string(),
        accessibility_checked: false,
        external_links_checked: false,
        depth: 3,
        use_sitemaps: true,
        url_list_mode: false,
        submitted_urls: 0,
        extraction_rules: Vec::new(),
        ai_readiness: None,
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
            "list_runs",
            "cancel_crawl",
            "get_crawl_summary",
            "list_findings",
            "get_finding_evidence",
            "get_audit_report",
            "list_pages",
            "list_links",
            "compare_runs",
            "export_crawl",
            "next_actions",
            "check_bot_access",
            "export_agent_brief",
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
        17
    );
    let runs = tools
        .iter()
        .find(|tool| tool["name"] == "list_runs")
        .expect("list_runs");
    assert_eq!(runs["annotations"]["readOnlyHint"], true);
    assert_eq!(runs["inputSchema"]["required"], json!([]));
    let next_actions = tools
        .iter()
        .find(|tool| tool["name"] == "next_actions")
        .expect("next_actions");
    assert_eq!(next_actions["annotations"]["readOnlyHint"], true);
    assert_eq!(next_actions["inputSchema"]["required"], json!(["run_id"]));
    assert_eq!(
        next_actions["inputSchema"]["properties"]["limit"]["maximum"],
        MAX_PAGE_ITEMS
    );
    let brief = tools
        .iter()
        .find(|tool| tool["name"] == "export_agent_brief")
        .expect("export_agent_brief");
    assert_eq!(brief["annotations"]["readOnlyHint"], true);
    assert_eq!(
        brief["inputSchema"]["required"],
        json!(["run_id", "format"])
    );
    assert_eq!(
        brief["inputSchema"]["properties"]["format"]["enum"],
        json!(["markdown", "json"])
    );
    let instructions = init["instructions"].as_str().unwrap();
    assert!(instructions.contains("next_actions"));
    assert!(instructions.contains("export_agent_brief"));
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
            ..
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
                deduplicated: false,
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
                deduplicated: false,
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
            affected: 1,
            unit: "pages".to_string(),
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
        assert!(!run.stdout.contains("[redacted: html]"));
        assert!(run.stdout.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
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
                    started_utc: None,
                    finished_utc: None,
                    stop_reason: None,
                    capture: "html".to_string(),
                    accessibility_checked: false,
                    external_links_checked: false,
                    depth: 3,
                    use_sitemaps: true,
                    url_list_mode: false,
                    submitted_urls: 0,
                    extraction_rules: Vec::new(),
                    ai_readiness: None,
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
                        affected: 1,
                        unit: "pages".to_string(),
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
    // Tag-like prose is escaped instead of redacting whole findings and fix steps.
    assert!(!run.stdout.contains("[redacted: html]"));
    assert!(run.stdout.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(run.stdout.contains("&lt;b&gt;safe&lt;/b&gt;"));
    assert!(run.stdout.contains("&lt;b&gt;hi&lt;/b&gt;"));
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
        DesktopCommand::ExportCrawl {
            run_id,
            format,
            destination,
        } => {
            assert!(destination.is_none());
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
        17
    );
}

#[test]
fn list_runs_lists_retained_runs_newest_first_with_current_run_id() {
    let lines = with_init(vec![call(2, "list_runs", json!({}))]);
    let run = run_lines(lines, |request| {
        assert!(matches!(request.command, DesktopCommand::ListRuns));
        success(
            request,
            DesktopPayload::Runs {
                runs: vec![
                    RunInfo {
                        run_id: "run-2".to_string(),
                        site: "https://example.com/".to_string(),
                        outcome: "completed".to_string(),
                        page_limit: 25,
                        captured_pages: 25,
                        findings_count: 3,
                        affected_urls: 7,
                        fix_first: 1,
                        fix_next: 1,
                        polish: 1,
                        is_current: true,
                        started_utc: None,
                        finished_utc: None,
                        stop_reason: None,
                        capture: "html".to_string(),
                        accessibility_checked: false,
                        external_links_checked: false,
                    },
                    RunInfo {
                        run_id: "run-1".to_string(),
                        site: "https://example.org/".to_string(),
                        outcome: "stopped".to_string(),
                        page_limit: 10,
                        captured_pages: 4,
                        findings_count: 0,
                        affected_urls: 0,
                        fix_first: 0,
                        fix_next: 0,
                        polish: 0,
                        is_current: false,
                        started_utc: None,
                        finished_utc: None,
                        stop_reason: None,
                        capture: "html".to_string(),
                        accessibility_checked: false,
                        external_links_checked: false,
                    },
                ],
            },
        )
    });
    assert_eq!(run.requests.len(), 1);
    let data = tool_data(&run.responses[1]);
    assert_eq!(data["current_run_id"], "run-2");
    assert_eq!(data["runs"][0]["run_id"], "run-2");
    assert_eq!(data["runs"][0]["is_current"], true);
    assert_eq!(data["runs"][0]["findings_count"], 3);
    assert_eq!(data["runs"][1]["run_id"], "run-1");
    assert_eq!(data["runs"][1]["is_current"], false);
    assert_eq!(data["runs"][1]["outcome"], "stopped");
}

#[test]
fn list_runs_accepts_no_arguments_only() {
    let lines = with_init(vec![call(2, "list_runs", json!({"run_id": "run-1"}))]);
    let run = run_lines(lines, |_| {
        panic!("invalid arguments must not reach desktop")
    });
    let result = tool_result(&run.responses[1]);
    assert_eq!(result["isError"], true);
    assert_eq!(result["structuredContent"]["error"]["field"], "run_id");
}

#[test]
fn cursors_are_bound_to_run_filter_and_finding() {
    let lines = with_init(vec![call(
        2,
        "list_findings",
        json!({"run_id": "run-1", "filter": "titles", "limit": 1}),
    )]);
    let run = run_lines(lines, |request| findings_reply(request, &findings(250)));
    let data = tool_data(&run.responses[1]);
    assert_eq!(data["limit"], 1);
    assert_eq!(data["returned"], 1);
    assert_eq!(data["has_more"], true);
    let cursor = data["next_cursor"].as_str().expect("cursor").to_string();

    let lines = with_init(vec![call(
        2,
        "list_findings",
        json!({"run_id": "run-1", "filter": "response", "cursor": cursor}),
    )]);
    let run = run_lines(lines, |_| {
        panic!("mismatched cursor must not reach desktop")
    });
    let result = tool_result(&run.responses[1]);
    assert_eq!(result["isError"], true);
    assert_eq!(result["structuredContent"]["error"]["field"], "cursor");
    assert!(
        result["structuredContent"]["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("does not belong"))
    );

    let lines = with_init(vec![call(
        2,
        "list_findings",
        json!({"run_id": "run-2", "filter": "titles", "cursor": cursor}),
    )]);
    let run = run_lines(lines, |_| {
        panic!("mismatched cursor must not reach desktop")
    });
    let result = tool_result(&run.responses[1]);
    assert_eq!(result["isError"], true);
    assert_eq!(result["structuredContent"]["error"]["field"], "cursor");
}

#[test]
fn export_crawl_accepts_the_desktop_export_status_payload() {
    let lines = with_init(vec![call(
        2,
        "export_crawl",
        json!({"run_id": "run-1", "format": "csv"}),
    )]);
    let run = run_lines(lines, |request| {
        success(
            request,
            DesktopPayload::ExportStatus {
                status: ExportStatus {
                    request_id: "export-1".to_string(),
                    run_id: "run-1".to_string(),
                    format: ExportFormat::Csv,
                    state: ExportState::Preparing,
                    message: None,
                },
            },
        )
    });
    let data = tool_data(&run.responses[1]);
    assert_eq!(data["request_id"], "export-1");
    assert_eq!(data["status"]["state"], "preparing");
    assert!(
        data["next"]
            .as_str()
            .is_some_and(|text| text.contains("get_export_status"))
    );
}

#[test]
fn seed_url_rejects_surrounding_whitespace_and_integer_errors_name_the_type() {
    let lines = with_init(vec![
        call(
            2,
            "start_crawl",
            json!({"seed_url": " https://example.com/ ", "request_key": "key-1"}),
        ),
        call(3, "list_findings", json!({"run_id": "run-1", "limit": "5"})),
        call(
            4,
            "start_crawl",
            json!({"seed_url": "https://example.com/", "page_limit": 1.5, "request_key": "key-1"}),
        ),
    ]);
    let run = run_lines(lines, |_| {
        panic!("invalid arguments must not reach desktop")
    });
    let whitespace = tool_result(&run.responses[1]);
    assert_eq!(
        whitespace["structuredContent"]["error"]["field"],
        "seed_url"
    );
    assert!(
        whitespace["structuredContent"]["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("whitespace"))
    );
    let limit = tool_result(&run.responses[2]);
    assert_eq!(limit["structuredContent"]["error"]["field"], "limit");
    assert!(
        limit["structuredContent"]["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("got string")),
    );
    let float = tool_result(&run.responses[3]);
    assert_eq!(float["structuredContent"]["error"]["field"], "page_limit");
    assert!(
        float["structuredContent"]["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("got non-integer number")),
    );
}

#[test]
fn start_crawl_forwards_optional_crawl_options_and_urls() {
    let lines = with_init(vec![call(
        2,
        "start_crawl",
        json!({
            "seed_url": "https://example.com/",
            "page_limit": 10,
            "request_key": "opts-1",
            "capture": "browser",
            "depth": 2,
            "use_sitemaps": false,
            "check_external_links": true,
            "check_accessibility": true,
            "extraction_rules": [
                {"name": "Headings", "selector": "h1", "output": "text", "mode": "first"}
            ],
            "urls": ["https://example.com/a", "https://example.com/b"]
        }),
    )]);
    let run = run_lines(lines, |request| {
        let DesktopCommand::StartCrawl {
            capture,
            depth,
            use_sitemaps,
            check_external_links,
            check_accessibility,
            extraction_rules,
            urls,
            ..
        } = &request.command
        else {
            panic!("unexpected command: {:?}", request.command);
        };
        assert_eq!(*capture, Some(StartCrawlCapture::Browser));
        assert_eq!(*depth, Some(2));
        assert_eq!(*use_sitemaps, Some(false));
        assert_eq!(*check_external_links, Some(true));
        assert_eq!(*check_accessibility, Some(true));
        assert_eq!(extraction_rules.len(), 1);
        assert_eq!(extraction_rules[0].name, "Headings");
        assert_eq!(extraction_rules[0].id, "rule-1");
        assert_eq!(
            urls,
            &vec![
                "https://example.com/a".to_string(),
                "https://example.com/b".to_string()
            ]
        );
        success(
            request,
            DesktopPayload::CrawlRequest {
                request_id: "crawl-1".to_string(),
                status: status("crawl-1", CrawlState::Running),
                replaces_run_id: None,
                deduplicated: false,
            },
        )
    });
    let data = tool_data(&run.responses[1]);
    assert_eq!(data["request_id"], "crawl-1");
    assert_eq!(data["deduplicated"], false);
    assert!(
        data["next"]["status"]
            .as_str()
            .is_some_and(|text| text.contains("get_crawl_status"))
    );
}

#[test]
fn start_crawl_rejects_invalid_options_before_forwarding() {
    let lines = with_init(vec![
        call(
            2,
            "start_crawl",
            json!({
                "seed_url": "https://example.com/",
                "request_key": "bad-1",
                "check_accessibility": true
            }),
        ),
        call(
            3,
            "start_crawl",
            json!({
                "seed_url": "https://example.com/",
                "request_key": "bad-2",
                "capture": "pdf"
            }),
        ),
        call(
            4,
            "start_crawl",
            json!({
                "seed_url": "https://example.com/",
                "request_key": "bad-3",
                "depth": 11
            }),
        ),
        call(
            5,
            "start_crawl",
            json!({
                "seed_url": "https://example.com/",
                "request_key": "bad-4",
                "extraction_rules": [{"name": "Bad", "selector": "", "output": "text", "mode": "first"}]
            }),
        ),
        call(
            6,
            "start_crawl",
            json!({
                "seed_url": "https://example.com/",
                "request_key": "bad-5",
                "urls": "https://example.com/"
            }),
        ),
    ]);
    let run = run_lines(lines, |_| panic!("invalid options must not reach desktop"));
    let fields = [
        "check_accessibility",
        "capture",
        "depth",
        "extraction_rules",
        "urls",
    ];
    for (index, field) in fields.iter().enumerate() {
        let result = tool_result(&run.responses[index + 1]);
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(result["structuredContent"]["error"]["field"], *field);
    }
}

fn page_info(index: usize) -> PageInfo {
    PageInfo {
        url: format!("https://example.com/page-{index}"),
        status: 200,
        content_type: "text/html".to_string(),
        title: format!("Page {index}"),
        meta_description: "A description".to_string(),
        h1s: vec![format!("Heading {index}")],
        h1_count: 1,
        canonical: format!("https://example.com/page-{index}"),
        words: 120,
        depth: 1,
        indexability: "No indexing block detected".to_string(),
        og_title: "OG".to_string(),
        og_description: "Desc".to_string(),
        og_image: "https://example.com/og.png".to_string(),
        html_lang: "en".to_string(),
        images: 2,
        images_missing_alt: 1,
        error: String::new(),
        in_sitemap: true,
        extraction: vec![PageExtraction {
            rule_id: "rule-1".to_string(),
            name: "Headings".to_string(),
            state: "Matched".to_string(),
            values: vec![format!("Heading {index}")],
            limited: false,
        }],
        accessibility_state: "Completed".to_string(),
        accessibility_violations: 0,
        accessibility_needs_review: 1,
        ai_snippet_state: "Complete".to_string(),
        ai_injection_state: "Complete".to_string(),
        ai_snippet_blocked: false,
        ai_copilot_limited: false,
        ai_hidden_injection_findings: 0,
        ai_dom_diff: "not available (Not applicable)".to_string(),
    }
}

#[test]
fn list_pages_paginates_and_binds_cursors_to_the_run() {
    let pages = [page_info(1), page_info(2)];
    let reply = |request: &IpcRequest| {
        let DesktopCommand::ListPages { cursor, .. } = &request.command else {
            panic!("unexpected command: {:?}", request.command);
        };
        let offset: usize = cursor.as_deref().unwrap_or("0").parse().unwrap();
        let items = pages
            .iter()
            .skip(offset)
            .take(1)
            .cloned()
            .collect::<Vec<_>>();
        let next = (offset + items.len() < pages.len()).then(|| (offset + items.len()).to_string());
        success(
            request,
            DesktopPayload::Pages {
                page: PagePage {
                    run_id: "run-1".to_string(),
                    items,
                    next_cursor: next,
                },
            },
        )
    };
    let lines = with_init(vec![call(
        2,
        "list_pages",
        json!({"run_id": "run-1", "limit": 1}),
    )]);
    let run = run_lines(lines, reply);
    let first = tool_data(&run.responses[1]);
    assert_eq!(first["returned"], 1);
    assert_eq!(first["has_more"], true);
    assert_eq!(first["items"][0]["url"], "https://example.com/page-1");
    assert_eq!(first["items"][0]["extraction"][0]["name"], "Headings");
    assert_eq!(first["items"][0]["ai_snippet_state"], "Complete");
    assert_eq!(first["items"][0]["ai_injection_state"], "Complete");
    assert_eq!(first["items"][0]["ai_snippet_blocked"], false);
    assert_eq!(first["items"][0]["ai_hidden_injection_findings"], 0);
    assert!(
        first["items"][0]["ai_dom_diff"]
            .as_str()
            .unwrap()
            .contains("not available")
    );
    let cursor = first["next_cursor"].as_str().expect("cursor").to_string();

    let lines = with_init(vec![call(
        2,
        "list_pages",
        json!({"run_id": "run-1", "cursor": cursor, "limit": 1}),
    )]);
    let run = run_lines(lines, reply);
    let second = tool_data(&run.responses[1]);
    assert_eq!(second["returned"], 1);
    assert_eq!(second["has_more"], false);
    assert_eq!(second["items"][0]["url"], "https://example.com/page-2");

    let lines = with_init(vec![call(
        2,
        "list_pages",
        json!({"run_id": "run-2", "cursor": cursor}),
    )]);
    let run = run_lines(lines, |_| {
        panic!("mismatched cursor must not reach desktop")
    });
    let result = tool_result(&run.responses[1]);
    assert_eq!(result["isError"], true);
    assert_eq!(result["structuredContent"]["error"]["field"], "cursor");
}

#[test]
fn list_links_and_compare_runs_forward_and_render() {
    let lines = with_init(vec![
        call(
            2,
            "list_links",
            json!({"run_id": "run-1", "findings_only": true}),
        ),
        call(
            3,
            "compare_runs",
            json!({"baseline_run_id": "run-1", "current_run_id": "run-2"}),
        ),
    ]);
    let run = run_lines(lines, |request| match &request.command {
        DesktopCommand::ListLinks {
            run_id,
            findings_only,
            ..
        } => {
            assert_eq!(run_id, "run-1");
            assert!(*findings_only);
            success(
                request,
                DesktopPayload::Links {
                    page: LinkPage {
                        run_id: "run-1".to_string(),
                        findings_only: true,
                        total_occurrences: 7,
                        matched: 1,
                        items: vec![LinkInfo {
                            source_url: "https://example.com/".to_string(),
                            raw_href: "/missing".to_string(),
                            resolved_url: "https://example.com/missing".to_string(),
                            anchor: "Missing".to_string(),
                            stage: "Source HTML".to_string(),
                            state: "Checked".to_string(),
                            status: Some(404),
                            ..LinkInfo::default()
                        }],
                        next_cursor: None,
                    },
                },
            )
        }
        DesktopCommand::CompareRuns {
            baseline_run_id,
            current_run_id,
        } => {
            assert_eq!(baseline_run_id, "run-1");
            assert_eq!(current_run_id, "run-2");
            success(
                request,
                DesktopPayload::Comparison {
                    comparison: RunComparison {
                        baseline_run_id: "run-1".to_string(),
                        current_run_id: "run-2".to_string(),
                        baseline_site: "https://example.com/".to_string(),
                        current_site: "https://example.com/".to_string(),
                        sites_match: true,
                        baseline_outcome: "completed".to_string(),
                        current_outcome: "completed".to_string(),
                        baseline_captured_pages: 10,
                        current_captured_pages: 10,
                        page_delta: 0,
                        baseline_findings: 2,
                        current_findings: 1,
                        finding_delta: -1,
                        coverage: ComparisonCoverage {
                            baseline_incomplete: false,
                            current_incomplete: false,
                            baseline_notes: vec![],
                            current_notes: vec![],
                            baseline_page_limit: 10,
                            current_page_limit: 10,
                        },
                        added: vec![],
                        removed: vec![CompareFinding {
                            key: "missing_title".to_string(),
                            category: FindingCategory::Titles,
                            title: "1 page has no title".to_string(),
                            priority: FindingPriority::FixNext,
                            affected: 1,
                            unit: "pages".to_string(),
                            affected_urls: 1,
                        }],
                        changed: vec![ChangedFinding {
                            key: "missing_meta".to_string(),
                            category: FindingCategory::MetaDescriptions,
                            title: "1 page has no meta description".to_string(),
                            priority: FindingPriority::FixNext,
                            baseline_affected: 3,
                            current_affected: 1,
                            baseline_affected_urls: 3,
                            current_affected_urls: 1,
                            added_urls: vec![],
                            removed_urls: vec!["https://example.com/a".to_string()],
                            added_urls_total: 0,
                            removed_urls_total: 1,
                        }],
                        unchanged: 0,
                        warning: None,
                    },
                },
            )
        }
        other => panic!("unexpected command: {other:?}"),
    });
    let links = tool_data(&run.responses[1]);
    assert_eq!(links["findings_only"], true);
    assert_eq!(links["total_occurrences"], 7);
    assert_eq!(links["matched"], 1);
    assert_eq!(links["items"][0]["status"], 404);
    assert_eq!(links["items"][0]["state"], "Checked");
    let comparison = tool_data(&run.responses[2]);
    assert_eq!(comparison["page_delta"], 0);
    assert_eq!(comparison["finding_delta"], -1);
    assert_eq!(comparison["removed"][0]["key"], "missing_title");
    assert_eq!(comparison["changed"][0]["removed_urls_total"], 1);
}

#[test]
fn export_crawl_forwards_optional_destination() {
    let destination = std::env::temp_dir().join("calmtoad-report.html");
    let destination_text = destination.to_string_lossy().to_string();
    let lines = with_init(vec![call(
        2,
        "export_crawl",
        json!({"run_id": "run-1", "format": "html", "destination": destination_text}),
    )]);
    let expected = destination_text.clone();
    let run = run_lines(lines, move |request| {
        let DesktopCommand::ExportCrawl { destination, .. } = &request.command else {
            panic!("unexpected command: {:?}", request.command);
        };
        assert_eq!(destination.as_deref(), Some(expected.as_str()));
        success(
            request,
            DesktopPayload::ExportStatus {
                status: ExportStatus {
                    request_id: "export-1".to_string(),
                    run_id: "run-1".to_string(),
                    format: ExportFormat::Html,
                    state: ExportState::Writing,
                    message: Some(format!("Writing to {expected}")),
                },
            },
        )
    });
    let data = tool_data(&run.responses[1]);
    assert_eq!(data["request_id"], "export-1");
    assert_eq!(data["state"], "writing");

    let lines = with_init(vec![call(
        2,
        "export_crawl",
        json!({"run_id": "run-1", "format": "html", "destination": "relative/path.html"}),
    )]);
    let run = run_lines(lines, |_| {
        panic!("relative destination must not reach desktop")
    });
    let result = tool_result(&run.responses[1]);
    assert_eq!(result["isError"], true);
    assert_eq!(result["structuredContent"]["error"]["field"], "destination");
}

fn next_action(rank: usize, key: &str, priority: FindingPriority, site_wide: bool) -> NextAction {
    NextAction {
        rank,
        finding_id: format!("run-1:{key}"),
        key: key.to_string(),
        category: FindingCategory::Titles,
        title: format!("Missing <h1> title {rank}"),
        priority,
        affected: rank + 1,
        unit: "pages".to_string(),
        affected_urls: rank,
        affected_text: format!("{} of 12 pages", rank + 1),
        evidence_mode: EvidenceMode::Urls,
        why: "Pages without a title compete poorly in search and AI answers.".to_string(),
        next_step: "Add a unique <title> element.".to_string(),
        url: format!("https://example.com/page-{rank}?session=abc&q=1"),
        site_wide,
    }
}

fn next_action_page(run_id: &str, items: Vec<NextAction>, incomplete: bool) -> NextActionPage {
    let counts = NextActionCounts {
        total: items.len(),
        fix_first: items
            .iter()
            .filter(|item| item.priority == FindingPriority::FixFirst)
            .count(),
        fix_next: items
            .iter()
            .filter(|item| item.priority == FindingPriority::FixNext)
            .count(),
        polish: items
            .iter()
            .filter(|item| item.priority == FindingPriority::Polish)
            .count(),
    };
    NextActionPage {
        run_id: run_id.to_string(),
        site: "https://example.com/".to_string(),
        outcome: if incomplete { "stopped" } else { "completed" }.to_string(),
        coverage: CoverageSummary {
            incomplete,
            notes: if incomplete {
                vec![
                    "page limit".to_string(),
                    "sitemap lists 10 URLs; 2 not checked".to_string(),
                ]
            } else {
                Vec::new()
            },
        },
        gaps: if incomplete {
            vec![
                CoverageGap {
                    label: "Accessibility".to_string(),
                    state: CoverageGapState::NotRun,
                    detail: "Requires Browser capture".to_string(),
                },
                CoverageGap {
                    label: "Crawl stopped at the 10-page limit".to_string(),
                    state: CoverageGapState::Incomplete,
                    detail: "later URLs were not reached".to_string(),
                },
            ]
        } else {
            Vec::new()
        },
        counts,
        items,
        next_cursor: None,
    }
}

#[test]
fn next_actions_paginates_and_surfaces_coverage_caveats_without_hiding_gaps() {
    let items = vec![
        next_action(1, "missing_title", FindingPriority::FixFirst, true),
        next_action(2, "duplicate_title", FindingPriority::FixNext, false),
        next_action(3, "title_too_long", FindingPriority::Polish, false),
    ];
    let lines = with_init(vec![call(
        2,
        "next_actions",
        json!({"run_id": "run-1", "limit": 2}),
    )]);
    let page_items = items.clone();
    let run = run_lines(lines, move |request| {
        let DesktopCommand::NextActions { run_id, cursor } = &request.command else {
            panic!("unexpected command: {:?}", request.command);
        };
        assert_eq!(run_id, "run-1");
        assert_eq!(cursor.as_deref(), None);
        success(
            request,
            DesktopPayload::NextActions {
                page: next_action_page("run-1", page_items.clone(), true),
            },
        )
    });
    let data = tool_data(&run.responses[1]);
    assert_eq!(data["run_id"], "run-1");
    assert_eq!(data["site"], "https://example.com/");
    assert_eq!(data["outcome"], "stopped");
    assert_eq!(data["coverage"]["incomplete"], true);
    assert_eq!(data["coverage"]["status"], "partial");
    assert_eq!(data["coverage"]["notes"][0], "page limit");
    assert_eq!(data["coverage_gaps"][0]["label"], "Accessibility");
    assert_eq!(data["coverage_gaps"][0]["state"], "not_run");
    assert_eq!(
        data["coverage_gaps"][0]["detail"],
        "Requires Browser capture"
    );
    assert_eq!(data["coverage_gaps"][1]["state"], "incomplete");
    let caveats = data["caveats"].to_string();
    assert!(caveats.contains("Coverage is partial"), "{caveats}");
    assert!(
        caveats.contains("Accessibility (not_run)"),
        "caveats must name checks that did not run: {caveats}"
    );
    assert_eq!(data["counts"]["total"], 3);
    assert_eq!(data["counts"]["fix_first"], 1);
    assert_eq!(data["counts"]["fix_next"], 1);
    assert_eq!(data["counts"]["polish"], 1);
    assert_eq!(data["returned"], 2);
    assert_eq!(data["limit"], 2);
    assert_eq!(data["has_more"], true);
    let first = &data["items"][0];
    assert_eq!(first["rank"], 1);
    assert_eq!(first["finding_id"], "run-1:missing_title");
    assert_eq!(first["priority"], "fix_first");
    assert_eq!(first["category"], "titles");
    assert_eq!(first["affected"], 2);
    assert_eq!(first["affected_urls"], 1);
    assert_eq!(first["affected_text"], "2 of 12 pages");
    assert_eq!(first["site_wide"], true);
    assert_eq!(first["evidence_mode"], "urls");
    assert_eq!(first["title"], "Missing &lt;h1&gt; title 1");
    assert_eq!(first["next_step"], "Add a unique &lt;title&gt; element.");
    assert!(
        first["url"]
            .as_str()
            .unwrap()
            .contains("session=[redacted]&q=1"),
        "sensitive query values must be redacted: {}",
        first["url"]
    );
    assert_eq!(data["items"][1]["rank"], 2);
    assert_eq!(data["items"][1]["site_wide"], false);
    assert!(!run.stdout.contains("session=abc"));
    let cursor = data["next_cursor"].as_str().expect("cursor").to_string();

    // The next page resumes from the cursor and keeps the overall rank.
    let lines = with_init(vec![call(
        2,
        "next_actions",
        json!({"run_id": "run-1", "cursor": cursor, "limit": 2}),
    )]);
    let page_items = items.clone();
    let run = run_lines(lines, move |request| {
        let DesktopCommand::NextActions { run_id, cursor } = &request.command else {
            panic!("unexpected command: {:?}", request.command);
        };
        assert_eq!(run_id, "run-1");
        assert_eq!(cursor.as_deref(), None);
        success(
            request,
            DesktopPayload::NextActions {
                page: next_action_page("run-1", page_items.clone(), true),
            },
        )
    });
    let data = tool_data(&run.responses[1]);
    assert_eq!(data["items"].as_array().unwrap().len(), 1);
    assert_eq!(data["items"][0]["rank"], 3);
    assert_eq!(data["items"][0]["priority"], "polish");
    assert_eq!(data["returned"], 1);
    assert_eq!(data["has_more"], false);
    assert_eq!(data["next_cursor"], Value::Null);

    // A cursor is bound to its run: another run is rejected before forwarding.
    let lines = with_init(vec![call(
        2,
        "next_actions",
        json!({"run_id": "run-2", "cursor": cursor}),
    )]);
    let run = run_lines(lines, |_| {
        panic!("a cursor for another run must not reach the desktop")
    });
    assert!(run.requests.is_empty());
    let result = tool_result(&run.responses[1]);
    assert_eq!(result["isError"], true);
    assert_eq!(
        result["structuredContent"]["error"]["code"],
        "invalid_params"
    );
    assert_eq!(result["structuredContent"]["error"]["field"], "cursor");
}

#[test]
fn next_actions_empty_queue_keeps_partial_coverage_visible() {
    for (incomplete, expected_caveat) in [
        (true, "coverage is incomplete"),
        (false, "No findings were observed within the captured scope"),
    ] {
        let lines = with_init(vec![call(2, "next_actions", json!({"run_id": "run-1"}))]);
        let run = run_lines(lines, move |request| {
            success(
                request,
                DesktopPayload::NextActions {
                    page: next_action_page("run-1", Vec::new(), incomplete),
                },
            )
        });
        let data = tool_data(&run.responses[1]);
        assert_eq!(data["items"], json!([]));
        assert_eq!(data["returned"], 0);
        assert_eq!(data["has_more"], false);
        assert_eq!(data["next_cursor"], Value::Null);
        assert_eq!(data["counts"]["total"], 0);
        assert_eq!(data["coverage"]["incomplete"], incomplete);
        let caveats = data["caveats"].to_string();
        assert!(
            caveats.contains(expected_caveat),
            "caveats must explain an empty queue honestly: {caveats}"
        );
        if incomplete {
            assert!(caveats.contains("Not run or did not finish: Accessibility (not_run)"));
            assert!(caveats.contains("before treating the site as clean"));
            assert_eq!(data["coverage_gaps"].as_array().unwrap().len(), 2);
        } else {
            assert_eq!(data["coverage_gaps"], json!([]));
        }
    }
}

#[test]
fn export_agent_brief_returns_inline_content_without_a_file_dialog() {
    let markdown = "# Calm Toad agent brief — https://example.com/\n\n## Coverage gaps\n";
    let brief_json = "{\"kind\":\"calmtoad_agent_brief\",\"version\":1}";
    let lines = with_init(vec![
        call(
            2,
            "export_agent_brief",
            json!({"run_id": "run-1", "format": "markdown"}),
        ),
        call(
            3,
            "export_agent_brief",
            json!({"run_id": "run-1", "format": "json"}),
        ),
    ]);
    let mut call_index = 0;
    let run = run_lines(lines, move |request| {
        let DesktopCommand::ExportAgentBrief { run_id, format } = &request.command else {
            panic!("unexpected command: {:?}", request.command);
        };
        assert_eq!(run_id, "run-1");
        call_index += 1;
        let (format, content, truncated) = if call_index == 1 {
            assert_eq!(*format, AgentBriefFormat::Markdown);
            (AgentBriefFormat::Markdown, markdown, false)
        } else {
            assert_eq!(*format, AgentBriefFormat::Json);
            (AgentBriefFormat::Json, brief_json, true)
        };
        success(
            request,
            DesktopPayload::AgentBrief {
                brief: AgentBrief {
                    run_id: "run-1".to_string(),
                    format,
                    content: content.to_string(),
                    truncated,
                },
            },
        )
    });
    assert_eq!(run.requests.len(), 2);
    assert!(
        run.requests
            .iter()
            .all(|request| matches!(request.command, DesktopCommand::ExportAgentBrief { .. })),
        "export_agent_brief must not forward an export_crawl save-dialog request"
    );
    let result = tool_result(&run.responses[1]);
    assert_eq!(result["isError"], false);
    assert_eq!(result["content"][0]["text"], markdown);
    let data = tool_data(&run.responses[1]);
    assert_eq!(data["run_id"], "run-1");
    assert_eq!(data["format"], "markdown");
    assert_eq!(data["content"], markdown);
    assert_eq!(data["truncated"], false);
    assert!(
        data["next"]
            .as_str()
            .is_some_and(|text| text.contains("inline (no file dialog)"))
    );
    let result = tool_result(&run.responses[2]);
    assert_eq!(result["content"][0]["text"], brief_json);
    let data = tool_data(&run.responses[2]);
    assert_eq!(data["format"], "json");
    assert_eq!(data["content"], brief_json);
    assert_eq!(data["truncated"], true);
    assert!(
        !run.stdout.contains("\"request_id\""),
        "an inline brief must not queue an export request"
    );
}

#[test]
fn next_actions_and_export_agent_brief_reject_invalid_arguments_before_forwarding() {
    let lines = with_init(vec![
        call(2, "next_actions", json!({})),
        call(3, "next_actions", json!({"run_id": "run-1", "limit": 101})),
        call(4, "next_actions", json!({"run_id": "run-1", "extra": true})),
        call(
            5,
            "export_agent_brief",
            json!({"run_id": "run-1", "format": "pdf"}),
        ),
        call(6, "export_agent_brief", json!({"run_id": "run-1"})),
        call(
            7,
            "export_agent_brief",
            json!({"run_id": "run-1", "format": "markdown", "destination": "/tmp/brief.md"}),
        ),
        call(
            8,
            "export_agent_brief",
            json!({"run_id": "run 1", "format": "json"}),
        ),
    ]);
    let run = run_lines(lines, |_| {
        panic!("invalid arguments must not reach the desktop")
    });
    assert!(run.requests.is_empty());
    let fields = [
        "run_id",
        "limit",
        "extra",
        "format",
        "format",
        "destination",
        "run_id",
    ];
    for (index, field) in fields.iter().enumerate() {
        let result = tool_result(&run.responses[index + 1]);
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(
            result["structuredContent"]["error"]["code"],
            "invalid_params"
        );
        assert_eq!(result["structuredContent"]["error"]["field"], *field);
    }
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

#[test]
fn check_bot_access_forwards_run_or_robots_text_and_sanitizes_the_matrix() {
    let run_report = BotAccessReport {
        source: "run".into(),
        run_id: Some("run-1".into()),
        site: Some("https://example.com/".into()),
        path_source: "provided".into(),
        paths: vec!["/pricing".into()],
        robots_bytes: 64,
        truncated: false,
        summary: BotAccessSummary {
            total_bots: 1,
            blocked_bots: 1,
            fully_blocked_bots: 0,
            search_and_answers_total: 1,
            search_and_answers_blocked: 1,
            ..Default::default()
        },
        bots: vec![BotAccessBot {
            agent: "OAI-SearchBot".into(),
            vendor: "OpenAI".into(),
            group: "search_and_answers".into(),
            group_label: "Search & AI answers".into(),
            summary: "OpenAI search crawler".into(),
            blocked_paths: vec!["/pricing".into()],
            allowed_paths: Vec::new(),
            blocked_rules: vec![BotAccessRule {
                kind: "disallow".into(),
                pattern: "/pricing".into(),
                rule_line: 4,
                user_agent: "OAI-SearchBot".into(),
                user_agent_line: 3,
                basis: "specific_rule".into(),
                paths: vec!["/pricing".into()],
            }],
            allow_rules: Vec::new(),
        }],
        snippets: vec![BotAccessSnippet {
            id: "openai".into(),
            title: "<b>OpenAI</b>: out of training, in answers".into(),
            already_in_place: false,
            text: "User-agent: GPTBot\nDisallow: /\n".into(),
            note: "<i>note</i>".into(),
        }],
        caveats: vec!["<script>alert(1)</script>".into()],
    };
    let lines = with_init(vec![
        call(
            2,
            "check_bot_access",
            json!({"run_id": "run-1", "paths": ["/pricing"]}),
        ),
        call(
            3,
            "check_bot_access",
            json!({"robots_txt": "User-agent: *\nDisallow: /private\n", "paths": ["/private"]}),
        ),
    ]);
    let run = run_lines(lines, |request| match &request.command {
        DesktopCommand::CheckBotAccess {
            run_id,
            robots_txt,
            paths,
        } => {
            if run_id.as_deref() == Some("run-1") {
                assert!(robots_txt.is_none());
                assert_eq!(paths, &Some(vec!["/pricing".to_string()]));
                success(
                    request,
                    DesktopPayload::BotAccess {
                        report: Box::new(run_report.clone()),
                    },
                )
            } else {
                assert!(run_id.is_none());
                assert_eq!(
                    robots_txt.as_deref(),
                    Some("User-agent: *\nDisallow: /private\n")
                );
                assert_eq!(paths, &Some(vec!["/private".to_string()]));
                success(
                    request,
                    DesktopPayload::BotAccess {
                        report: Box::new(BotAccessReport {
                            source: "robots_txt".into(),
                            path_source: "provided".into(),
                            paths: vec!["/private".into()],
                            ..run_report.clone()
                        }),
                    },
                )
            }
        }
        other => panic!("unexpected command: {other:?}"),
    });
    assert_eq!(run.requests.len(), 2);
    let from_run = tool_data(&run.responses[1]);
    assert_eq!(from_run["source"], "run");
    assert_eq!(from_run["run_id"], "run-1");
    assert_eq!(from_run["summary"]["search_and_answers_blocked"], 1);
    assert_eq!(from_run["bots"][0]["agent"], "OAI-SearchBot");
    assert_eq!(from_run["bots"][0]["blocked_paths"], json!(["/pricing"]));
    assert_eq!(
        from_run["bots"][0]["blocked_rules"][0]["pattern"],
        "/pricing"
    );
    assert_eq!(from_run["bots"][0]["blocked_rules"][0]["rule_line"], 4);
    assert_eq!(
        from_run["bots"][0]["blocked_rules"][0]["basis"],
        "specific_rule"
    );
    assert_eq!(from_run["snippets"][0]["already_in_place"], false);
    assert!(
        from_run["snippets"][0]["title"]
            .as_str()
            .unwrap()
            .contains("&lt;b&gt;OpenAI&lt;/b&gt;")
    );
    assert!(
        from_run["caveats"][0]
            .as_str()
            .unwrap()
            .contains("&lt;script&gt;")
    );
    assert!(
        from_run["next"]
            .as_str()
            .unwrap()
            .contains("deciding robots.txt rule")
    );

    let from_text = tool_data(&run.responses[2]);
    assert_eq!(from_text["source"], "robots_txt");
    assert_eq!(from_text["path_source"], "provided");
    assert_eq!(from_text["paths"], json!(["/private"]));
}

#[test]
fn check_bot_access_rejects_invalid_or_missing_inputs_before_forwarding() {
    let too_many: Vec<String> = (0..51).map(|index| format!("/p{index}")).collect();
    let lines = with_init(vec![
        call(2, "check_bot_access", json!({})),
        call(
            3,
            "check_bot_access",
            json!({"run_id": "run-1", "robots_txt": "User-agent: *\nAllow: /"}),
        ),
        call(4, "check_bot_access", json!({"robots_txt": "   "})),
        call(
            5,
            "check_bot_access",
            json!({"run_id": "run-1", "paths": "/"}),
        ),
        call(
            6,
            "check_bot_access",
            json!({"run_id": "run-1", "paths": [""]}),
        ),
        call(
            7,
            "check_bot_access",
            json!({"run_id": "run-1", "paths": [7]}),
        ),
        call(
            8,
            "check_bot_access",
            json!({"run_id": "run-1", "paths": too_many}),
        ),
        call(
            9,
            "check_bot_access",
            json!({"run_id": "run-1", "extra": true}),
        ),
        call(
            10,
            "check_bot_access",
            json!({"robots_txt": "a".repeat(16_001)}),
        ),
    ]);
    let run = run_lines(lines, |_| Err(TransportFailure::Unavailable));
    assert!(
        run.requests.is_empty(),
        "invalid arguments must not reach desktop"
    );
    let expected_fields = [
        "run_id",
        "robots_txt",
        "robots_txt",
        "paths",
        "paths",
        "paths",
        "paths",
        "extra",
        "robots_txt",
    ];
    for (index, field) in expected_fields.iter().enumerate() {
        let result = tool_result(&run.responses[index + 1]);
        assert_eq!(result["isError"], true, "call {} should fail", index + 2);
        let error = &result["structuredContent"]["error"];
        assert_eq!(error["code"], "invalid_params");
        assert_eq!(error["field"], *field, "call {}", index + 2);
        assert_eq!(result["structuredContent"]["ok"], false);
    }
}

#[test]
fn get_crawl_summary_includes_ai_readiness_matrix_and_coverage() {
    let mut summary = summary("run-ai");
    summary.ai_readiness = Some(AiReadinessSummary {
        robots_matrix: Some(RobotsMatrixSummary {
            paths: vec!["/".into(), "/pricing".into()],
            search_and_answers_blocked: vec!["OAI-SearchBot".into()],
            user_fetch_blocked: vec!["ChatGPT-User".into()],
            model_training_blocked: vec!["GPTBot".into()],
            truncated: false,
        }),
        pages_scanned: 4,
        pages_partial: 1,
        snippet_blocked_pages: 2,
        copilot_limited_pages: 1,
        hidden_injection_pages: 1,
        hidden_injection_findings: 2,
        dom_diff_pages: 3,
        dom_diff_changed_pages: 2,
        coverage_notes: vec!["<b>partial</b>".into()],
    });
    let lines = with_init(vec![call(
        2,
        "get_crawl_summary",
        json!({"run_id": "run-ai"}),
    )]);
    let run = run_lines(lines, move |request| match &request.command {
        DesktopCommand::GetCrawlSummary { .. } => success(
            request,
            DesktopPayload::CrawlSummary {
                summary: summary.clone(),
            },
        ),
        other => panic!("unexpected command: {other:?}"),
    });
    let data = tool_data(&run.responses[1]);
    let readiness = &data["summary"]["ai_readiness"];
    assert_eq!(readiness["pages_scanned"], 4);
    assert_eq!(readiness["pages_partial"], 1);
    assert_eq!(readiness["snippet_blocked_pages"], 2);
    assert_eq!(readiness["copilot_limited_pages"], 1);
    assert_eq!(readiness["hidden_injection_pages"], 1);
    assert_eq!(readiness["hidden_injection_findings"], 2);
    assert_eq!(readiness["dom_diff_pages"], 3);
    assert_eq!(readiness["dom_diff_changed_pages"], 2);
    assert_eq!(
        readiness["robots_matrix"]["search_and_answers_blocked"],
        json!(["OAI-SearchBot"])
    );
    assert_eq!(
        readiness["robots_matrix"]["user_fetch_blocked"],
        json!(["ChatGPT-User"])
    );
    assert_eq!(
        readiness["robots_matrix"]["model_training_blocked"],
        json!(["GPTBot"])
    );
    assert!(
        readiness["coverage_notes"][0]
            .as_str()
            .unwrap()
            .contains("&lt;b&gt;partial&lt;/b&gt;")
    );
}
