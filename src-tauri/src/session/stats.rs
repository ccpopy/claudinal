use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, Duration, Local, TimeZone, Timelike, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};

use super::store::{self, as_i64};
use super::usage::{BillingUsage, UsageSources};

#[derive(Serialize)]
pub struct ActivityCell {
    pub date: String,
    pub hour: u32,
    pub count: u32,
}

#[derive(Default, Serialize, Deserialize, Clone)]
pub struct ModelUsageAgg {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cost_usd: f64,
    #[serde(default)]
    pub billing: Vec<BillingUsage>,
}

#[derive(Serialize)]
pub struct UsageScanError {
    pub path: String,
    pub reason: String,
}

#[derive(Default, Serialize)]
pub struct GlobalUsage {
    pub total_cost_usd: f64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cache_read: u64,
    pub total_cache_write: u64,
    pub session_count: u32,
    pub with_sidecar_count: u32,
    pub skipped_sidecar_count: u32,
    pub scan_errors: Vec<UsageScanError>,
    pub by_model: HashMap<String, ModelUsageAgg>,
    pub last_updated: i64,
}

fn projects_root() -> Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| Error::Other("home dir not found".into()))?;
    Ok(home.join(".claude").join("projects"))
}

/// 扫描 ~/.claude/projects/<encoded>/* 同时统计：
///   - jsonl 文件总数 → session_count（真实会话数，含 CLI 直接发起的）
///   - GUI sidecar 标识会话，主/子代理 transcript 的 API 请求提供实际计费用量
///   - 无请求记录的旧模型保留 sidecar 汇总估算
///
/// 实现：sidecar 和 transcript 文件签名驱动 SQLite 增量缓存，聚合走 SQL。
pub fn scan_all_usage_sidecars() -> Result<GlobalUsage> {
    let mut agg = GlobalUsage::default();
    let root = match projects_root() {
        Ok(p) => p,
        Err(_) => return Ok(agg),
    };
    if !root.is_dir() {
        return Ok(agg);
    }

    let mut conn = store::open()?;
    let scan_errors = sync_usage_index(&mut conn, &root, &mut agg)?;
    agg.scan_errors = scan_errors;

    let row = conn.query_row(
        r#"
        SELECT
          COUNT(*),
          COALESCE(SUM(cost_usd), 0)
        FROM session_usage
        WHERE parse_error IS NULL
        "#,
        [],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)),
    )?;
    agg.with_sidecar_count = row.0.max(0) as u32;
    agg.total_cost_usd = row.1;
    aggregate_model_usage(&conn, &mut agg)?;
    agg.last_updated = Utc::now().timestamp();
    Ok(agg)
}

fn aggregate_model_usage(conn: &Connection, agg: &mut GlobalUsage) -> Result<()> {
    let mut requests: HashMap<(String, String, Option<usize>), BillingUsage> = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT by_model_json FROM session_usage WHERE parse_error IS NULL AND by_model_json IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    for row in rows {
        let parsed: HashMap<String, ModelUsageAgg> = serde_json::from_str(&row?)?;
        for (model, mut entry) in parsed {
            let cur = agg.by_model.entry(model.clone()).or_default();
            cur.cost_usd += entry.cost_usd;
            if entry.billing.is_empty() {
                entry.billing.push(BillingUsage {
                    input_tokens: entry.input_tokens,
                    output_tokens: entry.output_tokens,
                    cache_read_input_tokens: entry.cache_read_input_tokens,
                    cache_creation_input_tokens: entry.cache_creation_input_tokens,
                    ..Default::default()
                });
            }
            for request in entry.billing {
                if let Some(id) = &request.message_id {
                    requests
                        .entry((model.clone(), id.clone(), request.iteration_index))
                        .and_modify(|previous| previous.merge(&request))
                        .or_insert(request);
                } else {
                    cur.billing.push(request);
                }
            }
        }
    }
    // Forked sessions copy existing API message IDs; copied history is not a
    // second billable request. Legacy totals have no IDs and remain estimates.
    let iterated: HashSet<_> = requests
        .keys()
        .filter(|key| key.2.is_some())
        .map(|key| key.1.clone())
        .collect();
    for ((model, id, iteration), request) in requests {
        if iteration.is_none() && iterated.contains(&id) {
            continue;
        }
        agg.by_model.get_mut(&model).unwrap().billing.push(request);
    }
    for model in agg.by_model.values_mut() {
        model.input_tokens = model.billing.iter().map(|r| r.input_tokens).sum();
        model.output_tokens = model.billing.iter().map(|r| r.output_tokens).sum();
        model.cache_read_input_tokens = model
            .billing
            .iter()
            .map(|r| r.cache_read_input_tokens)
            .sum();
        model.cache_creation_input_tokens = model
            .billing
            .iter()
            .map(|r| r.cache_creation_input_tokens)
            .sum();
        agg.total_input_tokens += model.input_tokens;
        agg.total_output_tokens += model.output_tokens;
        agg.total_cache_read += model.cache_read_input_tokens;
        agg.total_cache_write += model.cache_creation_input_tokens;
    }
    Ok(())
}

