#![allow(dead_code)]
//! Test harness: a Relay service on a random port with a temp data dir,
//! fake-cli providers, and an MCP client holding a key.

use relay::app::App;
use relay::paths::Paths;
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, ClientConfig},
    service::RunningService,
    transport::{StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig},
};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

pub fn fake() -> String {
    env!("CARGO_BIN_EXE_fake-cli").to_string()
}

pub struct H {
    pub dir: PathBuf,
    pub app: Arc<App>,
    pub base: String,
    pub key: String,
    pub client: RunningService<RoleClient, ClientConfig>,
}

static SECRETS: std::sync::Once = std::sync::Once::new();

pub fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("relay-test-{tag}-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Claude-like stream-json provider on fake-cli.
pub fn json_provider(name: &str, extra_run: &[&str], extra_toml: &str) -> String {
    let extra: String = extra_run.iter().map(|a| format!(", \"{a}\"")).collect();
    format!(
        r#"name = "{name}"
run = ['{fake}', "--format", "jsonl", "--stdin-jsonl"{extra}, "{{args}}"]
prompt = "stdin-jsonl"
timeout_s = 60
concurrency = 2
[model]
args = ["--model", "{{model}}"]
default = "fake-default"
[models]
run = ['{fake}', "models"]
free = "-free$"
[output]
format = "jsonl"
done = "type=result"
text = "type=result:result"
stream = "event.delta.text"
session = "session_id"
model = "type=system:model"
tokens_in = ["type=result:usage.input_tokens", "type=result:usage.cache_read_input_tokens", "type=result:usage.cache_creation_input_tokens"]
tokens_out = "type=result:usage.output_tokens"
context = ["type=assistant:message.usage.input_tokens", "type=assistant:message.usage.cache_read_input_tokens", "type=assistant:message.usage.cache_creation_input_tokens"]
error = "is_error"
error_text = "type=result:result"
tool = "message.content[].type=tool_use"
[permissions]
max = "auto"
readonly = ["--mode", "readonly"]
ask = ["--mode", "ask"]
auto = ["--mode", "auto"]
allow = ["--mode", "allow"]
[resume]
args = ["--resume", "{{session}}"]
[steer]
mode = "stdin-jsonl"
[auth]
run = ['{fake}', "auth"]
ok = "json:loggedIn=true"
login_hint = "fake login"
[limits]
patterns = ["usage limit"]
reset = "resets? (?:at|in) ([^.\\n]+)"
{extra_toml}
"#,
        fake = fake()
    )
}

/// Plain-text provider on fake-cli (prompt as the last argument).
pub fn text_provider(name: &str, extra_run: &[&str], extra_toml: &str) -> String {
    let extra: String = extra_run.iter().map(|a| format!(", \"{a}\"")).collect();
    format!(
        r#"name = "{name}"
run = ['{fake}', "--format", "text"{extra}, "{{args}}"]
timeout_s = 60
[model]
args = ["--model", "{{model}}"]
default = "fake-default"
[permissions]
max = "auto"
ask = ["--mode", "ask"]
auto = ["--mode", "auto"]
allow = ["--mode", "allow"]
[limits]
patterns = ["usage limit"]
reset = "resets? (?:at|in) ([^.\\n]+)"
{extra_toml}
"#,
        fake = fake()
    )
}

impl H {
    pub async fn start(providers: &[(&str, String)], routes: &str) -> H {
        SECRETS.call_once(|| {
            let f = std::env::temp_dir().join(format!("relay-test-secrets-{}.json", std::process::id()));
            std::fs::write(&f, r#"{"test/foo": "s3cret-value"}"#).unwrap();
            // SAFETY: set once before any test thread reads it.
            unsafe {
                std::env::set_var("RELAY_SECRETS_FILE", f);
                std::env::set_var("RELAY_NO_TOAST", "1");
                std::env::set_var("RELAY_EXE", env!("CARGO_BIN_EXE_relay"));
            }
        });
        let dir = tmpdir("home");
        let paths = Paths::at(&dir);
        paths.ensure().unwrap();
        std::fs::write(paths.relay_toml(), "port = 0\ndefault_route = \"main\"\n").unwrap();
        std::fs::write(paths.routes_toml(), routes).unwrap();
        for (name, text) in providers {
            std::fs::write(paths.providers().join(format!("{name}.toml")), text).unwrap();
        }
        let app = App::open(paths).unwrap();
        let (addr, _h) = relay::server::start(app.clone(), 0).await.unwrap();
        let key = relay::install::new_key();
        app.db.add_key("test", &key, "client", None).unwrap();
        let base = format!("http://{addr}");
        let client = connect(&base, &key).await.expect("connect");
        H { dir, app, base, key, client }
    }

    pub async fn call(&self, tool: &str, args: Value) -> (bool, Value) {
        call_with(&self.client, tool, args).await
    }

    pub fn write_provider(&self, name: &str, text: &str) {
        std::fs::write(self.app.paths.providers().join(format!("{name}.toml")), text).unwrap();
    }
}

pub async fn connect(base: &str, key: &str) -> anyhow::Result<RunningService<RoleClient, ClientConfig>> {
    let t = StreamableHttpClientTransport::from_config(StreamableHttpClientTransportConfig::with_uri(format!("{base}/mcp")).auth_header(key.to_string()));
    Ok(ClientConfig::default().serve(t).await?)
}

pub async fn call_with(client: &RunningService<RoleClient, ClientConfig>, tool: &str, args: Value) -> (bool, Value) {
    let map = match args {
        Value::Object(m) => m,
        _ => Default::default(),
    };
    let r = client
        .call_tool(CallToolRequestParams::new(tool.to_string()).with_arguments(map))
        .await
        .unwrap_or_else(|e| panic!("call {tool} failed: {e}"));
    let text: String = r
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect::<Vec<_>>()
        .join("\n");
    let v = serde_json::from_str(&text).unwrap_or(Value::String(text));
    (r.is_error != Some(true), v)
}
