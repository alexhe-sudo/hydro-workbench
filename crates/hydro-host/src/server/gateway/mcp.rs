//! Stateless HTTP. The authenticated project is always taken from the route.
use super::*;
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig as McpConfig, Tool,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use tower::ServiceExt;

pub(super) async fn serve(
    State(s): Shared,
    RoutePath(project): RoutePath<String>,
    req: Request,
) -> Api<Response> {
    let headers = req.headers().clone();
    if !authorized(&s, &project, &headers) && !reader_authorized(&s, &project, &headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let access = Access {
        state: s,
        project,
        headers,
    };
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(1024 * 1024);
    let service: StreamableHttpService<Access, LocalSessionManager> =
        StreamableHttpService::new(move || Ok(access.clone()), Default::default(), config);
    let response = service.oneshot(req).await.map_err(|_| INTERNAL)?;
    let mut response = response.map(axum::body::Body::new);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

const TOOLS: &[(&str, &str, &[&str])] = &[
    (
        "get_model_overview",
        "Summarize one scenario, including its model hash and latest valid run.",
        &["scenario_id"],
    ),
    (
        "query_bottlenecks",
        "Read a stored four-axis summary and up to 50 prioritized rule results.",
        &["run_id"],
    ),
    (
        "preview_patch",
        "Freeze an itemized patch and sample price delta for owner review. No scenario is changed.",
        &["scenario_id", "name", "plan"],
    ),
    (
        "commit_patch",
        "Create a child from a single approved handle. The owner approves outside MCP.",
        &["handle"],
    ),
    (
        "run_scenario",
        "Spend one project run and return an asynchronous task ID.",
        &["scenario_id"],
    ),
    (
        "get_task",
        "Read task status and run ID after submission or restart. Completed indicates execution only. Interrupted tasks do not resume automatically.",
        &["task_id"],
    ),
    (
        "cancel_task",
        "Request cancellation of an active project task. Poll get_task to confirm.",
        &["task_id"],
    ),
    (
        "compare_scenarios",
        "Compare the latest valid runs and sample costs against a base scenario.",
        &["base_scenario_id", "scenario_id"],
    ),
    (
        "export_report",
        "Generate Word and return an authenticated download path. Replaces the previous export for this grant.",
        &["scenario_id"],
    ),
];

fn tool(name: &'static str, description: &'static str, keys: &[&str]) -> Tool {
    let mut schema =
        json!({"type":"object","properties":{},"required":keys,"additionalProperties":false});
    for key in keys {
        if *key == "plan" {
            let mut plan = json!(hydro_domain::patch::patch_plan_schema());
            schema["$defs"] = plan["$defs"].take();
            if let Some(obj) = plan.as_object_mut() {
                obj.remove("$schema");
                obj.remove("$defs");
            }
            schema["properties"][*key] = plan;
        } else {
            schema["properties"][*key] = json!({"type":"string","minLength":1});
        }
    }
    if name == "query_bottlenecks" {
        schema["properties"]["rule_id"] = json!({"type":"string","minLength":1,"description":"Optional exact rule ID from the historical snapshot."});
    }
    Tool::new(
        name,
        description,
        schema.as_object().expect("object schema").clone(),
    )
}

impl Access {
    fn execute(&self, name: &str, args: Value) -> Api<Value> {
        let query = name == "query_bottlenecks";
        if !query || !reader_authorized(&self.state, &self.project, &self.headers) {
            self.with_operator(|_| Ok(()))?;
        }
        let rule = if query && args.get("rule_id").is_some() {
            Some(
                args["rule_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(INVALID)?,
            )
        } else {
            None
        };
        let (_, _, keys) = TOOLS.iter().find(|(n, _, _)| *n == name).ok_or(INVALID)?;
        if args
            .as_object()
            .is_none_or(|m| m.len() != keys.len() + usize::from(rule.is_some()))
            || keys
                .iter()
                .any(|k| *k != "plan" && args[*k].as_str().is_none_or(str::is_empty))
        {
            return Err(INVALID);
        }
        let arg = |key: &str| args[key].as_str().ok_or(INVALID);
        match name {
            "get_model_overview" => self.overview(arg("scenario_id")?),
            "query_bottlenecks" => self
                .state
                .service
                .query_bottlenecks(&self.project, arg("run_id")?, rule)
                .map_err(map_error)?
                .map(|v| json!(v))
                .ok_or(StatusCode::NOT_FOUND),
            "preview_patch" => self.preview(
                arg("scenario_id")?,
                Draft {
                    name: arg("name")?.to_owned(),
                    plan: serde_json::from_value(args["plan"].clone()).map_err(|_| INVALID)?,
                },
            ),
            "commit_patch" => self.commit(arg("handle")?),
            "run_scenario" => self.submit(arg("scenario_id")?),
            "get_task" | "cancel_task" => self.task(arg("task_id")?, name == "cancel_task"),
            "compare_scenarios" => self.compare(arg("base_scenario_id")?, arg("scenario_id")?),
            "export_report" => self.export(arg("scenario_id")?),
            _ => Err(INVALID),
        }
    }
}

impl ServerHandler for Access {
    fn get_info(&self) -> McpConfig {
        McpConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let operator = authorized(&self.state, &self.project, &self.headers);
        let tools = TOOLS
            .iter()
            .filter(|(n, _, _)| operator || *n == "query_bottlenecks")
            .map(|(n, d, k)| tool(n, d, k))
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }
    async fn call_tool(
        &self,
        req: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let access = self.clone();
        let args = Value::Object(req.arguments.unwrap_or_default());
        let result = blocking(move || access.execute(&req.name, args)).await;
        Ok(match result {
            Ok(v) => CallToolResult::structured(v),
            Err(code) => CallToolResult::structured_error(
                json!({"status":code.as_u16(),"error":code.canonical_reason()}),
            ),
        }
        .into())
    }
}
