//! Data layer: talks to the pueue daemon through the `pueue` CLI.
//!
//! Using `pueue status --json` + subcommands (rather than pueue-lib's socket
//! protocol) keeps this tolerant of daemon versions and configuration — if
//! `pueue` works in your shell, pueui works too.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct State {
    pub tasks: BTreeMap<String, Task>,
    pub groups: BTreeMap<String, Group>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Group {
    pub status: String,
    pub parallel_tasks: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Task {
    pub id: u64,
    pub command: String,
    pub path: String,
    pub group: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub priority: i64,
    /// Raw status value; shape varies by variant, so it is inspected lazily.
    pub status: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Queued,
    Stashed,
    Running,
    Paused,
    Done,
    Locked,
    Other,
}

impl Kind {
    /// Running or paused — pinned to the emphasized section atop the task list.
    pub fn is_active(self) -> bool {
        matches!(self, Kind::Running | Kind::Paused)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Success,
    Failed(i64),
    Killed,
    Other(String),
}

impl Task {
    pub fn kind(&self) -> Kind {
        let name = match &self.status {
            serde_json::Value::String(s) => s.as_str(),
            serde_json::Value::Object(map) => map.keys().next().map(String::as_str).unwrap_or(""),
            _ => "",
        };
        match name {
            "Queued" => Kind::Queued,
            "Stashed" => Kind::Stashed,
            "Running" => Kind::Running,
            "Paused" => Kind::Paused,
            "Done" => Kind::Done,
            "Locked" => Kind::Locked,
            _ => Kind::Other,
        }
    }

    pub fn outcome(&self) -> Option<Outcome> {
        let result = self.status.get("Done")?.get("result")?;
        Some(match result {
            serde_json::Value::String(s) if s == "Success" => Outcome::Success,
            serde_json::Value::String(s) if s == "Killed" => Outcome::Killed,
            serde_json::Value::String(s) => Outcome::Other(s.clone()),
            serde_json::Value::Object(map) => match map.get("Failed").and_then(|v| v.as_i64()) {
                Some(code) => Outcome::Failed(code),
                None => Outcome::Other(map.keys().next().cloned().unwrap_or_default()),
            },
            other => Outcome::Other(other.to_string()),
        })
    }

    fn stamp(&self, field: &str) -> Option<&str> {
        let inner = self.status.as_object()?.values().next()?.as_object()?;
        inner.get(field)?.as_str()
    }

    /// Wall-clock "HH:MM:SS" straight from pueue's local-offset RFC 3339 string.
    pub fn start_clock(&self) -> Option<String> {
        self.stamp("start")
            .map(|s| s.get(11..19).unwrap_or(s).to_string())
    }

    /// Seconds spent so far: run time for running/done tasks, wait time for queued.
    pub fn elapsed_secs(&self) -> Option<i64> {
        let parse = |s: &str| s.parse::<jiff::Timestamp>().ok();
        let now = jiff::Timestamp::now();
        match self.kind() {
            Kind::Done => {
                let start = parse(self.stamp("start")?)?;
                let end = parse(self.stamp("end")?)?;
                Some(end.as_second() - start.as_second())
            }
            Kind::Running | Kind::Paused => {
                let start = parse(self.stamp("start")?)?;
                Some(now.as_second() - start.as_second())
            }
            _ => {
                let enq = parse(self.stamp("enqueued_at")?)?;
                Some(now.as_second() - enq.as_second())
            }
        }
    }

    /// Last path component — with agent worktrees this is the worktree name.
    pub fn dir_tail(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

pub fn fetch_state() -> Result<State> {
    let out = Command::new("pueue")
        .args(["status", "--json"])
        .output()
        .context("failed to spawn `pueue` — is it installed?")?;
    if !out.status.success() {
        bail!(
            "pueue status failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    serde_json::from_slice(&out.stdout).context("could not parse `pueue status --json`")
}

/// Run a pueue subcommand and return its message for a toast. Multi-line
/// output is joined so nothing useful is dropped (e.g. `add` to a paused
/// group prints the task id on one line and a paused warning on another).
pub fn action(args: &[String]) -> Result<String> {
    let out = Command::new("pueue")
        .args(args)
        .output()
        .context("failed to spawn pueue")?;
    let text = if out.status.success() {
        &out.stdout
    } else {
        &out.stderr
    };
    let msg = String::from_utf8_lossy(text)
        .trim()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    if !out.status.success() {
        bail!("{msg}");
    }
    Ok(if msg.is_empty() {
        format!("pueue {}", args.join(" "))
    } else {
        msg
    })
}

/// Lines pulled on the follow path, cheap enough to refetch every second.
const TAIL_LINES: usize = 400;

/// Lines pulled on the scrollback path. Deliberately a line cap rather than
/// `pueue log --full`: the daemon's JSON cannot be streamed, and pueue's own
/// docs warn that `--full` on a huge log "can use all of your machine's RAM".
/// Since scrolling triggers this fetch on its own, it has to be bounded at
/// the source — 50k lines is far past any real build or test run.
const SCROLLBACK_LINES: usize = 50_000;

/// Second bound on a scrollback fetch, for logs with pathologically long
/// lines that slip under [`SCROLLBACK_LINES`].
pub const MAX_LOG_BYTES: usize = 8 * 1024 * 1024;

/// Stands in for output dropped at either scrollback bound, so the gap is
/// visible instead of silently swallowed.
pub const TRUNCATED_MARKER: &str =
    "\u{2026} earlier output dropped (scrollback limit reached) \u{2026}";

/// Fetch a task's captured output through the daemon (`pueue log --json`),
/// which respects the daemon's real configuration (custom pueue_directory,
/// profiles, remote setups). Falls back to reading the default local log
/// path for older pueue versions.
///
/// `full` asks for the scrollback window ([`SCROLLBACK_LINES`]) instead of
/// the [`TAIL_LINES`] follow tail. It is requested on demand because it is
/// far too expensive to run on every refresh.
pub fn fetch_log(id: u64, full: bool) -> String {
    let id_str = id.to_string();
    // One line past the cap: getting it back is what proves there is more
    // history behind it, which is what the marker reports.
    let want = if full {
        SCROLLBACK_LINES + 1
    } else {
        TAIL_LINES
    };
    let want_str = want.to_string();
    // `--lines` is required either way: `--json` alone returns only a handful
    // of trailing lines.
    let args = ["log", &id_str, "--json", "--lines", &want_str];
    let out = Command::new("pueue").args(args).output();
    if let Ok(out) = out
        && out.status.success()
        && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out.stdout)
        && let Some(s) = v
            .get(&id_str)
            .and_then(|t| t.get("output"))
            .and_then(|o| o.as_str())
    {
        return if full {
            cap_tail(s, SCROLLBACK_LINES, MAX_LOG_BYTES)
        } else {
            s.to_string()
        };
    }
    let bytes = if full {
        MAX_LOG_BYTES as u64
    } else {
        64 * 1024
    };
    log_tail_file(id, bytes)
}

/// Keep the last `max_lines` lines and `max_bytes` bytes of a scrollback
/// fetch, marking the cut when either bound bites. Both limits are parameters
/// rather than the consts so tests can exercise the boundaries cheaply.
pub fn cap_tail(s: &str, max_lines: usize, max_bytes: usize) -> String {
    let mut kept = s;
    let mut cut = false;

    let total = s.lines().count();
    if total > max_lines {
        let mut idx = 0;
        for _ in 0..total - max_lines {
            match kept[idx..].find('\n') {
                Some(i) => idx += i + 1,
                None => {
                    idx = kept.len();
                    break;
                }
            }
        }
        kept = &kept[idx..];
        cut = true;
    }

    if kept.len() > max_bytes {
        let from = kept.len() - max_bytes;
        // Resume just past the first newline at or after the cut. b'\n' is
        // ASCII, so the index is always a char boundary — slicing at a raw
        // byte offset would panic on multibyte content — and the straddled
        // line is dropped.
        let start = match kept.as_bytes()[from..].iter().position(|&b| b == b'\n') {
            Some(i) => from + i + 1,
            // No line break in the kept window (one enormous line): step to
            // the next char boundary rather than dropping everything.
            None => (from..=kept.len())
                .find(|&i| kept.is_char_boundary(i))
                .unwrap_or(kept.len()),
        };
        kept = &kept[start..];
        cut = true;
    }

    if cut {
        format!("{TRUNCATED_MARKER}\n{kept}")
    } else {
        kept.to_string()
    }
}

/// Default local log location (pueue's `dirs::data_local_dir()` layout).
fn log_path(id: u64) -> PathBuf {
    let base = std::env::var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share")
        });
    base.join("pueue/task_logs").join(format!("{id}.log"))
}

fn log_tail_file(id: u64, max_bytes: u64) -> String {
    let path = log_path(id);
    let Ok(mut f) = std::fs::File::open(&path) else {
        return format!("(no log yet for task {id})");
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(max_bytes);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if start > 0 {
        // Drop the first (likely partial) line when we started mid-file.
        if let Some(nl) = text.find('\n') {
            text.drain(..=nl);
        }
    }
    text
}

pub fn fmt_secs(secs: i64) -> String {
    let s = secs.max(0);
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    }
}