fn sync_usage_index(
    conn: &mut Connection,
    root: &Path,
    agg: &mut GlobalUsage,
) -> Result<Vec<UsageScanError>> {
    let mut errors: Vec<UsageScanError> = Vec::new();

    #[derive(Default)]
    struct DiskFile {
        sidecar: Option<(PathBuf, u64, i64)>,
    }
    let mut disk: HashMap<String, DiskFile> = HashMap::new();
    let mut session_count: u32 = 0;

    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if !entry.path().is_dir() {
            continue;
        }
        for f in std::fs::read_dir(entry.path())? {
            let f = match f {
                Ok(f) => f,
                Err(_) => continue,
            };
            let path = f.path();
            let name = match path.file_name().and_then(|s| s.to_str()) {
                Some(n) => n.to_string(),
                None => continue,
            };
            if name.ends_with(".jsonl") {
                session_count += 1;
                continue;
            }
            if !name.ends_with(".claudinal.json") {
                continue;
            }
            let session_id = name.trim_end_matches(".claudinal.json").to_string();
            let meta = match path.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let mtime_millis = meta
                .modified()
                .ok()
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            disk.insert(
                session_id,
                DiskFile {
                    sidecar: Some((path, meta.len(), mtime_millis)),
                },
            );
        }
    }
    agg.session_count = session_count;

    let tx = store::begin_write(conn)?;

    let mut existing: HashMap<String, (i64, i64, Option<String>)> = HashMap::new();
    {
        let mut stmt =
            tx.prepare("SELECT session_id, sidecar_mtime_millis, sidecar_size, transcript_signature FROM session_usage")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (sid, mtime, size, signature) = row?;
            existing.insert(sid, (mtime, size, signature));
        }
    }

    for (session_id, file) in &disk {
        let Some((path, size, mtime)) = file.sidecar.as_ref() else {
            continue;
        };
        let size_i = as_i64(*size, "sidecar_size")?;
        let sources = UsageSources::discover(path, session_id)?;
        let prev = existing.remove(session_id);
        if let Some((prev_mtime, prev_size, prev_signature)) = prev {
            if prev_mtime == *mtime
                && prev_size == size_i
                && prev_signature.as_deref() == Some(sources.signature.as_str())
            {
                continue;
            }
        }

        let raw = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                upsert_error(
                    &tx,
                    session_id,
                    path,
                    *size,
                    *mtime,
                    format!("read failed: {e}"),
                )?;
                agg.skipped_sidecar_count += 1;
                errors.push(UsageScanError {
                    path: path.display().to_string(),
                    reason: format!("read failed: {e}"),
                });
                continue;
            }
        };
        let v: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                upsert_error(
                    &tx,
                    session_id,
                    path,
                    *size,
                    *mtime,
                    format!("json parse failed: {e}"),
                )?;
                agg.skipped_sidecar_count += 1;
                errors.push(UsageScanError {
                    path: path.display().to_string(),
                    reason: format!("json parse failed: {e}"),
                });
                continue;
            }
        };
        // A GUI sidecar marks the session; a running session may not have a
        // result yet. Its persisted assistant requests can already be counted.
        let result = &v["result"];
        let cost_usd = result
            .get("total_cost_usd")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0);
        let mut by_model_map: HashMap<String, ModelUsageAgg> = HashMap::new();
        if let Some(obj) = result.get("modelUsage").and_then(|x| x.as_object()) {
            for (model, entry) in obj {
                let i = entry
                    .get("inputTokens")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0);
                let o = entry
                    .get("outputTokens")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0);
                let cr = entry
                    .get("cacheReadInputTokens")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0);
                let cw = entry
                    .get("cacheCreationInputTokens")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0);
                let c = entry.get("costUSD").and_then(|x| x.as_f64()).unwrap_or(0.0);
                by_model_map.insert(
                    model.clone(),
                    ModelUsageAgg {
                        input_tokens: i,
                        output_tokens: o,
                        cache_read_input_tokens: cr,
                        cache_creation_input_tokens: cw,
                        cost_usd: c,
                        billing: vec![BillingUsage {
                            input_tokens: i,
                            output_tokens: o,
                            cache_read_input_tokens: cr,
                            cache_creation_input_tokens: cw,
                            cache_creation_1h_input_tokens: entry
                                .get("cacheCreationEphemeral1hInputTokens")
                                .and_then(Value::as_u64),
                            ..Default::default()
                        }],
                    },
                );
            }
        }
        // A transcript covers earlier resumed runtimes, not just the last result.
        // Models without request records retain their sidecar-based estimate.
        for (model, billing) in sources.read()? {
            let entry = by_model_map.entry(model).or_default();
            entry.input_tokens = billing.iter().map(|r| r.input_tokens).sum();
            entry.output_tokens = billing.iter().map(|r| r.output_tokens).sum();
            entry.cache_read_input_tokens = billing.iter().map(|r| r.cache_read_input_tokens).sum();
            entry.cache_creation_input_tokens =
                billing.iter().map(|r| r.cache_creation_input_tokens).sum();
            entry.billing = billing;
        }
        let input_tokens: u64 = by_model_map.values().map(|m| m.input_tokens).sum();
        let output_tokens: u64 = by_model_map.values().map(|m| m.output_tokens).sum();
        let cache_read: u64 = by_model_map
            .values()
            .map(|m| m.cache_read_input_tokens)
            .sum();
        let cache_write: u64 = by_model_map
            .values()
            .map(|m| m.cache_creation_input_tokens)
            .sum();
        let by_model_json = serde_json::to_string(&by_model_map)?;

        tx.execute(
            r#"
            INSERT INTO session_usage
              (session_id, sidecar_path, sidecar_mtime_millis, sidecar_size,
               cost_usd, input_tokens, output_tokens, cache_read, cache_write,
               by_model_json, parse_error, indexed_at, transcript_signature)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11, ?12)
            ON CONFLICT(session_id) DO UPDATE SET
              sidecar_path = excluded.sidecar_path,
              sidecar_mtime_millis = excluded.sidecar_mtime_millis,
              sidecar_size = excluded.sidecar_size,
              cost_usd = excluded.cost_usd,
              input_tokens = excluded.input_tokens,
              output_tokens = excluded.output_tokens,
              cache_read = excluded.cache_read,
              cache_write = excluded.cache_write,
              by_model_json = excluded.by_model_json,
              parse_error = NULL,
              indexed_at = excluded.indexed_at,
              transcript_signature = excluded.transcript_signature
            "#,
            params![
                session_id,
                path.display().to_string(),
                *mtime,
                size_i,
                cost_usd,
                as_i64(input_tokens, "input_tokens")?,
                as_i64(output_tokens, "output_tokens")?,
                as_i64(cache_read, "cache_read")?,
                as_i64(cache_write, "cache_write")?,
                by_model_json,
                store::now_secs(),
                sources.signature,
            ],
        )?;
    }

    for (sid, _) in existing {
        if !disk.contains_key(&sid) {
            tx.execute(
                "DELETE FROM session_usage WHERE session_id = ?1",
                params![sid],
            )?;
        }
    }

    tx.commit()?;
    Ok(errors)
}

