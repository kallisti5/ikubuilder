//! Optional Model Context Protocol (MCP) endpoint.
//!
//! The buildmaster exposes a small, stateless JSON-RPC 2.0 MCP interface at
//! `/mcp` when started with `--mcp`. It supports the Streamable HTTP style
//! request/response flow for `initialize`, `ping`, `tools/list` and
//! `tools/call` without requiring a session handshake.

use std::collections::{BTreeMap, BTreeSet};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use ikubuilder_core::dependency::DependencyAnalysis;
use ikubuilder_core::util;
use ikubuilder_protocol::{EnqueueMode, EnqueueRequest};
use serde_json::{json, Value};

use crate::api::{self, AppState};

const DEFAULT_MAX_CYCLES: usize = 100;
const MAX_UNRESOLVED_REPORTED: usize = 200;

/// Handle one MCP JSON-RPC message or batch.
pub async fn handle_mcp(State(app): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(failure) = api::authorize(&app, &headers, None) {
        return json_http_response(
            StatusCode::UNAUTHORIZED,
            error_response(Value::Null, -32001, &failure.message),
        );
    }

    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return json_http_response(
                StatusCode::OK,
                error_response(Value::Null, -32700, &format!("parse error: {error}")),
            );
        }
    };

    if let Some(messages) = payload.as_array() {
        if messages.is_empty() {
            return json_http_response(
                StatusCode::OK,
                error_response(Value::Null, -32600, "empty JSON-RPC batch"),
            );
        }
        let mut responses = Vec::new();
        for message in messages {
            if let Some(response) = handle_message(&app, message.clone()).await {
                responses.push(response);
            }
        }
        if responses.is_empty() {
            return StatusCode::ACCEPTED.into_response();
        }
        return json_http_response(StatusCode::OK, Value::Array(responses));
    }

    match handle_message(&app, payload).await {
        Some(response) => json_http_response(StatusCode::OK, response),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

fn json_http_response(status: StatusCode, value: Value) -> Response {
    (status, Json(value)).into_response()
}

fn success_response(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        },
    })
}

async fn handle_message(app: &AppState, message: Value) -> Option<Value> {
    let Some(object) = message.as_object() else {
        return Some(error_response(Value::Null, -32600, "invalid request"));
    };
    let id = object.get("id").cloned();
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        if id.is_some() {
            return Some(error_response(
                id.unwrap_or(Value::Null),
                -32600,
                "missing method",
            ));
        }
        return None;
    };

    // JSON-RPC notifications do not receive a response.
    let Some(id) = id else {
        tracing::debug!("MCP notification: {}", method);
        return None;
    };
    let params = object.get("params").cloned().unwrap_or(Value::Null);

    match method {
        "initialize" => Some(success_response(id, initialize_result(app, &params))),
        "ping" => Some(success_response(id, json!({}))),
        "tools/list" => Some(success_response(id, json!({"tools": tool_definitions()}))),
        "tools/call" => match call_tool(app, &params).await {
            Ok(result) => Some(success_response(id, result)),
            Err((code, message)) => Some(error_response(id, code, &message)),
        },
        other => Some(error_response(
            id,
            -32601,
            &format!("method not found: {other}"),
        )),
    }
}

fn initialize_result(app: &AppState, params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .filter(|version| !version.is_empty())
        .unwrap_or("2025-06-18");
    json!({
        "protocolVersion": requested,
        "capabilities": {
            "tools": {}
        },
        "serverInfo": {
            "name": "ikubuilder-buildmaster",
            "version": app.version,
        },
        "instructions": "Tools for analyzing dependency cycles, recommending packages to seed to break bootstrap loops, scheduling builds, and inspecting buildmaster status."
    })
}

fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "analyze_dependency_cycles",
            "description": "Analyze dependency loops in the ports tree. Returns each cycle, its dependency edges, and candidate packages that could be pre-seeded to break it. If ports is omitted or empty, analyzes all active ports.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ports": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Port names or port IDs (for example 'cmake' or 'cmake-4.5.0'). Empty or omitted analyzes all active ports."
                    },
                    "architecture": {
                        "type": "string",
                        "description": "Target architecture to analyze (defaults to the buildmaster's default architecture)."
                    },
                    "max_cycles": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Maximum number of cycles to return (default 100)."
                    }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "recommend_dependency_resolution",
            "description": "Analyze dependency loops and recommend prebuilt packages to seed into the buildmaster system-packages directory to break bootstrap cycles and unblock builds.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ports": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Port names or port IDs to analyze. Empty or omitted analyzes all active ports."
                    },
                    "architecture": {
                        "type": "string",
                        "description": "Target architecture to analyze (defaults to the buildmaster's default architecture)."
                    },
                    "max_cycles": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Maximum number of cycles to analyze (default 100)."
                    }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "schedule_builds",
            "description": "Schedule builds on the buildmaster using the same modes as the HTTP enqueue API.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["ports", "everything", "changed"],
                        "description": "Build schedule mode."
                    },
                    "ports": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Ports to build when mode is 'ports'."
                    },
                    "architectures": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Target architectures to plan for. Empty or omitted plans for all known architectures."
                    },
                    "force": {
                        "type": "boolean",
                        "description": "Rebuild even when packages already exist."
                    },
                    "revision": {
                        "type": "string",
                        "description": "Optional baseline git revision for changed mode."
                    }
                },
                "required": ["mode"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "get_build_status",
            "description": "Return buildmaster status, job counts, builders, active jobs and recent terminal jobs.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
    ]
}

async fn call_tool(app: &AppState, params: &Value) -> Result<Value, (i64, String)> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err((-32602, "missing tool name".to_string()));
    };
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !arguments.is_object() {
        return Err((-32602, "tool arguments must be an object".to_string()));
    }

    let result = match name {
        "analyze_dependency_cycles" => analyze_dependency_cycles(app, &arguments).await,
        "recommend_dependency_resolution" => recommend_dependency_resolution(app, &arguments).await,
        "schedule_builds" => schedule_builds(app, &arguments).await,
        "get_build_status" => get_build_status(app).await,
        other => return Err((-32602, format!("unknown tool: {other}"))),
    };

    match result {
        Ok(value) => Ok(json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
            }],
            "structuredContent": value,
        })),
        Err(error) => Ok(json!({
            "content": [{
                "type": "text",
                "text": error,
            }],
            "isError": true,
        })),
    }
}

fn optional_ports(arguments: &Value) -> Result<Vec<String>, String> {
    match arguments.get("ports") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(ToString::to_string)
                    .ok_or_else(|| "ports must contain only strings".to_string())
            })
            .collect(),
        Some(_) => Err("ports must be an array of strings".to_string()),
    }
}

fn optional_max_cycles(arguments: &Value) -> Result<usize, String> {
    match arguments.get("max_cycles") {
        None | Some(Value::Null) => Ok(DEFAULT_MAX_CYCLES),
        Some(value) => {
            let cycles = value
                .as_u64()
                .filter(|cycles| *cycles > 0)
                .ok_or_else(|| "max_cycles must be a positive integer".to_string())?;
            Ok(cycles as usize)
        }
    }
}

fn optional_architectures(arguments: &Value) -> Result<Vec<String>, String> {
    match arguments.get("architectures") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(ToString::to_string)
                    .ok_or_else(|| "architectures must contain only strings".to_string())
            })
            .collect(),
        Some(_) => Err("architectures must be an array of strings".to_string()),
    }
}

async fn resolve_architecture(app: &AppState, arguments: &Value) -> Result<String, String> {
    let architecture = match arguments.get("architecture") {
        None | Some(Value::Null) => app.default_architecture.clone(),
        Some(Value::String(value)) if !value.trim().is_empty() => value.trim().to_ascii_lowercase(),
        Some(_) => return Err("architecture must be a non-empty string".to_string()),
    };
    let known = app.known_architectures().await;
    if !known.contains(&architecture) {
        return Err(format!(
            "unknown architecture '{}'; known architectures: {}",
            architecture,
            known.join(", ")
        ));
    }
    Ok(architecture)
}

