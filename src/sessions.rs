//! Sessions, transcripts, btw, steer, slash, handoff (R3).

impl crate::tools::RelayServer {
    pub fn session_router() -> rmcp::handler::server::router::tool::ToolRouter<Self> {
        rmcp::handler::server::router::tool::ToolRouter::new()
    }
}

/// Auto-compact between turns (R3).
pub async fn maybe_auto_compact(_app: &std::sync::Arc<crate::app::App>, _task: &str) {}
