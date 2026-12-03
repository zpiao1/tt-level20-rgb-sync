//! Tracks active loading/running state across T3 Code, Claude Code, Antigravity,
//! and explicit `--busy` CLI markers so the keyboard shimmers whenever an agent runs.

use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use chrono::Utc;
use rusqlite::{Connection, OpenFlags};

use crate::win;

const STALE_MARKER_AGE: Duration = Duration::from_secs(15 * 60);
const STALE_RUN_HOURS: i64 = 2;
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(200);

/// Directory holding `.busy` marker files (`%LOCALAPPDATA%\tt-keyboard-sync\activity`).
pub fn activity_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("tt-keyboard-sync").join("activity")
}

/// Default T3 Code SQLite projection database (`%USERPROFILE%\.t3\userdata\statev2.sqlite`).
pub fn default_t3_db_path() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".t3").join("userdata").join("statev2.sqlite"))
}

fn sanitize_id(raw: &str) -> String {
    let clean: String =
        raw.chars().take(80).map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if clean.is_empty() { "default".to_string() } else { clean }
}

fn marker_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{}.busy", sanitize_id(id)))
}

/// Write or refresh a `.busy` marker (`pid == 0` disables PID-liveness pruning for short-lived hooks).
pub fn set_busy_marker(dir: &Path, id: &str, pid: u32) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = marker_path(dir, id);
    let now_secs = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
    fs::write(&path, format!("pid={pid}\nupdated={now_secs}\n")).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Remove a `.busy` marker if present.
pub fn clear_busy_marker(dir: &Path, id: &str) -> Result<(), String> {
    let path = marker_path(dir, id);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove {}: {e}", path.display())),
    }
}

/// Extract a JSON string value for `key` (minimal parser avoiding a runtime `serde_json` dependency).
fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let pattern = format!("\"{key}\"");
    let mut offset = 0;
    while let Some(pos) = json[offset..].find(&pattern) {
        let mut rest = json[offset + pos + pattern.len()..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            rest = after_colon.trim_start();
            if let Some(inner) = rest.strip_prefix('"') {
                let mut out = String::new();
                let mut escaped = false;
                for ch in inner.chars() {
                    if escaped {
                        out.push(ch);
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        return Some(out);
                    } else {
                        out.push(ch);
                    }
                }
            }
        }
        offset += pos + pattern.len();
    }
    None
}

/// Derive a safe marker ID (`<prefix>_<session>`) from Claude Code or Antigravity hook stdin JSON.
pub fn extract_hook_session_id(prefix: &str, json_text: &str) -> String {
    let p = sanitize_id(prefix);
    let session = ["session_id", "sessionId", "conversation_id", "conversationId"]
        .into_iter()
        .find_map(|k| extract_json_string(json_text, k))
        .filter(|v| !v.trim().is_empty());
    match session {
        Some(s) => format!("{p}_{}", sanitize_id(&s)),
        None => format!("{p}_default"),
    }
}

fn parse_marker_pid(contents: &str) -> Option<u32> {
    contents.lines().find_map(|line| line.strip_prefix("pid=").and_then(|v| v.trim().parse::<u32>().ok()))
}

/// Check if any non-stale `.busy` marker exists in `dir`, pruning dead-PID or expired markers.
pub fn has_active_markers(dir: &Path, now: SystemTime, stale_after: Duration) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };

    let mut active = false;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("busy") {
            continue;
        }
        let age = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|mtime| now.duration_since(mtime).ok())
            .unwrap_or_default();
        if age > stale_after {
            let _ = fs::remove_file(&path);
            continue;
        }
        let pid = fs::read_to_string(&path).ok().and_then(|text| parse_marker_pid(&text)).unwrap_or(0);
        if pid > 0 && !win::is_pid_alive(pid) {
            let _ = fs::remove_file(&path);
            continue;
        }
        active = true;
    }
    active
}

fn wal_path_for(db_path: &Path) -> PathBuf {
    let mut os = OsString::from(db_path.as_os_str());
    os.push("-wal");
    PathBuf::from(os)
}

/// Returns `true` when T3 Code has an active WAL journal and at least one live run, subagent, or workflow.
pub fn t3_code_busy(db_path: &Path) -> bool {
    if !db_path.is_file() {
        return false;
    }
    let wal_len = fs::metadata(wal_path_for(db_path)).map(|m| m.len()).unwrap_or(0);
    if wal_len == 0 {
        return false;
    }

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(db_path, flags) else {
        return false;
    };
    let _ = conn.busy_timeout(SQLITE_BUSY_TIMEOUT);
    let cutoff = (Utc::now() - chrono::Duration::hours(STALE_RUN_HOURS)).format("%Y-%m-%dT%H:%M:%S").to_string();

    const TABLES: [(&str, &str, &str); 3] = [
        ("orchestration_v2_projection_runs", "requested_at", "completed_at"),
        ("orchestration_v2_projection_subagents", "started_at", "completed_at"),
        ("workflow_runs", "started_at", "ended_at"),
    ];

    for (table, start_col, end_col) in TABLES {
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM {table} WHERE {end_col} IS NULL AND status IN ('preparing', 'starting', \
             'running') AND {start_col} >= ?1)"
        );
        if let Ok(exists) = conn.query_row(&sql, [&cutoff], |row| row.get::<_, i64>(0))
            && exists != 0
        {
            return true;
        }
    }
    false
}

/// Evaluate combined activity state across hook/CLI markers and T3 Code SQLite runs.
pub fn is_busy(marker_dir: &Path, t3_db: Option<&Path>) -> bool {
    let marker_active = has_active_markers(marker_dir, SystemTime::now(), STALE_MARKER_AGE);
    let t3_active = t3_db.is_some_and(t3_code_busy);
    marker_active || t3_active
}