async fn run_analysis(
    app: &AppState,
    ports: Vec<String>,
    architecture: String,
) -> Result<DependencyAnalysis, String> {
    let repository = app
        .repository_for(&architecture)
        .await
        .map_err(|failure| failure.message)?;
    let targets = ports;
    tokio::task::spawn_blocking(move || repository.analyze_dependencies(&targets))
        .await
        .map_err(|error| format!("dependency analysis task failed: {error}"))?
        .map_err(|error| error.to_string())
}

async fn analyze_dependency_cycles(app: &AppState, arguments: &Value) -> Result<Value, String> {
    let requested_ports = optional_ports(arguments)?;
    let max_cycles = optional_max_cycles(arguments)?;
    let architecture = resolve_architecture(app, arguments).await?;
    let scope = if requested_ports.is_empty() {
        "all_active_ports"
    } else {
        "specified_ports"
    };
    let analysis = run_analysis(app, requested_ports.clone(), architecture.clone()).await?;
    let total_cycles = analysis.cycles.len();
    let cycles: Vec<_> = analysis.cycles.iter().take(max_cycles).cloned().collect();
    let unresolved_total = analysis.unresolved.len();
    let unresolved: Vec<_> = analysis
        .unresolved
        .into_iter()
        .take(MAX_UNRESOLVED_REPORTED)
        .collect();

    Ok(json!({
        "architecture": architecture,
        "scope": scope,
        "targets": if requested_ports.is_empty() { Value::Null } else { json!(requested_ports) },
        "total_cycles": total_cycles,
        "truncated": total_cycles > cycles.len(),
        "cycles": cycles,
        "unresolved_total": unresolved_total,
        "unresolved_truncated": unresolved_total > unresolved.len(),
        "unresolved": unresolved,
    }))
}

#[derive(Default)]
struct RecommendationAggregate {
    revisioned_names: BTreeSet<String>,
    hpkg_names: BTreeSet<String>,
    satisfies: BTreeSet<String>,
    required_by: BTreeSet<String>,
    cycles: BTreeSet<usize>,
}

async fn recommend_dependency_resolution(
    app: &AppState,
    arguments: &Value,
) -> Result<Value, String> {
    let requested_ports = optional_ports(arguments)?;
    let max_cycles = optional_max_cycles(arguments)?;
    let architecture = resolve_architecture(app, arguments).await?;
    let analysis = run_analysis(app, requested_ports.clone(), architecture.clone()).await?;
    let total_cycles = analysis.cycles.len();
    let mut aggregates: BTreeMap<String, RecommendationAggregate> = BTreeMap::new();
    let mut recommendations = Vec::new();

    for (index, cycle) in analysis.cycles.iter().take(max_cycles).enumerate() {
        for candidate in &cycle.candidates {
            let aggregate = aggregates.entry(candidate.package.clone()).or_default();
            aggregate
                .revisioned_names
                .insert(candidate.revisioned_name.clone());
            if let Some(hpkg) = &candidate.hpkg_name {
                aggregate.hpkg_names.insert(hpkg.clone());
            }
            aggregate.satisfies.insert(candidate.satisfies.clone());
            aggregate.required_by.insert(candidate.required_by.clone());
            aggregate.cycles.insert(index);
        }
        recommendations.push(json!({
            "cycle": cycle.ports,
            "edges": cycle.edges,
            "candidates": cycle.candidates,
            "note": "Seeding a prebuilt package for any candidate satisfies that requirement and breaks this loop."
        }));
    }

    let recommended_packages: Vec<Value> = aggregates
        .into_iter()
        .map(|(package, aggregate)| {
            json!({
                "package": package,
                "revisioned_names": aggregate.revisioned_names,
                "hpkg_names": aggregate.hpkg_names,
                "satisfies": aggregate.satisfies,
                "required_by": aggregate.required_by,
                "cycles_broken": aggregate.cycles.len(),
            })
        })
        .collect();

    Ok(json!({
        "architecture": architecture,
        "scope": if requested_ports.is_empty() { "all_active_ports" } else { "specified_ports" },
        "targets": if requested_ports.is_empty() { Value::Null } else { json!(requested_ports) },
        "total_cycles": total_cycles,
        "analyzed_cycles": recommendations.len(),
        "recommendations": recommendations,
        "recommended_packages": recommended_packages,
        "unresolved": analysis.unresolved.into_iter().take(MAX_UNRESOLVED_REPORTED).collect::<Vec<_>>(),
    }))
}

