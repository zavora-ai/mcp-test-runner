use crate::runner::TestRunner;
use adk_mcp_sdk::{HealthCheck, HealthStatus};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    handler::server::{tool::ToolCallContext, wrapper::Parameters},
    model::{
        CacheScope, CallToolRequestParams, CallToolResponse, CancelTaskParams, CreateTaskResult, GetTaskParams,
        GetTaskResult, Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities,
        ServerInfo, UpdateTaskParams,
    },
    schemars,
    service::RequestContext,
    task_manager::{TaskExit, TaskManager, TaskOptions},
    tool, tool_router,
};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RunUnitTestsInput {
    pub path: String,
    pub filter: Option<String>,
    pub package: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RunIntegrationTestsInput {
    pub path: String,
    pub filter: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RunBrowserTestsInput {
    pub path: String,
    pub filter: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RunTargetedTestsInput {
    pub path: String,
    pub test_names: Vec<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetTestResultsInput {
    pub path: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetCoverageReportInput {
    pub path: String,
    pub format: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CollectTestLogsInput {
    pub path: String,
    pub filter: Option<String>,
}

#[derive(Clone)]
pub struct TestRunnerServer {
    pub runner: Arc<TestRunner>,
    pub tasks: TaskManager,
}

#[tool_router]
impl TestRunnerServer {
    #[tool(
        description = "Run unit tests in a project. Auto-detects test framework (cargo test, pytest, jest, go test)."
    )]
    async fn run_unit_tests(&self, Parameters(i): Parameters<RunUnitTestsInput>) -> String {
        let result = self
            .runner
            .run_tests(&i.path, "unit", i.filter.as_deref(), i.package.as_deref())
            .await;
        serde_json::to_string_pretty(&result).unwrap()
    }

    #[tool(
        description = "Run integration tests. Looks for tests/ directory or integration test markers."
    )]
    async fn run_integration_tests(
        &self,
        Parameters(i): Parameters<RunIntegrationTestsInput>,
    ) -> String {
        let result = self
            .runner
            .run_tests(&i.path, "integration", i.filter.as_deref(), None)
            .await;
        serde_json::to_string_pretty(&result).unwrap()
    }

    #[tool(description = "Run browser/E2E tests (Playwright, Cypress, Selenium).")]
    async fn run_browser_tests(&self, Parameters(i): Parameters<RunBrowserTestsInput>) -> String {
        let result = self
            .runner
            .run_tests(&i.path, "browser", i.filter.as_deref(), None)
            .await;
        serde_json::to_string_pretty(&result).unwrap()
    }

    #[tool(description = "Run specific tests by name — useful for targeted regression testing.")]
    async fn run_targeted_tests(&self, Parameters(i): Parameters<RunTargetedTestsInput>) -> String {
        let filter = i.test_names.join("|");
        let result = self
            .runner
            .run_tests(&i.path, "targeted", Some(&filter), None)
            .await;
        serde_json::to_string_pretty(&result).unwrap()
    }

    #[tool(
        description = "Get results from the last test run (pass/fail counts, failed test names)."
    )]
    async fn get_test_results(&self, Parameters(i): Parameters<GetTestResultsInput>) -> String {
        let result = self.runner.get_last_results(&i.path);
        serde_json::to_string_pretty(&result).unwrap()
    }

    #[tool(
        description = "Get test coverage report. Runs coverage tool if available (cargo-tarpaulin, coverage.py, c8)."
    )]
    async fn get_coverage_report(
        &self,
        Parameters(i): Parameters<GetCoverageReportInput>,
    ) -> String {
        let result = self.runner.get_coverage(&i.path, i.format.as_deref()).await;
        serde_json::to_string_pretty(&result).unwrap()
    }

    #[tool(description = "Collect test output logs, including stdout/stderr from failed tests.")]
    async fn collect_test_logs(&self, Parameters(i): Parameters<CollectTestLogsInput>) -> String {
        let result = self.runner.collect_logs(&i.path, i.filter.as_deref());
        serde_json::to_string_pretty(&result).unwrap()
    }
}

impl ServerHandler for TestRunnerServer {
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let supports_tasks = context
            .client_capabilities()
            .is_some_and(|caps| caps.supports_tasks());
        let long_running = matches!(
            request.name.as_ref(),
            "run_unit_tests"
                | "run_integration_tests"
                | "run_browser_tests"
                | "run_targeted_tests"
                | "get_coverage_report"
        );
        if supports_tasks && long_running {
            let server = self.clone();
            let task = self.tasks.spawn(
                TaskOptions::new()
                    .with_ttl_ms(30 * 60 * 1000)
                    .with_poll_interval_ms(500)
                    .with_status_message(format!("Running test operation {}", request.name)),
                move |task_context| {
                    Box::pin(async move {
                        task_context.set_status_message("Test process is running");
                        let response = Self::tool_router()
                            .call(ToolCallContext::new(&server, request, context))
                            .await
                            .map_err(TaskExit::from)?;
                        match response {
                            CallToolResponse::Complete(result) => Ok(result),
                            _ => Err(TaskExit::Error(ErrorData::internal_error(
                                "nested MCP response in test task",
                                None,
                            ))),
                        }
                    })
                },
            );
            return Ok(CallToolResponse::Task(CreateTaskResult::new(task)));
        }
        Self::tool_router()
            .call(ToolCallContext::new(self, request, context))
            .await
    }
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(Self::tool_router().list_all())
            .with_ttl_ms(3_600_000)
            .with_cache_scope(CacheScope::Public))
    }
    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        Ok(GetTaskResult::new(self.tasks.get_task(&request.task_id)?))
    }
    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.tasks
            .update_task(&request.task_id, request.input_responses)
    }
    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.tasks.cancel_task(&request.task_id)
    }
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tasks()
                .build(),
        )
        .with_server_info(Implementation::from_build_env())
        .with_instructions(
            "Test and coverage runs support SEP-2663 Tasks with cancellation and polling."
                .to_string(),
        )
    }
}

#[async_trait::async_trait]
impl HealthCheck for TestRunnerServer {
    async fn check_health(&self) -> HealthStatus {
        HealthStatus {
            healthy: true,
            message: Some("operational".into()),
            latency_ms: Some(1),
        }
    }
}
