//! On-demand token totals from local Claude Code transcripts. Only numeric
//! usage metadata is retained; prompts, responses and credentials are ignored.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use chrono::DateTime;
use serde::Deserialize;

use super::{cache, install};

use crate::types::ModelOutput;
pub use crate::types::TokenUsage;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TokenCounts {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_input_tokens: u64,
    cache_write_input_tokens: u64,
}

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    id: Option<String>,
    model: Option<String>,
    usage: Option<Usage>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Usage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
}

type ResponseId = (String, Option<String>);

#[derive(Clone)]
struct Response {
    timestamp: i64,
    model: String,
    tokens: TokenCounts,
}

impl Response {
    fn merge(&mut self, other: &Self) {
        // A streaming response can appear once per content block, and resumed
        // or forked sessions can copy it into other files. Count it only once.
        self.timestamp = self.timestamp.min(other.timestamp);
        self.tokens.input_tokens = self.tokens.input_tokens.max(other.tokens.input_tokens);
        self.tokens.output_tokens = self.tokens.output_tokens.max(other.tokens.output_tokens);
        self.tokens.cache_read_input_tokens = self
            .tokens
            .cache_read_input_tokens
            .max(other.tokens.cache_read_input_tokens);
        self.tokens.cache_write_input_tokens = self
            .tokens
            .cache_write_input_tokens
            .max(other.tokens.cache_write_input_tokens);
        if self.model == "Unknown model" && other.model != "Unknown model" {
            self.model.clone_from(&other.model);
        }
    }
}

struct Transcript {
    len: u64,
    modified: SystemTime,
    responses: HashMap<ResponseId, Response>,
}

#[derive(Default)]
struct TokenIndex {
    files: HashMap<PathBuf, Transcript>,
}

static INDEX: OnceLock<Mutex<TokenIndex>> = OnceLock::new();

pub fn read(resets_at: i64, duration_minutes: i64) -> Result<TokenUsage, String> {
    let root = install::settings_path()
        .and_then(|path| path.parent().map(|dir| dir.join("projects")))
        .ok_or("Cannot locate local Claude Code history.")?;
    INDEX
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| "Unable to read local Claude Code history.")?
        .read_at(&root, resets_at, duration_minutes, cache::now_seconds())
}