fn upsert_error(
    tx: &rusqlite::Transaction<'_>,
    session_id: &str,
    path: &Path,
    size: u64,
    mtime: i64,
    reason: impl Into<String>,
) -> Result<()> {
    let size_i = as_i64(size, "sidecar_size")?;
    tx.execute(
        r#"
        INSERT INTO session_usage
          (session_id, sidecar_path, sidecar_mtime_millis, sidecar_size,
           cost_usd, input_tokens, output_tokens, cache_read, cache_write,
           by_model_json, parse_error, indexed_at)
        VALUES (?1, ?2, ?3, ?4, 0, 0, 0, 0, 0, NULL, ?5, ?6)
        ON CONFLICT(session_id) DO UPDATE SET
          sidecar_path = excluded.sidecar_path,
          sidecar_mtime_millis = excluded.sidecar_mtime_millis,
          sidecar_size = excluded.sidecar_size,
          cost_usd = 0,
          input_tokens = 0,
          output_tokens = 0,
          cache_read = 0,
          cache_write = 0,
          by_model_json = NULL,
          parse_error = excluded.parse_error,
          indexed_at = excluded.indexed_at
        "#,
        params![
            session_id,
            path.display().to_string(),
            mtime,
            size_i,
            reason.into(),
            store::now_secs(),
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod billing_tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    struct Fixture {
        root: PathBuf,
        project: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("claudinal-billing-{}", uuid::Uuid::new_v4()));
            let project = root.join("project");
            std::fs::create_dir_all(&project).unwrap();
            Self { root, project }
        }
        fn sidecar(&self, value: Value) {
            std::fs::write(self.project.join("s.claudinal.json"), value.to_string()).unwrap();
        }
        fn append(&self, relative: &str, value: Value) {
            let path = self.project.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            writeln!(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .unwrap(),
                "{value}"
            )
            .unwrap();
        }
        fn scan(&self, conn: &mut Connection) -> HashMap<String, ModelUsageAgg> {
            sync_usage_index(conn, &self.root, &mut GlobalUsage::default()).unwrap();
            let data: String = conn
                .query_row(
                    "SELECT by_model_json FROM session_usage WHERE session_id='s'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            serde_json::from_str(&data).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            assert!(self
                .root
                .starts_with(std::env::temp_dir().canonicalize().unwrap()));
            std::fs::remove_dir_all(&self.root).unwrap();
        }
    }
    fn request(id: &str, speed: &str, output: u64) -> Value {
        json!({"type":"assistant", "message":{"id":id,"model":"claude-fable-5-2","usage":{
            "input_tokens":10, "output_tokens":output, "cache_read_input_tokens":30,
            "cache_creation_input_tokens":50,"cache_creation":{"ephemeral_5m_input_tokens":10,"ephemeral_1h_input_tokens":40},
            "speed":speed,"inference_geo":"global"
        }}})
    }

    #[test]
    fn request_usage_deduplicates_blocks_and_agents_without_losing_fuller_copies() {
        let f = Fixture::new();
        f.sidecar(json!({"result":{"modelUsage":{"claude-fable-5-2":{"inputTokens":1,"outputTokens":1}}}}));
        f.append("s.jsonl", request("old-runtime", "standard", 10));
        f.append("s.jsonl", request("old-runtime", "standard", 20));
        f.append(
            "s/subagents/agent-a.jsonl",
            request("old-runtime", "standard", 5),
        );
        f.append(
            "s/subagents/agent-a.jsonl",
            request("agent-fast", "fast", 30),
        );
        let mut conn = store::test_connection().unwrap();
        let usage = f.scan(&mut conn).remove("claude-fable-5-2").unwrap();
        assert_eq!(usage.billing.len(), 2);
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_creation_input_tokens
            ),
            (20, 50, 100)
        );
        let fast = usage
            .billing
            .iter()
            .find(|r| r.speed.as_deref() == Some("fast"))
            .unwrap();
        assert_eq!(fast.cache_creation_1h_input_tokens, Some(40));
        assert_eq!(fast.inference_geo.as_deref(), Some("global"));
    }

    #[test]
    fn forked_history_is_billed_once_and_cli_only_sessions_are_excluded() {
        let f = Fixture::new();
        f.sidecar(json!({}));
        f.append("s.jsonl", request("shared", "standard", 30));
        std::fs::write(f.project.join("fork.claudinal.json"), "{}").unwrap();
        f.append("fork.jsonl", request("shared", "standard", 10));
        f.append("fork.jsonl", request("new", "fast", 50));
        f.append("cli-only.jsonl", request("cli", "fast", 1_000_000));
        let mut conn = store::test_connection().unwrap();
        f.scan(&mut conn);
        let mut global = GlobalUsage::default();
        aggregate_model_usage(&conn, &mut global).unwrap();
        let model = &global.by_model["claude-fable-5-2"];
        assert_eq!(model.billing.len(), 2);
        assert_eq!(model.output_tokens, 80);
        assert_eq!(global.total_output_tokens, 80);
        assert_eq!(global.total_cache_write, 100);
    }

    fn fallback_request() -> Value {
        json!({"type":"assistant","message":{"id":"fallback-response","model":"claude-opus-5","usage":{
            "input_tokens":2,"output_tokens":1827,"cache_read_input_tokens":226478,"cache_creation_input_tokens":0,
            "cache_creation":{"ephemeral_1h_input_tokens":2771,"ephemeral_5m_input_tokens":0},"speed":"standard","inference_geo":"global",
            "iterations":[
                {"type":"message","model":"claude-opus-5-5","input_tokens":2,"output_tokens":118,"cache_read_input_tokens":258750,"cache_creation_input_tokens":2771,
                 "cache_creation":{"ephemeral_1h_input_tokens":2771,"ephemeral_5m_input_tokens":0}},
                {"type":"fallback_message","model":"claude-opus-5","input_tokens":2,"output_tokens":1827,"cache_read_input_tokens":226478,"cache_creation_input_tokens":0,
                 "cache_creation":{"ephemeral_1h_input_tokens":0,"ephemeral_5m_input_tokens":0}}
            ]
        }}})
    }

    #[test]
    fn fallback_iterations_use_their_own_model_and_cache_scope() {
        let f = Fixture::new();
        f.sidecar(json!({}));
        f.append("s.jsonl", fallback_request());
        f.append("s.jsonl", fallback_request());
        let usage = f.scan(&mut store::test_connection().unwrap());
        let first = &usage["claude-opus-5-5"].billing[0];
        let served = &usage["claude-opus-5"].billing[0];
        assert_eq!(
            (
                first.output_tokens,
                first.cache_creation_input_tokens,
                first.cache_creation_1h_input_tokens
            ),
            (118, 2771, Some(2771))
        );
        assert_eq!(
            (
                served.output_tokens,
                served.cache_creation_input_tokens,
                served.cache_creation_1h_input_tokens
            ),
            (1827, 0, Some(0))
        );
        assert_eq!(first.speed, None);
        assert_eq!(served.speed.as_deref(), Some("standard"));
        assert_eq!(first.iteration_index, Some(0));
        assert_eq!(served.iteration_index, Some(1));
    }

    #[test]
    fn same_model_iterations_are_distinct_and_replace_streamed_and_forked_summaries() {
        let f = Fixture::new();
        f.sidecar(json!({}));
        let mut summary = request("same-model", "fast", 100);
        f.append("s.jsonl", summary.clone());
        let first = summary["message"]["usage"].clone();
        summary["message"]["usage"]["output_tokens"] = json!(200);
        let second = summary["message"]["usage"].clone();
        summary["message"]["usage"]["iterations"] = json!([first, second]);
        f.append("s.jsonl", summary.clone());
        f.append("s/subagents/agent-a.jsonl", summary.clone());
        summary["message"]["usage"]
            .as_object_mut()
            .unwrap()
            .remove("iterations");
        std::fs::write(f.project.join("fork.claudinal.json"), "{}").unwrap();
        f.append("fork.jsonl", summary);
        let mut conn = store::test_connection().unwrap();
        f.scan(&mut conn);
        let mut global = GlobalUsage::default();
        aggregate_model_usage(&conn, &mut global).unwrap();
        let model = &global.by_model["claude-fable-5-2"];
        assert_eq!(model.billing.len(), 2);
        assert_eq!(model.output_tokens, 300);
        assert_eq!(global.total_cache_write, 100);
        assert!(model
            .billing
            .iter()
            .all(|r| r.speed.as_deref() == Some("fast")));
    }

    #[test]
    fn invalid_iteration_cache_is_not_clamped_or_silently_ignored() {
        let f = Fixture::new();
        let mut request = fallback_request();
        request["message"]["usage"]["iterations"][0]["cache_creation_input_tokens"] = json!(0);
        f.append("s.jsonl", request);
        let source = UsageSources::discover(&f.project.join("s.claudinal.json"), "s").unwrap();
        assert!(source
            .read()
            .unwrap_err()
            .to_string()
            .contains("1 小时缓存用量超过缓存总量"));
    }

    #[test]
    fn empty_or_null_iterations_keep_the_normal_response_usage() {
        let f = Fixture::new();
        f.sidecar(json!({}));
        for (index, iterations) in [json!([]), Value::Null].into_iter().enumerate() {
            let mut value = request(&format!("plain-{index}"), "standard", 10);
            value["message"]["usage"]["iterations"] = iterations;
            f.append("s.jsonl", value);
        }
        let usage = f.scan(&mut store::test_connection().unwrap());
        let model = &usage["claude-fable-5-2"];
        assert_eq!(model.billing.len(), 2);
        assert_eq!(model.output_tokens, 20);
        assert!(model.billing.iter().all(|r| r.iteration_index.is_none()));
    }

    #[test]
    fn prior_billing_cache_reindexes_unchanged_transcripts_for_iterations() {
        let f = Fixture::new();
        f.sidecar(json!({}));
        f.append("s.jsonl", fallback_request());
        let mut conn = store::test_connection().unwrap();
        f.scan(&mut conn);
        conn.execute("UPDATE session_usage SET transcript_signature=replace(transcript_signature,'billing-requests-v3','billing-requests-v2'),by_model_json='{}'", []).unwrap();
        let usage = f.scan(&mut conn);
        assert_eq!(usage["claude-opus-5-5"].cache_creation_input_tokens, 2771);
        assert_eq!(usage["claude-opus-5"].cache_creation_input_tokens, 0);
    }

    #[test]
    fn transcript_and_agent_growth_refresh_cache_without_a_new_sidecar_result() {
        let f = Fixture::new();
        f.sidecar(json!({}));
        f.append("s.jsonl", request("one", "standard", 10));
        let mut conn = store::test_connection().unwrap();
        assert_eq!(f.scan(&mut conn)["claude-fable-5-2"].output_tokens, 10);
        f.append("s.jsonl", request("two", "fast", 20));
        assert_eq!(f.scan(&mut conn)["claude-fable-5-2"].output_tokens, 30);
        f.append("s/subagents/agent-a.jsonl", request("three", "fast", 30));
        let model = f.scan(&mut conn).remove("claude-fable-5-2").unwrap();
        assert_eq!(model.output_tokens, 60);
        assert_eq!(model.billing.len(), 3);
        assert_eq!(f.scan(&mut conn)["claude-fable-5-2"].output_tokens, 60);
    }

    #[test]
    fn missing_transcripts_keep_legacy_totals_and_available_one_hour_metadata() {
        let f = Fixture::new();
        f.sidecar(json!({"result":{"modelUsage":{"claude-opus-5-5":{
            "inputTokens":10,"outputTokens":20,"cacheCreationInputTokens":50,"cacheCreationEphemeral1hInputTokens":40
        }}}}));
        let model = f
            .scan(&mut store::test_connection().unwrap())
            .remove("claude-opus-5-5")
            .unwrap();
        assert_eq!(model.output_tokens, 20);
        assert_eq!(model.billing[0].cache_creation_1h_input_tokens, Some(40));
        assert_eq!(model.billing[0].speed, None);
    }

    #[test]
    fn an_inflight_partial_tail_is_ignored_but_corrupt_completed_records_fail() {
        let f = Fixture::new();
        f.sidecar(json!({}));
        f.append("s.jsonl", request("one", "standard", 10));
        let path = f.project.join("s.jsonl");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"type\":\"\xe4\xb8")
            .unwrap();
        let sources = UsageSources::discover(&f.project.join("s.claudinal.json"), "s").unwrap();
        assert_eq!(sources.read().unwrap()["claude-fable-5-2"].len(), 1);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        let error = sources.read().unwrap_err().to_string();
        assert!(error.contains("s.jsonl:2"), "{error}");
    }
}

