//! Bundled workflow instructions served without a desktop session.

use serde_json::{Map, Value, json};

use super::{Args, MAX_ID_CHARS, RpcError, ToolFailure, invalid_params};

const MIME_TYPE: &str = "text/markdown";
const SHARED_GUIDANCE: &str = include_str!("../../skills/desktop-mcp.md");

struct Skill {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    markdown: &'static str,
}

impl Skill {
    fn uri(&self) -> String {
        format!("calmtoad://skills/{}/SKILL.md", self.name)
    }

    fn metadata(&self) -> Value {
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "uri": self.uri(),
            "mimeType": MIME_TYPE,
        })
    }

    fn markdown(&self) -> String {
        format!("{}\n\n{}", self.markdown.trim_end(), SHARED_GUIDANCE)
    }
}

const SKILLS: &[Skill] = &[
    Skill {
        name: "technical-seo-audit",
        title: "Technical SEO audit",
        description: "Crawl a site and produce a prioritized technical SEO audit backed by URL evidence.",
        markdown: include_str!("../../skills/technical-seo-audit/SKILL.md"),
    },
    Skill {
        name: "indexability-diagnosis",
        title: "Indexability diagnosis",
        description: "Investigate crawl errors, noindex directives, canonicals, and sitemap issues.",
        markdown: include_str!("../../skills/indexability-diagnosis/SKILL.md"),
    },
    Skill {
        name: "redirect-and-link-qa",
        title: "Redirect and link QA",
        description: "Review observed redirects and broken links during site launches and migrations.",
        markdown: include_str!("../../skills/redirect-and-link-qa/SKILL.md"),
    },
    Skill {
        name: "on-page-seo",
        title: "On-page SEO review",
        description: "Triage missing and duplicate titles, descriptions, headings, and content.",
        markdown: include_str!("../../skills/on-page-seo/SKILL.md"),
    },
    Skill {
        name: "aeo-readiness",
        title: "AEO readiness review",
        description: "Review crawl accessibility, headings, content, and structured data for AI answer readiness.",
        markdown: include_str!("../../skills/aeo-readiness/SKILL.md"),
    },
    Skill {
        name: "verify-seo-fixes",
        title: "Verify SEO fixes",
        description: "Run a comparable follow-up crawl and verify fixes against saved URL evidence.",
        markdown: include_str!("../../skills/verify-seo-fixes/SKILL.md"),
    },
];

pub(super) fn list_resources() -> Value {
    json!({ "resources": SKILLS.iter().map(Skill::metadata).collect::<Vec<_>>() })
}

pub(super) fn read_resource(params: Value) -> Result<Value, RpcError> {
    let uri = params
        .get("uri")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_params("resources/read requires a uri string"))?;
    let skill = SKILLS
        .iter()
        .find(|skill| skill.uri() == uri)
        .ok_or(RpcError {
            code: -32002,
            message: "Resource not found",
            data: None,
        })?;

    Ok(json!({
        "contents": [{ "uri": uri, "mimeType": MIME_TYPE, "text": skill.markdown() }],
    }))
}

pub(super) fn tool_definition() -> Value {
    json!({
        "name": "get_seo_skill",
        "title": "Get SEO workflow skill",
        "description": "Discover and load Calm Toad desktop workflows for technical SEO, indexability, redirect and link QA, on-page SEO, AEO readiness, and fix verification. Omit name for the catalog; pass a name from the catalog to load that guide's Markdown. Load the matching guide before using crawl tools for one of these workflows.",
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": [],
            "properties": {
                "name": {
                    "type": "string",
                    "enum": SKILLS.iter().map(|skill| skill.name).collect::<Vec<_>>(),
                    "description": "Name from the skill catalog.",
                },
            },
        },
        "outputSchema": super::tool_output_schema_for(serde_json::json!({
            "type": "object",
            "properties": {
                "skills": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": { "type": "string" },
                            "title": { "type": "string" },
                            "description": { "type": "string" },
                            "uri": { "type": "string" },
                            "mimeType": { "type": "string" },
                        },
                        "required": ["name", "title", "description", "uri", "mimeType"],
                    },
                },
                "skill": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "title": { "type": "string" },
                        "description": { "type": "string" },
                        "uri": { "type": "string" },
                        "mimeType": { "type": "string" },
                    },
                },
                "markdown": { "type": "string" },
            },
        })),
        "annotations": {
            "readOnlyHint": true,
            "openWorldHint": false,
        },
    })
}

pub(super) fn get_skill(args: &Map<String, Value>) -> Result<Value, ToolFailure> {
    let args = Args::new(args, &["name"])?;
    let Some(name) = args.optional_str("name", MAX_ID_CHARS)? else {
        return Ok(json!({ "skills": SKILLS.iter().map(Skill::metadata).collect::<Vec<_>>() }));
    };
    let skill = SKILLS
        .iter()
        .find(|skill| skill.name == name)
        .ok_or_else(|| {
            ToolFailure::input(
                "name",
                "Unknown SEO skill. Omit name to list skills, or pass one of the names from the catalog.",
            )
        })?;

    Ok(json!({ "skill": skill.metadata(), "markdown": skill.markdown() }))
}

pub(super) fn tool_text(data: &Value) -> String {
    if let Some(markdown) = data["markdown"].as_str() {
        return markdown.to_owned();
    }

    let mut text = String::from(
        "Available Calm Toad SEO skills. Call get_seo_skill with a name from this catalog to load its guide.",
    );
    for skill in SKILLS {
        text.push_str(&format!("\n- **{}** — {}", skill.name, skill.description));
    }
    text
}
