#!/usr/bin/env python3
"""Run a real Calm Toad MCP audit and fix verification against a loopback site."""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import time


INITIALIZE = {
    "jsonrpc": "2.0",
    "id": 1,
    "method": "initialize",
    "params": {
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": {"name": "calmtoad-live-test", "version": "1"},
    },
}


class AuditSite(BaseHTTPRequestHandler):
    fixed = False

    def do_GET(self):
        if self.path == "/robots.txt":
            status, content_type, body = 200, "text/plain", "User-agent: *\nAllow: /\n"
        elif self.path in ("/", "/docs"):
            # The duplicate title gives a positive evidence path even after noindex is fixed.
            robots = (
                '<meta name="robots" content="noindex">'
                if self.path == "/docs" and not self.fixed
                else ""
            )
            structured_data = (
                '<script type="application/ld+json">{"@type":}</script>'
                if self.path == "/"
                else ""
            )
            body = f"""<!doctype html><html><head><title>Audit Fixture</title>
            {robots}{structured_data}</head><body><h1>{self.path}</h1><a href="/docs">Docs</a>
            </body></html>"""
            status, content_type = 200, "text/html; charset=utf-8"
        else:
            status, content_type, body = 404, "text/plain", "Not found"
        encoded = body.encode()
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)

    def log_message(self, *_args):
        pass


def call_tool(binary, env, tool_name, **arguments):
    messages = [
        INITIALIZE,
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": tool_name, "arguments": arguments},
        },
    ]
    process = subprocess.run(
        [binary, "--mcp-stdio"],
        env=env,
        input="".join(json.dumps(message) + "\n" for message in messages),
        text=True,
        capture_output=True,
        timeout=35,
        check=True,
    )
    initialized, response = map(json.loads, process.stdout.splitlines())
    assert initialized["result"]["serverInfo"]["name"] == "calmtoad-desktop-mcp", initialized
    assert response["id"] == 2 and "result" in response, response
    result = response["result"]
    structured = result["structuredContent"]
    if structured["ok"] and tool_name != "get_seo_skill":
        if tool_name == "get_audit_report":
            assert result["content"][0]["text"] == structured["data"]["markdown"]
            return {"ok": True, "data": structured["data"]}
        text_data = json.loads(result["content"][0]["text"])
        assert text_data == structured["data"], tool_name
        return {"ok": True, "data": text_data}
    return structured


def data(tool, tool_name, **arguments):
    result = tool(tool_name, **arguments)
    assert result["ok"], (tool_name, result)
    return result["data"]


def run_crawl(tool, seed, key):
    start = data(tool, "start_crawl", seed_url=seed, page_limit=20, request_key=key)
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        status = data(tool, "get_crawl_status", request_id=start["request_id"])["status"]
        if status["state"] == "completed":
            run_id = status["run_id"]
            summary = data(tool, "get_crawl_summary", run_id=run_id)["summary"]
            assert summary["counts"]["pages"] == 2, summary
            assert not summary["coverage"]["incomplete"], summary
            return run_id
        assert status["state"] == "running", status
        time.sleep(0.2)
    raise TimeoutError("Crawl did not finish")


def assert_url_fact(tool, run_id, category, url, label, value):
    findings = data(tool, "list_findings", run_id=run_id, filter=category)
    for finding in findings["items"]:
        evidence = data(tool, "get_finding_evidence", run_id=run_id, finding_id=finding["id"])
        for item in evidence["items"]:
            if item["url"] == url and {"label": label, "value": value} in item["facts"]:
                return
    raise AssertionError(f"No {category} evidence for {url} with {label}={value}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=lambda path: str(Path(path).resolve()))
    binary = parser.parse_args().binary

    with tempfile.TemporaryDirectory(prefix="calmtoad-mcp-live-") as directory:
        app_dir = Path(directory)
        settings_dir = app_dir / "updates"
        settings_dir.mkdir()
        (settings_dir / "updates.json").write_text(
            json.dumps({"desktop_mcp_enabled": True, "auto_check": False})
        )
        env = {**os.environ, "CALMTOAD_DATA_DIR": directory}
        with ThreadingHTTPServer(("127.0.0.1", 0), AuditSite) as site:
            worker = threading.Thread(target=site.serve_forever, daemon=True)
            worker.start()
            try:
                run_desktop_test(binary, env, app_dir, site.server_port)
            finally:
                site.shutdown()
                worker.join()


def run_desktop_test(binary, env, app_dir, port):
    def tool(tool_name, **arguments):
        return call_tool(binary, env, tool_name, **arguments)

    seed = f"http://127.0.0.1:{port}/"
    with subprocess.Popen([binary], env=env) as desktop:
        try:
            deadline = time.monotonic() + 15
            while not (app_dir / "desktop-mcp-session.json").is_file():
                if desktop.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("Desktop app did not publish an MCP session")
                time.sleep(0.1)

            audit = data(tool, "get_seo_skill", name="indexability-diagnosis")
            assert "get_finding_evidence" in audit["markdown"], audit["skill"]
            baseline = run_crawl(tool, seed, "baseline")
            assert_url_fact(tool, baseline, "indexing", seed + "docs", "Indexability", "Noindex")
            aeo = data(tool, "get_seo_skill", name="aeo-readiness")
            assert "`structured_data`" in aeo["markdown"], aeo["skill"]
            structured = data(tool, "list_findings", run_id=baseline, filter="structured_data")
            assert len(structured["items"]) == 1, structured
            assert structured["items"][0]["url"] == seed, structured
            assert structured["items"][0]["affected_urls"] == 1, structured

            verify = data(tool, "get_seo_skill", name="verify-seo-fixes")
            assert "get_crawl_summary" in verify["markdown"], verify["skill"]
            AuditSite.fixed = True
            follow_up = run_crawl(tool, seed, "after-fix")
            assert follow_up != baseline
            old_summary = data(tool, "get_crawl_summary", run_id=baseline)
            assert old_summary["summary"]["run_id"] == baseline, old_summary
            assert old_summary["summary"]["findings"], old_summary
            old_findings = data(tool, "list_findings", run_id=baseline, filter="indexing")
            assert any(item["id"].endswith(":noindex") for item in old_findings["items"]), old_findings
            old_report = data(tool, "get_audit_report", run_id=baseline)
            assert old_report["run_id"] == baseline and "How to fix" in old_report["markdown"], old_report
            indexing = data(tool, "list_findings", run_id=follow_up, filter="indexing")
            assert all(not item["id"].endswith(":noindex") for item in indexing["items"]), indexing
            assert_url_fact(
                tool, follow_up, "titles", seed + "docs", "Indexability",
                "No indexing block detected",
            )
            print("PASS: desktop MCP found noindex and malformed JSON-LD, then verified the noindex fix.")
        finally:
            if desktop.poll() is None:
                desktop.terminate()
                try:
                    desktop.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    desktop.kill()


if __name__ == "__main__":
    main()
