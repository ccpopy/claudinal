//! Per-request billing metadata from persisted main and agent transcripts.
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct BillingUsage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation_1h_input_tokens: Option<u64>,
    pub speed: Option<String>,
    pub inference_geo: Option<String>,
}

impl BillingUsage {
    pub fn merge(&mut self, other: &Self) {
        self.input_tokens = self.input_tokens.max(other.input_tokens);
        self.output_tokens = self.output_tokens.max(other.output_tokens);
        self.cache_read_input_tokens = self
            .cache_read_input_tokens
            .max(other.cache_read_input_tokens);
        self.cache_creation_input_tokens = self
            .cache_creation_input_tokens
            .max(other.cache_creation_input_tokens);
        self.cache_creation_1h_input_tokens = self
            .cache_creation_1h_input_tokens
            .max(other.cache_creation_1h_input_tokens);
        self.speed = self.speed.take().or_else(|| other.speed.clone());
        self.inference_geo = self
            .inference_geo
            .take()
            .or_else(|| other.inference_geo.clone());
    }
}

pub struct UsageSources {
    pub signature: String,
    files: Vec<PathBuf>,
}

impl UsageSources {
    pub fn discover(sidecar: &Path, session_id: &str) -> Result<Self> {
        let mut files = Vec::new();
        let main = sidecar.with_file_name(format!("{session_id}.jsonl"));
        if main.try_exists()? {
            files.push(main);
        }
        let agents = sidecar.parent().unwrap().join(session_id).join("subagents");
        match std::fs::read_dir(agents) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    if path.extension().and_then(|s| s.to_str()) == Some("jsonl") {
                        files.push(path);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        files.sort();
        let mut signature = String::from("billing-requests-v2");
        for path in &files {
            let meta = path.metadata()?;
            signature.push_str(&format!(
                "|{}:{}:{:?}",
                path.display(),
                meta.len(),
                meta.modified()?
            ));
        }
        Ok(Self { signature, files })
    }

    pub fn read(&self) -> Result<HashMap<String, Vec<BillingUsage>>> {
        let mut requests: HashMap<(String, String), BillingUsage> = HashMap::new();
        for path in &self.files {
            let mut reader = BufReader::new(std::fs::File::open(path)?);
            let mut line = Vec::new();
            let mut line_number = 0;
            while reader.read_until(b'\n', &mut line)? != 0 {
                line_number += 1;
                let event: Value = match serde_json::from_slice(&line) {
                    Ok(event) => event,
                    // A running CLI can leave its final record partially written.
                    Err(_) if !line.ends_with(b"\n") => break,
                    Err(error) => {
                        return Err(Error::Other(format!(
                            "读取计费用量失败 {}:{line_number}: {error}",
                            path.display()
                        )))
                    }
                };
                line.clear();
                if event.get("type").and_then(Value::as_str) != Some("assistant") {
                    continue;
                }
                let message = &event["message"];
                let Some(usage) = message.get("usage").filter(|v| v.is_object()) else {
                    continue;
                };
                let model = message["model"].as_str().ok_or_else(|| {
                    Error::Other(format!(
                        "计费用量缺少 model {}:{line_number}",
                        path.display()
                    ))
                })?;
                if model.starts_with('<') {
                    continue;
                }
                let id = message["id"].as_str().ok_or_else(|| {
                    Error::Other(format!(
                        "计费用量缺少 message.id {}:{line_number}",
                        path.display()
                    ))
                })?;
                let mut billing: BillingUsage =
                    serde_json::from_value(usage.clone()).map_err(|error| {
                        Error::Other(format!(
                            "计费用量格式错误 {}:{line_number}: {error}",
                            path.display()
                        ))
                    })?;
                billing.message_id = Some(id.to_owned());
                billing.cache_creation_1h_input_tokens = usage
                    .pointer("/cache_creation/ephemeral_1h_input_tokens")
                    .and_then(Value::as_u64);
                if billing
                    .cache_creation_1h_input_tokens
                    .is_some_and(|n| n > billing.cache_creation_input_tokens)
                {
                    return Err(Error::Other(format!(
                        "1 小时缓存用量超过缓存总量 {}:{line_number}",
                        path.display()
                    )));
                }
                // Split blocks and forwarded agent copies repeat cumulative
                // counters. File traversal order must not discard a fuller copy.
                requests
                    .entry((model.to_owned(), id.to_owned()))
                    .and_modify(|previous| {
                        previous.merge(&billing);
                    })
                    .or_insert(billing);
            }
        }
        let mut by_model: HashMap<String, Vec<BillingUsage>> = HashMap::new();
        for ((model, _), usage) in requests {
            by_model.entry(model).or_default().push(usage);
        }
        Ok(by_model)
    }
}