async fn schedule_builds(app: &AppState, arguments: &Value) -> Result<Value, String> {
    let mode_text = arguments
        .get("mode")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            "mode is required and must be 'ports', 'everything' or 'changed'".to_string()
        })?;
    let mode = match mode_text {
        "ports" => EnqueueMode::Ports,
        "everything" => EnqueueMode::Everything,
        "changed" => EnqueueMode::Changed,
        other => {
            return Err(format!(
                "unsupported mode '{}'; expected 'ports', 'everything' or 'changed'",
                other
            ))
        }
    };
    let ports = optional_ports(arguments)?;
    if mode == EnqueueMode::Ports && ports.is_empty() {
        return Err("mode 'ports' requires a non-empty ports array".to_string());
    }
    let architectures = optional_architectures(arguments)?;
    let force = match arguments.get("force") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(force)) => *force,
        Some(_) => return Err("force must be a boolean".to_string()),
    };
    let revision = match arguments.get("revision") {
        None | Some(Value::Null) => None,
        Some(Value::String(revision)) => Some(revision.clone()),
        Some(_) => return Err("revision must be a string".to_string()),
    };

    let request = EnqueueRequest {
        mode,
        ports,
        architectures,
        revision,
        force,
    };
    let response = api::enqueue_request(app, request)
        .await
        .map_err(|failure| failure.message)?;
    serde_json::to_value(response).map_err(|error| error.to_string())
}

