//! Tasks (R2). R1 only needs the state holder and the migration hook.

use crate::db::Db;

#[derive(Default)]
pub struct TaskState {}

pub fn migrate(_db: &Db) -> anyhow::Result<()> {
    Ok(())
}

impl crate::app::App {
    pub fn queue_info(&self, _provider: &str) -> serde_json::Value {
        serde_json::json!({"running": 0, "queued": 0})
    }
}

impl crate::tools::RelayServer {
    pub fn task_router() -> rmcp::handler::server::router::tool::ToolRouter<Self> {
        rmcp::handler::server::router::tool::ToolRouter::new()
    }
}

/// Startup work: mark tasks left running by a previous run, start schedules.
pub async fn on_start(_app: &std::sync::Arc<crate::app::App>) {}