/// Spawn background watchers that emit edges via `notify` whenever activity starts or stops.
pub fn spawn_watcher(notify: Box<dyn Fn(bool) + Send>) {
    let marker_dir = activity_dir();
    let _ = fs::create_dir_all(&marker_dir);
    let t3_db = default_t3_db_path();

    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    let marker_tx = wake_tx.clone();
    let _ = win::watch_directory(&marker_dir, move || marker_tx.send(()).is_ok());
    if let Some(t3_parent) = t3_db.as_deref().and_then(Path::parent)
        && t3_parent.is_dir()
    {
        let _ = win::watch_directory(t3_parent, move || wake_tx.send(()).is_ok());
    }

    std::thread::spawn(move || {
        let mut last = is_busy(&marker_dir, t3_db.as_deref());
        notify(last);
        loop {
            let _ = wake_rx.recv_timeout(POLL_INTERVAL);
            // Coalesce rapid bursts of filesystem writes (e.g. SQLite WAL frames).
            while wake_rx.try_recv().is_ok() {}
            let now_busy = is_busy(&marker_dir, t3_db.as_deref());
            if now_busy != last {
                last = now_busy;
                notify(now_busy);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
            let path = std::env::temp_dir().join(format!("tt_kbd_{name}_{}_{}", std::process::id(), uniq));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn marker_lifecycle_and_dead_pid_pruning() {
        let dir = TempDir::new("markers");
        assert!(!has_active_markers(&dir.0, SystemTime::now(), STALE_MARKER_AGE));

        // Short-lived hook marker (`pid = 0`) stays active until cleared or expired.
        set_busy_marker(&dir.0, "claude_abc", 0).unwrap();
        assert!(has_active_markers(&dir.0, SystemTime::now(), STALE_MARKER_AGE));
        clear_busy_marker(&dir.0, "claude_abc").unwrap();
        assert!(!has_active_markers(&dir.0, SystemTime::now(), STALE_MARKER_AGE));

        // Dead OS PID gets pruned automatically on inspection.
        set_busy_marker(&dir.0, "crashed", 999_999_991).unwrap();
        assert!(!has_active_markers(&dir.0, SystemTime::now(), STALE_MARKER_AGE));
        assert!(!marker_path(&dir.0, "crashed").exists());

        // Live OS PID stays active; stale time prunes even pid=0.
        set_busy_marker(&dir.0, "live", std::process::id()).unwrap();
        assert!(has_active_markers(&dir.0, SystemTime::now(), STALE_MARKER_AGE));
        let future = SystemTime::now() + STALE_MARKER_AGE + Duration::from_secs(5);
        assert!(!has_active_markers(&dir.0, future, STALE_MARKER_AGE));
    }

    #[test]
    fn extract_hook_session_id_handles_claude_antigravity_and_empty() {
        assert_eq!(
            extract_hook_session_id("claude", r#"{"session_id":"sess-42/a","hook_event_name":"UserPromptSubmit"}"#),
            "claude_sess-42_a"
        );
        assert_eq!(extract_hook_session_id("agy", r#"{"conversation_id":"conv-99","model":"gemini"}"#), "agy_conv-99");
        assert_eq!(extract_hook_session_id("claude", "{}"), "claude_default");
        assert_eq!(extract_hook_session_id("agy", ""), "agy_default");
    }

    #[test]
    fn t3_code_busy_detects_wal_running_and_completed_rows() {
        let dir = TempDir::new("sqlite");
        let db = dir.0.join("statev2.sqlite");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE orchestration_v2_projection_runs (
                 run_id TEXT PRIMARY KEY,
                 status TEXT NOT NULL,
                 requested_at TEXT NOT NULL,
                 completed_at TEXT
             );
             CREATE TABLE orchestration_v2_projection_subagents (
                 subagent_id TEXT PRIMARY KEY,
                 status TEXT NOT NULL,
                 started_at TEXT NOT NULL,
                 completed_at TEXT
             );
             CREATE TABLE workflow_runs (
                 run_id TEXT PRIMARY KEY,
                 status TEXT NOT NULL,
                 started_at TEXT NOT NULL,
                 ended_at TEXT
             );",
        )
        .unwrap();

        let fresh = Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        conn.execute(
            "INSERT INTO orchestration_v2_projection_runs (run_id, status, requested_at, completed_at) VALUES (?1, ?2, \
             ?3, NULL)",
            ["r1", "running", &fresh],
        )
        .unwrap();
        assert!(t3_code_busy(&db), "fresh running row with active WAL must be busy");

        conn.execute("UPDATE orchestration_v2_projection_runs SET status = 'completed', completed_at = ?1", [&fresh])
            .unwrap();
        assert!(!t3_code_busy(&db), "completed row must not stay busy");

        // Stale row (> 2 hours old) must also be ignored.
        let old = (Utc::now() - chrono::Duration::hours(4)).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        conn.execute(
            "INSERT INTO orchestration_v2_projection_subagents (subagent_id, status, started_at, completed_at) \
             VALUES (?1, ?2, ?3, NULL)",
            ["s1", "running", &old],
        )
        .unwrap();
        assert!(!t3_code_busy(&db), "stale >2h subagent row must not stick");

        // Fresh workflow row makes it busy again.
        conn.execute(
            "INSERT INTO workflow_runs (run_id, status, started_at, ended_at) VALUES (?1, ?2, ?3, NULL)",
            ["w1", "running", &fresh],
        )
        .unwrap();
        assert!(t3_code_busy(&db));
    }
}