/// 扫描 ~/.claude/projects/<encoded>/*.jsonl，按本地时区把 timestamp 桶到 (date, hour, count)。
///
/// 实现：每个 jsonl 在 `heatmap_progress` 里记录 `(last_size, last_mtime, byte_offset)`，
/// 下次只追加扫描 `byte_offset..eof` 的新行。文件被 truncate / 重建（size 变小或
/// mtime 倒退）则整个重扫。**ingest 时不过滤 days**——所有历史事件都入桶，查询时按
/// `days` 切片。这样用户从 days=7 切到 days=30 不会丢早期数据。
pub fn scan_activity_heatmap(days: u32) -> Result<Vec<ActivityCell>> {
    let root = match projects_root() {
        Ok(p) => p,
        Err(_) => return Ok(vec![]),
    };
    if !root.is_dir() {
        return Ok(vec![]);
    }

    let cutoff_local = Local::now() - Duration::days(days as i64);
    let cutoff_date = format!(
        "{:04}-{:02}-{:02}",
        cutoff_local.year(),
        cutoff_local.month(),
        cutoff_local.day()
    );

    let mut conn = store::open()?;
    sync_heatmap_index(&mut conn, &root)?;

    let mut stmt = conn.prepare(
        "SELECT date, hour, count FROM activity_bucket WHERE date >= ?1 ORDER BY date, hour",
    )?;
    let rows = stmt.query_map(params![cutoff_date], |r| {
        Ok(ActivityCell {
            date: r.get(0)?,
            hour: r.get::<_, i64>(1)?.max(0) as u32,
            count: r.get::<_, i64>(2)?.max(0) as u32,
        })
    })?;
    let mut out = Vec::new();
    for cell in rows.flatten() {
        out.push(cell);
    }
    Ok(out)
}