impl TokenIndex {
    fn read_at(
        &mut self,
        root: &Path,
        resets_at: i64,
        duration_minutes: i64,
        now: i64,
    ) -> Result<TokenUsage, String> {
        if !matches!(duration_minutes, 300 | 10080) {
            return Err("Token counts are unavailable for this window.".into());
        }
        let start = resets_at
            .checked_sub(duration_minutes * 60)
            .ok_or("Invalid usage window.")?;
        if resets_at <= now || start > now {
            return Err("This usage window has reset. Refresh the widget.".into());
        }

        let mut paths = HashSet::new();
        collect_transcripts(root, &mut paths).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => "No local Claude Code history found.",
            _ => "Unable to read local Claude Code history.",
        })?;
        if paths.is_empty() {
            return Err("No local Claude Code history found.".into());
        }
        self.files.retain(|path, _| paths.contains(path));
        for path in paths {
            self.update(&path)
                .map_err(|_| "Unable to read local Claude Code history.")?;
        }

        let mut responses: HashMap<&ResponseId, Response> = HashMap::new();
        for file in self.files.values() {
            for (id, response) in &file.responses {
                responses
                    .entry(id)
                    .and_modify(|current| current.merge(response))
                    .or_insert_with(|| response.clone());
            }
        }
        if responses.is_empty() {
            return Err("No token usage found in local Claude Code history.".into());
        }
        let mut total = TokenUsage::default();
        let mut models: HashMap<String, u64> = HashMap::new();
        for response in responses.values() {
            if response.timestamp >= start
                && response.timestamp < resets_at
                && response.timestamp <= now
            {
                total.uncached_input_tokens = total
                    .uncached_input_tokens
                    .saturating_add(response.tokens.input_tokens);
                total.cache_read_input_tokens = total
                    .cache_read_input_tokens
                    .saturating_add(response.tokens.cache_read_input_tokens);
                total.cache_write_input_tokens = total
                    .cache_write_input_tokens
                    .saturating_add(response.tokens.cache_write_input_tokens);
                total.output_tokens = total
                    .output_tokens
                    .saturating_add(response.tokens.output_tokens);
                let output = models.entry(response.model.clone()).or_default();
                *output = output.saturating_add(response.tokens.output_tokens);
            }
        }
        total.input_tokens = total
            .uncached_input_tokens
            .saturating_add(total.cache_read_input_tokens)
            .saturating_add(total.cache_write_input_tokens);
        total.models = models
            .into_iter()
            .map(|(model, output_tokens)| ModelOutput {
                model,
                output_tokens,
            })
            .collect();
        total.models.sort_by(|a, b| {
            b.output_tokens
                .cmp(&a.output_tokens)
                .then_with(|| a.model.cmp(&b.model))
        });
        Ok(total)
    }

    fn update(&mut self, path: &Path) -> io::Result<()> {
        let metadata = fs::metadata(path)?;
        let modified = metadata.modified()?;
        if self
            .files
            .get(path)
            .is_some_and(|cached| cached.len == metadata.len() && cached.modified == modified)
        {
            return Ok(());
        }
        // Bound the read to the initial file length: Claude may still be
        // appending. An unfinished final line is retried on the next update.
        let mut reader = BufReader::new(File::open(path)?.take(metadata.len()));
        let mut line = Vec::new();
        let mut responses: HashMap<ResponseId, Response> = HashMap::new();
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            if line.last() != Some(&b'\n') {
                break;
            }
            if let Some((id, response)) = parse_response(&line) {
                responses
                    .entry(id)
                    .and_modify(|current| current.merge(&response))
                    .or_insert(response);
            }
        }
        self.files.insert(
            path.to_path_buf(),
            Transcript {
                len: metadata.len(),
                modified,
                responses,
            },
        );
        Ok(())
    }
}

fn collect_transcripts(dir: &Path, paths: &mut HashSet<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        // Do not follow symlinks or junctions outside the history directory.
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            collect_transcripts(&path, paths)?;
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "jsonl") {
            paths.insert(path);
        }
    }
    Ok(())
}

