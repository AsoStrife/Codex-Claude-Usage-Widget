//! Numeric usage metadata from Codex's local per-response records. The
//! cumulative token_count notifications are deliberately not added again.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use chrono::DateTime;
use serde::Deserialize;

use crate::claude::cache;
use crate::types::{ModelOutput, TokenUsage};

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<String>,
    payload: Option<Payload>,
}

#[derive(Deserialize)]
struct Payload {
    turn_id: Option<String>,
    model: Option<String>,
    response_id: Option<String>,
    usage: Option<Counts>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default)]
struct Counts {
    input_tokens: u64,
    cached_input_tokens: u64,
    cache_write_input_tokens: u64,
    output_tokens: u64,
}

#[derive(Clone)]
struct Response {
    timestamp: i64,
    model: String,
    usage: Counts,
}

impl Response {
    fn merge(&mut self, other: &Self) {
        self.timestamp = self.timestamp.min(other.timestamp);
        self.usage.input_tokens = self.usage.input_tokens.max(other.usage.input_tokens);
        self.usage.cached_input_tokens = self
            .usage
            .cached_input_tokens
            .max(other.usage.cached_input_tokens);
        self.usage.cache_write_input_tokens = self
            .usage
            .cache_write_input_tokens
            .max(other.usage.cache_write_input_tokens);
        self.usage.output_tokens = self.usage.output_tokens.max(other.usage.output_tokens);
        if self.model == "Unknown model" && other.model != "Unknown model" {
            self.model.clone_from(&other.model);
        }
    }
}

struct Transcript {
    len: u64,
    modified: SystemTime,
    responses: HashMap<String, Response>,
}

#[derive(Default)]
struct TokenIndex {
    files: HashMap<PathBuf, Transcript>,
}

static INDEX: OnceLock<Mutex<TokenIndex>> = OnceLock::new();

pub fn read(resets_at: i64, duration_minutes: i64) -> Result<TokenUsage, String> {
    let root = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|home| PathBuf::from(home).join(".codex"))
        })
        .ok_or("Cannot locate local Codex history.")?;
    INDEX
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| "Unable to read local Codex history.")?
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
        for name in ["sessions", "archived_sessions"] {
            if let Err(error) = collect(&root.join(name), &mut paths) {
                if error.kind() != io::ErrorKind::NotFound {
                    return Err("Unable to read local Codex history.".into());
                }
            }
        }
        if paths.is_empty() {
            return Err("No local Codex history found.".into());
        }
        self.files.retain(|path, _| paths.contains(path));
        for path in paths {
            self.update(&path)
                .map_err(|_| "Unable to read local Codex history.")?;
        }
        let mut responses: HashMap<&String, Response> = HashMap::new();
        for file in self.files.values() {
            for (id, response) in &file.responses {
                responses
                    .entry(id)
                    .and_modify(|current| current.merge(response))
                    .or_insert_with(|| response.clone());
            }
        }
        if responses.is_empty() {
            return Err("Detailed token usage is unavailable in this Codex history.".into());
        }
        let mut total = TokenUsage::default();
        let mut models: HashMap<String, u64> = HashMap::new();
        for response in responses.values() {
            if response.timestamp < start
                || response.timestamp >= resets_at
                || response.timestamp > now
            {
                continue;
            }
            let usage = response.usage;
            // Codex's input_tokens already includes cached input.
            total.input_tokens = total.input_tokens.saturating_add(usage.input_tokens);
            total.cache_read_input_tokens = total
                .cache_read_input_tokens
                .saturating_add(usage.cached_input_tokens);
            total.cache_write_input_tokens = total
                .cache_write_input_tokens
                .saturating_add(usage.cache_write_input_tokens);
            total.uncached_input_tokens = total.uncached_input_tokens.saturating_add(
                usage
                    .input_tokens
                    .saturating_sub(usage.cached_input_tokens)
                    .saturating_sub(usage.cache_write_input_tokens),
            );
            // output_tokens includes reasoning; do not add reasoning tokens again.
            total.output_tokens = total.output_tokens.saturating_add(usage.output_tokens);
            let output = models.entry(response.model.clone()).or_default();
            *output = output.saturating_add(usage.output_tokens);
        }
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
            .is_some_and(|file| file.len == metadata.len() && file.modified == modified)
        {
            return Ok(());
        }
        let mut reader = BufReader::new(File::open(path)?.take(metadata.len()));
        let mut line = Vec::new();
        let mut models = HashMap::new();
        let mut records = Vec::new();
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
                break;
            }
            let Ok(entry) = serde_json::from_slice::<Entry>(
                line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&line),
            ) else {
                continue;
            };
            let Some(payload) = entry.payload else {
                continue;
            };
            match entry.kind.as_deref() {
                Some("turn_context") => {
                    if let (Some(turn), Some(model)) = (
                        payload.turn_id,
                        payload.model.filter(|model| !model.trim().is_empty()),
                    ) {
                        models.insert(turn, model);
                    }
                }
                Some("token_usage_record") => {
                    let (Some(id), Some(usage), Some(timestamp)) =
                        (payload.response_id, payload.usage, entry.timestamp)
                    else {
                        continue;
                    };
                    let Ok(timestamp) = DateTime::parse_from_rfc3339(&timestamp) else {
                        continue;
                    };
                    records.push((
                        id,
                        timestamp.timestamp(),
                        payload.turn_id,
                        payload.model,
                        usage,
                    ));
                }
                _ => {}
            }
        }
        let mut responses: HashMap<String, Response> = HashMap::new();
        for (id, timestamp, turn, model, usage) in records {
            let model = model
                .filter(|model| !model.trim().is_empty())
                .or_else(|| turn.and_then(|turn| models.get(&turn).cloned()))
                .unwrap_or_else(|| "Unknown model".into());
            let response = Response {
                timestamp,
                model,
                usage,
            };
            responses
                .entry(id)
                .and_modify(|current| current.merge(&response))
                .or_insert(response);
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

fn collect(dir: &Path, paths: &mut HashSet<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            collect(&path, paths)?;
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "jsonl") {
            paths.insert(path);
        }
    }
    Ok(())
}
