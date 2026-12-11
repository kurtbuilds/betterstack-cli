//! Better Stack Telemetry HTTP client and config.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use ureq::Agent;

const BASE_URL: &str = "https://telemetry.betterstack.com";

/// `~/.config/betterstack.toml`.
#[derive(Debug, Default, Deserialize)]
pub struct Config {
    pub api_token: Option<String>,
    /// Needed only when the token can reach more than one team, e.g. "t123456".
    pub team_id: Option<String>,
    /// Default source: a name such as "my-app" or a numeric id.
    pub source: Option<String>,
}

pub fn config_path() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| anyhow!("HOME is not set"))?;
    Ok(PathBuf::from(home).join(".config").join("betterstack.toml"))
}

impl Config {
    pub fn load() -> Result<Config> {
        let path = config_path()?;
        let mut config = match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text)
                .with_context(|| format!("invalid config in {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        if let Ok(token) = std::env::var("BETTERSTACK_API_TOKEN") {
            config.api_token = Some(token);
        }
        Ok(config)
    }
}

pub struct Api {
    agent: Agent,
    token: String,
    team_id: Option<String>,
}

/// The source a command runs against.
pub struct Source {
    pub id: String,
    pub name: String,
}

pub struct QueryResult {
    pub rows: Vec<Map<String, Value>>,
}

impl Api {
    pub fn new(config: &Config) -> Result<Api> {
        let token = config.api_token.clone().ok_or_else(|| {
            anyhow!(
                "no API token: set api_token in {} or BETTERSTACK_API_TOKEN \
                 (a Telemetry API token, not a source ingest token)",
                config_path().map(|p| p.display().to_string()).unwrap_or_default()
            )
        })?;
        let agent: Agent = Agent::config_builder()
            .http_status_as_error(false)
            .user_agent(concat!("betterstack-cli/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Ok(Api { agent, token: token.trim().to_string(), team_id: config.team_id.clone() })
    }

    fn url(&self, path: &str) -> String {
        let mut url = format!("{BASE_URL}{path}");
        if let Some(team) = &self.team_id {
            url.push(if url.contains('?') { '&' } else { '?' });
            url.push_str("team_id=");
            url.push_str(team);
        }
        url
    }

    fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let url = self.url(path);
        let auth = format!("Bearer {}", self.token);
        let result = match (method, body) {
            ("GET", _) => self.agent.get(&url).header("Authorization", &auth).call(),
            ("DELETE", _) => self.agent.delete(&url).header("Authorization", &auth).call(),
            ("POST", Some(b)) => self.agent.post(&url).header("Authorization", &auth).send_json(b),
            ("PATCH", Some(b)) => self.agent.patch(&url).header("Authorization", &auth).send_json(b),
            _ => unreachable!("{method} without a body"),
        };
        let mut response = result.with_context(|| format!("{method} {path}"))?;
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().unwrap_or_default();
        if status >= 400 {
            bail!("Better Stack API: {method} {path} returned {status}: {}", describe_error(&text));
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).with_context(|| format!("{method} {path}: response is not JSON"))
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        self.send("GET", path, None)
    }
    pub fn post(&self, path: &str, body: &Value) -> Result<Value> {
        self.send("POST", path, Some(body))
    }
    pub fn patch(&self, path: &str, body: &Value) -> Result<Value> {
        self.send("PATCH", path, Some(body))
    }
    pub fn delete(&self, path: &str) -> Result<Value> {
        self.send("DELETE", path, None)
    }

    /// GET every page of a JSON:API list endpoint and return the `data` items.
    pub fn get_all(&self, path: &str) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        let mut page = 1;
        loop {
            let sep = if path.contains('?') { '&' } else { '?' };
            let body = self.get(&format!("{path}{sep}per_page=250&page={page}"))?;
            if let Some(data) = body["data"].as_array() {
                items.extend(data.iter().cloned());
            }
            if body["pagination"]["next"].is_null() {
                return Ok(items);
            }
            page += 1;
        }
    }

    /// Run SQL through `POST /api/v3/query`. The window is always sent: the API
    /// otherwise searches only the last hour and returns no rows, not an error.
    pub fn query(
        &self,
        source: &Source,
        sql: &str,
        start: Timestamp,
        end: Timestamp,
        limit: Option<u32>,
    ) -> Result<QueryResult> {
        let mut body = json!({
            "source_id": source.id,
            "query": sql,
            "start_time": start.to_string(),
            "end_time": end.to_string(),
        });
        if let Some(limit) = limit {
            body["limit"] = json!(limit);
        }
        let response = self.post("/api/v3/query", &body)?;
        let attributes = &response["data"]["attributes"];
        let rows = attributes["rows"]
            .as_array()
            .ok_or_else(|| anyhow!("unexpected query response: {response}"))?
            .iter()
            .filter_map(|r| r.as_object().cloned())
            .collect();
        Ok(QueryResult { rows })
    }

    pub fn sources(&self) -> Result<Vec<Value>> {
        self.get_all("/api/v4/sources")
    }

    /// Resolve `--source` (or the config's `source`) to an id and a name. A
    /// numeric value is taken as an id without a lookup.
    pub fn resolve_source(&self, wanted: Option<&str>) -> Result<Source> {
        if let Some(w) = wanted
            && !w.is_empty()
            && w.chars().all(|c| c.is_ascii_digit())
        {
            return Ok(Source { id: w.to_string(), name: w.to_string() });
        }
        let sources = self.sources()?;
        let name_of = |s: &Value| s["attributes"]["name"].as_str().unwrap_or("").to_string();
        let pick = |s: &Value| Source { id: s["id"].as_str().unwrap_or("").to_string(), name: name_of(s) };
        match wanted {
            Some(w) => sources
                .iter()
                .find(|s| name_of(s).eq_ignore_ascii_case(w))
                .map(pick)
                .ok_or_else(|| {
                    let names: Vec<_> = sources.iter().map(name_of).collect();
                    anyhow!("no source named {w:?}; sources: {}", names.join(", "))
                }),
            None if sources.len() == 1 => Ok(pick(&sources[0])),
            None => {
                let names: Vec<_> = sources.iter().map(name_of).collect();
                bail!(
                    "several sources ({}): pass --source or set `source = \"...\"` in the config",
                    names.join(", ")
                )
            }
        }
    }
}

/// Turn an API error body into one readable line.
fn describe_error(text: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return text.chars().take(500).collect();
    };
    let mut parts = Vec::new();
    match &v["errors"] {
        Value::String(s) => parts.push(s.clone()),
        Value::Array(a) => parts.extend(a.iter().map(|e| e.as_str().map(str::to_string).unwrap_or(e.to_string()))),
        _ => {}
    }
    for key in ["invalid_values", "reasons"] {
        if let Some(m) = v[key].as_object() {
            for (k, msg) in m {
                let msg = msg.as_str().map(str::to_string).unwrap_or(msg.to_string());
                if !parts.iter().any(|p| p.contains(&msg)) {
                    parts.push(format!("{k}: {msg}"));
                }
            }
        }
    }
    if parts.is_empty() { v.to_string() } else { parts.join("; ") }
}