fn sync_heatmap_index(conn: &mut Connection, root: &Path) -> Result<()> {
    let tx = store::begin_write(conn)?;

    let mut progress: HashMap<String, (i64, i64, i64)> = HashMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT file_path, last_size, last_mtime_millis, byte_offset FROM heatmap_progress",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (fp, size, mtime, offset) = row?;
            progress.insert(fp, (size, mtime, offset));
        }
    }

    let mut alive: std::collections::HashSet<String> = std::collections::HashSet::new();

    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if !entry.path().is_dir() {
            continue;
        }
        for f in std::fs::read_dir(entry.path())? {
            let f = match f {
                Ok(f) => f,
                Err(_) => continue,
            };
            let path = f.path();
            if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            let path_str = path.display().to_string();
            alive.insert(path_str.clone());

            let meta = match path.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let modified = match meta.modified() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let mtime_millis = modified
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let size_i = as_i64(meta.len(), "size")?;

            let prev = progress.remove(&path_str);

            let (start_offset, do_scan) = match prev {
                Some((prev_size, prev_mtime, prev_offset)) => {
                    if size_i == prev_size && mtime_millis == prev_mtime {
                        (prev_offset, false)
                    } else if size_i < prev_size || mtime_millis < prev_mtime {
                        (0, true)
                    } else {
                        (prev_offset.min(size_i), true)
                    }
                }
                None => (0, true),
            };

            let new_offset = if do_scan {
                ingest_heatmap_increments(&tx, &path, start_offset)?
            } else {
                start_offset
            };

            tx.execute(
                r#"
                INSERT INTO heatmap_progress (file_path, last_size, last_mtime_millis, byte_offset, last_scanned_at)
                VALUES (?1, ?2, ?3, ?4, ?5)
                ON CONFLICT(file_path) DO UPDATE SET
                  last_size = excluded.last_size,
                  last_mtime_millis = excluded.last_mtime_millis,
                  byte_offset = excluded.byte_offset,
                  last_scanned_at = excluded.last_scanned_at
                "#,
                params![
                    path_str,
                    size_i,
                    mtime_millis,
                    new_offset,
                    store::now_secs(),
                ],
            )?;
        }
    }

    for (fp, _) in progress {
        if !alive.contains(&fp) {
            tx.execute(
                "DELETE FROM heatmap_progress WHERE file_path = ?1",
                params![fp],
            )?;
        }
    }

    tx.commit()?;
    Ok(())
}

