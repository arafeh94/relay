//! Scheduling and cli_extras (R4).

impl crate::tools::RelayServer {
    pub fn extra_router() -> rmcp::handler::server::router::tool::ToolRouter<Self> {
        rmcp::handler::server::router::tool::ToolRouter::new()
    }
}

/// Scheduler loop (R4).
pub fn start_scheduler(_app: std::sync::Arc<crate::app::App>) {}
