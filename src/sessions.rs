//! Sessions, transcripts, btw, steer, slash, handoff (R3).

impl crate::tools::RelayServer {
    pub fn session_router() -> rmcp::handler::server::router::tool::ToolRouter<Self> {
        rmcp::handler::server::router::tool::ToolRouter::new()
    }
}