fn ingest_heatmap_increments(
    tx: &rusqlite::Transaction<'_>,
    path: &Path,
    start_offset: i64,
) -> Result<i64> {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return Ok(start_offset),
    };
    let total_len = file.metadata()?.len() as i64;
    if start_offset >= total_len {
        return Ok(total_len);
    }
    let seek_to = start_offset.max(0);
    if file.seek(SeekFrom::Start(seek_to as u64)).is_err() {
        return Ok(start_offset);
    }
    let mut reader = BufReader::new(&mut file);
    let mut bytes_read: i64 = seek_to;
    let mut line = String::new();
    let mut buckets: HashMap<(String, u32), u32> = HashMap::new();
    loop {
        line.clear();
        let n = match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        // 不完整行（末尾无 \n）：保留偏移到行首，下次再读。
        let complete = line.ends_with('\n');
        if !complete {
            break;
        }
        bytes_read += n as i64;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let v: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let t = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        if !matches!(t, "user" | "assistant" | "message") {
            continue;
        }
        let ts_str = match v.get("timestamp").and_then(|x| x.as_str()) {
            Some(s) => s,
            None => continue,
        };
        let dt = match DateTime::parse_from_rfc3339(ts_str) {
            Ok(d) => d.with_timezone(&Local),
            Err(_) => continue,
        };
        let date = format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day());
        let hour = dt.hour();
        *buckets.entry((date, hour)).or_insert(0) += 1;
    }

    for ((date, hour), count) in buckets {
        tx.execute(
            r#"
            INSERT INTO activity_bucket (date, hour, count) VALUES (?1, ?2, ?3)
            ON CONFLICT(date, hour) DO UPDATE SET count = count + excluded.count
            "#,
            params![date, hour as i64, count as i64],
        )?;
    }

    Ok(bytes_read)
}

#[allow(dead_code)]
fn _silence_timezone_unused(_: chrono::FixedOffset) {
    let _ = chrono::Utc.timestamp_opt(0, 0);
}