fn parse_response(line: &[u8]) -> Option<(ResponseId, Response)> {
    let entry: Entry =
        serde_json::from_slice(line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line)).ok()?;
    if entry.kind.as_deref() != Some("assistant") {
        return None;
    }
    let message = entry.message?;
    if message.model.as_deref() == Some("<synthetic>") {
        return None;
    }
    let id = message.id?;
    let usage = message.usage?;
    let timestamp = DateTime::parse_from_rfc3339(entry.timestamp.as_deref()?)
        .ok()?
        .timestamp();
    Some((
        (id, entry.request_id),
        Response {
            timestamp,
            model: message
                .model
                .filter(|model| !model.trim().is_empty())
                .unwrap_or_else(|| "Unknown model".into()),
            tokens: TokenCounts {
                input_tokens: usage.input_tokens.unwrap_or(0),
                output_tokens: usage.output_tokens.unwrap_or(0),
                cache_read_input_tokens: usage.cache_read_input_tokens.unwrap_or(0),
                cache_write_input_tokens: usage.cache_creation_input_tokens.unwrap_or(0),
            },
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    const NOW: i64 = 1_795_702_000;
    const RESET: i64 = NOW + 3_600;
    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct History(PathBuf);

    impl History {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "ai-widget-tokens-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write(&self, name: &str, contents: &str) {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
    }

    impl Drop for History {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn response(id: &str, timestamp: i64, output: u64) -> String {
        let timestamp = DateTime::from_timestamp(timestamp, 0).unwrap().to_rfc3339();
        format!(
            "{}\n",
            json!({
                "type": "assistant", "timestamp": timestamp, "requestId": format!("req-{id}"),
                "message": { "id": id, "model": "claude-test", "content": [{"text": "ignored"}],
                    "usage": { "input_tokens": 2, "cache_creation_input_tokens": 30,
                        "cache_read_input_tokens": 100, "output_tokens": output,
                        "output_tokens_details": { "thinking_tokens": 3 } } }
            })
        )
    }

    #[test]
    fn aligns_both_windows_and_deduplicates_streams_forks_and_subagents() {
        let history = History::new();
        let current = response("current", NOW - 60, 10);
        history.write(
            "project/main.jsonl",
            &format!(
                "{}{}{}{}{}{}not json\n",
                current,
                current,
                response("week", NOW - 30_000, 20),
                response("old", RESET - 604_801, 90),
                response("start", RESET - 18_000, 5),
                response("future", NOW + 1, 90),
            ),
        );
        history.write("project/fork.jsonl", &current);
        history.write(
            "project/session/subagents/agent.jsonl",
            &response("agent", NOW - 10, 7),
        );
        let mut index = TokenIndex::default();
        assert_eq!(
            index.read_at(&history.0, RESET, 300, NOW).unwrap(),
            TokenUsage {
                input_tokens: 396,
                output_tokens: 22,
                uncached_input_tokens: 6,
                cache_read_input_tokens: 300,
                cache_write_input_tokens: 90,
                models: vec![ModelOutput {
                    model: "claude-test".into(),
                    output_tokens: 22
                }],
            }
        );
        assert_eq!(
            index.read_at(&history.0, RESET, 10080, NOW).unwrap(),
            TokenUsage {
                input_tokens: 528,
                output_tokens: 42,
                uncached_input_tokens: 8,
                cache_read_input_tokens: 400,
                cache_write_input_tokens: 120,
                models: vec![ModelOutput {
                    model: "claude-test".into(),
                    output_tokens: 42
                }],
            }
        );
        assert!(index.read_at(&history.0, RESET, 300, RESET).is_err());
        assert!(index.read_at(&history.0, RESET, i64::MAX, NOW).is_err());
    }

    #[test]
    fn updates_changed_logs_and_retries_incomplete_lines() {
        let history = History::new();
        let first = response("first", NOW - 60, 10);
        let second = response("second", NOW - 10, 20);
        history.write("project/main.jsonl", &(first.clone() + second.trim_end()));
        let mut index = TokenIndex::default();
        assert_eq!(
            index
                .read_at(&history.0, RESET, 300, NOW)
                .unwrap()
                .output_tokens,
            10
        );
        assert_eq!(
            index
                .read_at(&history.0, RESET, 300, NOW)
                .unwrap()
                .output_tokens,
            10
        );
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(history.0.join("project/main.jsonl"))
            .unwrap();
        file.write_all(b"\n").unwrap();
        assert_eq!(
            index
                .read_at(&history.0, RESET, 300, NOW)
                .unwrap()
                .output_tokens,
            30
        );
        history.write("project/main.jsonl", &first);
        assert_eq!(
            index
                .read_at(&history.0, RESET, 300, NOW)
                .unwrap()
                .output_tokens,
            10
        );
    }

    #[test]
    fn distinguishes_missing_history_from_a_window_with_no_recorded_usage() {
        let history = History::new();
        let mut index = TokenIndex::default();
        assert!(index.read_at(&history.0, RESET, 300, NOW).is_err());
        history.write("project/main.jsonl", &response("old", NOW - 30_000, 10));
        assert_eq!(
            index.read_at(&history.0, RESET, 300, NOW).unwrap(),
            TokenUsage::default()
        );
        fs::remove_file(history.0.join("project/main.jsonl")).unwrap();
        assert!(index.read_at(&history.0, RESET, 300, NOW).is_err());
    }

    #[test]
    fn ignores_synthetic_messages_and_handles_optional_usage_fields() {
        assert!(parse_response(br#"{"type":"assistant","timestamp":"2026-11-26T14:00:00Z","message":{"id":"synthetic","model":"<synthetic>","usage":{"output_tokens":50}}}"#).is_none());
        let (_, response) = parse_response(br#"{"type":"assistant","timestamp":"2026-11-26T14:00:00Z","message":{"id":"real","usage":{"input_tokens":null,"output_tokens":5}}}"#).unwrap();
        assert_eq!(
            response.tokens,
            TokenCounts {
                input_tokens: 0,
                output_tokens: 5,
                ..TokenCounts::default()
            }
        );
    }
}