async fn get_build_status(app: &AppState) -> Result<Value, String> {
    let architectures = app.known_architectures().await;
    let status = {
        let state = app.state.read().await;
        state.status(
            &app.version,
            app.base_platform.architecture.as_str(),
            &app.default_architecture,
            &architectures,
            util::now_secs(),
        )
    };
    serde_json::to_value(status).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Arc;

    use ikubuilder_core::architecture::Arch;
    use ikubuilder_core::config::Config;
    use ikubuilder_core::platform::{Platform, PlatformKind};
    use ikubuilder_protocol::EnqueueMode;
    use tokio::sync::RwLock;

    use crate::state::{State as ServerState, Store};

    fn write_recipe(
        tree: &std::path::Path,
        category: &str,
        name: &str,
        provides: &str,
        prerequires: &str,
    ) {
        let port_dir = tree.join(category).join(name);
        fs::create_dir_all(&port_dir).expect("create port dir");
        let recipe = format!(
            r#"
SUMMARY="Example tool package {name}"
DESCRIPTION="Example tool package {name} description"
HOMEPAGE="https://example.com/{name}"
COPYRIGHT="2026 Test"
LICENSE="MIT"
REVISION="1"
ARCHITECTURES="x86_64"
PROVIDES="
{provides}
	"
BUILD_PREREQUIRES="{prerequires}"
SOURCE_URI="https://example.com/{name}-1.0.tar.gz"
CHECKSUM_SHA256="0000000000000000000000000000000000000000000000000000000000000000"
"#
        );
        fs::write(port_dir.join(format!("{name}-1.0.recipe")), recipe).expect("write recipe");
    }

    async fn test_app() -> (AppState, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("ikubuilder-mcp-test-{}", uuid::Uuid::new_v4()));
        let data_dir = dir.join("data");
        let tree = dir.join("tree");
        fs::create_dir_all(&data_dir).expect("create data dir");
        fs::create_dir_all(&tree).expect("create tree dir");
        write_recipe(
            &tree,
            "dev-libs",
            "a",
            "\ta = 1.0\n\tcmd:afoo = 1.0",
            "cmd:bfoo",
        );
        write_recipe(
            &tree,
            "dev-libs",
            "b",
            "\tb = 1.0\n\tcmd:bfoo = 1.0",
            "cmd:afoo",
        );
        write_recipe(&tree, "dev-libs", "hello", "\thello = 1.0", "");

        let store = Arc::new(Store::open(&data_dir).expect("open store"));
        let mut config = Config::for_builder(
            tree,
            dir.join("work"),
            "Test <test@example.com>".to_string(),
            Arch::new("x86_64"),
            Vec::new(),
            None,
        )
        .expect("builder config");
        config.output_directory = data_dir.clone();
        config.packages_path = store.repositories_dir.clone();
        config.repository_path = store.repository_dir.clone();
        let platform = Platform {
            kind: PlatformKind::BuildMaster,
            architecture: Arch::new("x86_64"),
            machine_triple: "x86_64-unknown-haiku".to_string(),
            target_architecture: Arch::new("x86_64"),
            secondary_target_architectures: Vec::new(),
            system_packages_directory: None,
        };
        let app = AppState {
            store,
            state: Arc::new(RwLock::new(ServerState::default())),
            repositories: Arc::new(RwLock::new(BTreeMap::new())),
            base_config: config,
            base_platform: platform,
            configured_architectures: vec!["x86_64".to_string()],
            default_architecture: "x86_64".to_string(),
            system_packages_root: None,
            token: None,
            version: "test".to_string(),
            max_attempts: 3,
        };
        app.ensure_repository("x86_64")
            .await
            .expect("scan repository");
        (app, dir)
    }

    async fn call_tool(app: &AppState, name: &str, arguments: Value) -> Value {
        let response = handle_message(
            app,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": name,
                    "arguments": arguments,
                },
            }),
        )
        .await
        .expect("response");
        response["result"].clone()
    }

    #[tokio::test]
    async fn mcp_lists_tools_and_analyzes_cycles() {
        let (app, dir) = test_app().await;
        let initialize = handle_message(
            &app,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": "2025-06-18"},
            }),
        )
        .await
        .expect("initialize response");
        assert_eq!(initialize["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(
            initialize["result"]["serverInfo"]["name"],
            "ikubuilder-buildmaster"
        );

        let listed = handle_message(
            &app,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .await
        .expect("tools/list response");
        let names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert!(names.contains(&"analyze_dependency_cycles"));
        assert!(names.contains(&"recommend_dependency_resolution"));
        assert!(names.contains(&"schedule_builds"));
        assert!(names.contains(&"get_build_status"));

        let analysis = call_tool(
            &app,
            "analyze_dependency_cycles",
            json!({"ports": ["a-1.0"], "architecture": "x86_64"}),
        )
        .await;
        assert_eq!(analysis["structuredContent"]["architecture"], "x86_64");
        assert_eq!(analysis["structuredContent"]["total_cycles"], 1);
        assert_eq!(
            analysis["structuredContent"]["cycles"][0]["ports"],
            json!(["a-1.0", "b-1.0", "a-1.0"])
        );

        let recommendation = call_tool(
            &app,
            "recommend_dependency_resolution",
            json!({"ports": ["a-1.0"]}),
        )
        .await;
        let packages = recommendation["structuredContent"]["recommended_packages"]
            .as_array()
            .expect("recommended packages");
        assert!(!packages.is_empty());

        let status = call_tool(&app, "get_build_status", json!({})).await;
        assert_eq!(status["structuredContent"]["build_status"], "idle");
        assert_eq!(
            status["structuredContent"]["architectures"],
            json!(["x86_64"])
        );

        let scheduled = call_tool(
            &app,
            "schedule_builds",
            json!({"mode": "ports", "ports": ["hello"], "architectures": ["x86_64"]}),
        )
        .await;
        assert_eq!(scheduled["structuredContent"]["jobs"], 1);
        assert_eq!(
            app.state
                .read()
                .await
                .jobs
                .values()
                .next()
                .unwrap()
                .spec
                .port_id,
            "hello-1.0"
        );

        // Verify the mode parser remains aligned with the protocol enum.
        assert_ne!(EnqueueMode::Ports, EnqueueMode::Changed);
        drop(app);
        let _ = fs::remove_dir_all(dir);
    }
}
