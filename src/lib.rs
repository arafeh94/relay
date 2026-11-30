//! Relay: a provider-agnostic LLM agent MCP server.

pub mod app;
pub mod changes;
pub mod db;
pub mod events;
pub mod extras;
pub mod features;
pub mod fieldpath;
pub mod host;
pub mod install;
pub mod matcher;
pub mod models;
pub mod ollama;
pub mod paths;
pub mod perms;
pub mod provider;
pub mod run;
pub mod secrets;
pub mod server;
pub mod sessions;
pub mod shim;
pub mod spawn;
pub mod task_tools;
pub mod tasks;
pub mod template;
pub mod testprov;
pub mod tools;
