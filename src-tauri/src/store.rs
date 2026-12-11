//! Captured payloads: raw bytes in files (written before anything else, never
//! overwritten) plus a SQLite index that doubles as the upload queue.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `/lol-end-of-game/v1/eog-stats-block`
    Eog,
    /// `/lol-match-history/v1/games/{id}`
    History,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Eog => "eog",
            Kind::History => "history",
        }
    }
}

/// What the app needs to know about a payload without the server.
#[derive(Debug, Clone, PartialEq)]
pub struct Meta {
    pub game_id: u64,
    pub queue_id: Option<i64>,
    pub game_type: Option<String>,
    pub game_creation: Option<i64>,
    pub duration: Option<i64>,
}

impl Meta {
    pub fn is_custom(&self) -> bool {
        self.game_type.as_deref() == Some("CUSTOM_GAME") || self.queue_id == Some(0)
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let game_id = game_id(v)?;
        let game_type = v.get("gameType").and_then(Value::as_str).map(str::to_owned);
        let queue_id = v
            .get("queueId")
            .and_then(Value::as_i64)
            .or_else(|| v.pointer("/queue/id").and_then(Value::as_i64))
            .or_else(|| match v.get("queueType").and_then(Value::as_str) {
                Some("RANKED_SOLO_5x5") => Some(420),
                Some("RANKED_FLEX_SR") => Some(440),
                _ => None,
            })
            .or_else(|| (game_type.as_deref() == Some("CUSTOM_GAME")).then_some(0));
        let duration = v
            .get("gameDuration")
            .or_else(|| v.get("gameLength"))
            .and_then(Value::as_i64);
        let game_creation = v.get("gameCreation").and_then(Value::as_i64).or_else(|| {
            let ended = v.get("timestamp").and_then(Value::as_i64)?;
            Some(ended - duration.unwrap_or(0) * 1000)
        });
        Some(Self {
            game_id,
            queue_id,
            game_type,
            game_creation,
            duration,
        })
    }
}

/// Positive numeric `gameId` (number or numeric string).
pub fn game_id(value: &Value) -> Option<u64> {
    let id = value.get("gameId")?;
    let n = id
        .as_u64()
        .or_else(|| id.as_str().and_then(|s| s.parse::<u64>().ok()))?;
    (n > 0).then_some(n)
}

/// End-of-game blocks are sometimes empty or partial while stats load.
pub fn has_players(v: &Value) -> bool {
    let teams = v.get("teams").and_then(Value::as_array);
    let participants = v.get("participants").and_then(Value::as_array);
    teams.is_some_and(|t| {
        t.iter().any(|team| {
            team.get("players")
                .and_then(Value::as_array)
                .is_some_and(|p| !p.is_empty())
        })
    }) || participants.is_some_and(|p| !p.is_empty())
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct Pending {
    pub id: i64,
    pub game_id: u64,
    pub path: PathBuf,
    pub attempts: i64,
}

/// One game as shown in the app (all its payloads together).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameRow {
    pub game_id: u64,
    pub queue_id: Option<i64>,
    pub game_type: Option<String>,
    pub game_creation: Option<i64>,
    pub duration: Option<i64>,
    pub captured_at: i64,
    pub kinds: Vec<String>,
    /// uploaded | pending | failed | rejected | skipped
    pub state: String,
    pub last_error: Option<String>,
}

pub struct Store {
    dir: PathBuf,
    db: Mutex<Connection>,
}

const RETRY_BASE_MS: i64 = 30_000;
const RETRY_MAX_MS: i64 = 60 * 60 * 1000;

impl Store {
    pub fn open(dir: &Path) -> rusqlite::Result<Self> {
        fs::create_dir_all(dir.join("payloads"))
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        let db = Connection::open(dir.join("recorder.db"))?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS payloads (
               id INTEGER PRIMARY KEY,
               game_id INTEGER NOT NULL,
               kind TEXT NOT NULL,
               sha256 TEXT NOT NULL,
               path TEXT NOT NULL,
               queue_id INTEGER,
               game_type TEXT,
               game_creation INTEGER,
               duration INTEGER,
               captured_at INTEGER NOT NULL,
               state TEXT NOT NULL DEFAULT 'pending',
               attempts INTEGER NOT NULL DEFAULT 0,
               last_error TEXT,
               next_try_at INTEGER NOT NULL DEFAULT 0,
               UNIQUE (game_id, kind, sha256)
             );",
        )?;
        Ok(Self {
            dir: dir.to_owned(),
            db: Mutex::new(db),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Saves a payload. Returns false if this exact payload was already saved.
    pub fn save(&self, kind: Kind, meta: &Meta, bytes: &[u8], upload: bool) -> io::Result<bool> {
        let sha = hex::encode(Sha256::digest(bytes));
        let path = self.dir.join("payloads").join(format!(
            "{}-{}-{}.json",
            meta.game_id,
            kind.as_str(),
            &sha[..12]
        ));
        match publish(&path, bytes) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let db = self.db.lock().unwrap();
        let inserted = db
            .execute(
                "INSERT OR IGNORE INTO payloads
                   (game_id, kind, sha256, path, queue_id, game_type, game_creation, duration, captured_at, state)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    meta.game_id as i64,
                    kind.as_str(),
                    sha,
                    path.to_string_lossy(),
                    meta.queue_id,
                    meta.game_type,
                    meta.game_creation,
                    meta.duration,
                    now_ms(),
                    if upload { "pending" } else { "skipped" },
                ],
            )
            .map_err(io::Error::other)?;
        Ok(inserted > 0)
    }

    pub fn has(&self, game_id: u64, kind: Kind) -> bool {
        let db = self.db.lock().unwrap();
        db.query_row(
            "SELECT 1 FROM payloads WHERE game_id = ?1 AND kind = ?2",
            params![game_id as i64, kind.as_str()],
            |_| Ok(()),
        )
        .optional()
        .ok()
        .flatten()
        .is_some()
    }

    pub fn next_pending(&self, now: i64) -> Option<Pending> {
        let db = self.db.lock().unwrap();
        db.query_row(
            "SELECT id, game_id, path, attempts FROM payloads
             WHERE state = 'pending' AND next_try_at <= ?1
             ORDER BY captured_at LIMIT 1",
            params![now],
            |r| {
                Ok(Pending {
                    id: r.get(0)?,
                    game_id: r.get::<_, i64>(1)? as u64,
                    path: PathBuf::from(r.get::<_, String>(2)?),
                    attempts: r.get(3)?,
                })
            },
        )
        .optional()
        .ok()
        .flatten()
    }

    pub fn mark_uploaded(&self, id: i64) {
        let db = self.db.lock().unwrap();
        let _ = db.execute(
            "UPDATE payloads SET state = 'uploaded', last_error = NULL WHERE id = ?1",
            params![id],
        );
    }

    /// Try again later, waiting longer after each failure (30 s … 1 h).
    pub fn mark_retry(&self, id: i64, attempts: i64, error: &str, now: i64) {
        let wait = (RETRY_BASE_MS << attempts.clamp(0, 10)).min(RETRY_MAX_MS);
        let db = self.db.lock().unwrap();
        let _ = db.execute(
            "UPDATE payloads SET attempts = attempts + 1, last_error = ?2, next_try_at = ?3 WHERE id = ?1",
            params![id, error, now + wait],
        );
    }

    /// The server refused it; only a manual retry sends it again.
    pub fn mark_rejected(&self, id: i64, error: &str) {
        let db = self.db.lock().unwrap();
        let _ = db.execute(
            "UPDATE payloads SET state = 'rejected', attempts = attempts + 1, last_error = ?2 WHERE id = ?1",
            params![id, error],
        );
    }

    /// Send everything not uploaded yet again now (also skipped games).
    pub fn retry_all(&self) {
        let db = self.db.lock().unwrap();
        let _ = db.execute(
            "UPDATE payloads SET state = 'pending', next_try_at = 0, attempts = 0
             WHERE state IN ('rejected', 'pending')",
            [],
        );
    }

    /// Queue skipped (non-custom) games after the user allowed all games.
    pub fn unskip(&self) {
        let db = self.db.lock().unwrap();
        let _ = db.execute(
            "UPDATE payloads SET state = 'pending', next_try_at = 0 WHERE state = 'skipped'",
            [],
        );
    }

    pub fn pending_count(&self) -> i64 {
        let db = self.db.lock().unwrap();
        db.query_row(
            "SELECT COUNT(*) FROM payloads WHERE state = 'pending'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0)
    }

    pub fn recent(&self, limit: i64) -> Vec<GameRow> {
        let db = self.db.lock().unwrap();
        let Ok(mut stmt) = db.prepare(
            "SELECT game_id, MAX(queue_id), MAX(game_type), MAX(game_creation), MAX(duration),
                    MIN(captured_at), GROUP_CONCAT(kind), GROUP_CONCAT(state), MAX(last_error)
             FROM payloads GROUP BY game_id
             ORDER BY COALESCE(MAX(game_creation), MIN(captured_at)) DESC
             LIMIT ?1",
        ) else {
            return Vec::new();
        };
        let rows = stmt.query_map(params![limit], |r| {
            let kinds: String = r.get(6)?;
            let states: String = r.get(7)?;
            Ok(GameRow {
                game_id: r.get::<_, i64>(0)? as u64,
                queue_id: r.get(1)?,
                game_type: r.get(2)?,
                game_creation: r.get(3)?,
                duration: r.get(4)?,
                captured_at: r.get(5)?,
                kinds: unique(kinds.split(',')),
                state: overall_state(states.split(',')),
                last_error: r.get(8)?,
            })
        });
        rows.map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }
}

fn unique<'a>(it: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut v: Vec<String> = it.map(str::to_owned).collect();
    v.sort();
    v.dedup();
    v
}

fn overall_state<'a>(states: impl Iterator<Item = &'a str>) -> String {
    let states: Vec<&str> = states.collect();
    for s in ["uploaded", "pending", "rejected", "skipped"] {
        if states.contains(&s) {
            return s.to_owned();
        }
    }
    "pending".to_owned()
}

/// Atomic write that never replaces an existing file.
fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| io::Error::other("no parent"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn meta(id: u64) -> Meta {
        Meta {
            game_id: id,
            queue_id: Some(420),
            game_type: Some("MATCHED_GAME".into()),
            game_creation: Some(1_000),
            duration: Some(60),
        }
    }

    #[test]
    fn meta_from_payloads() {
        let history = json!({"gameId": 5, "queueId": 420, "gameType": "MATCHED_GAME", "gameCreation": 10, "gameDuration": 1500, "participants": [{}]});
        let m = Meta::from_json(&history).unwrap();
        assert_eq!(
            (m.queue_id, m.duration, m.game_creation),
            (Some(420), Some(1500), Some(10))
        );
        assert!(!m.is_custom());
        let eog = json!({"gameId": "6", "gameType": "CUSTOM_GAME", "gameLength": 100, "timestamp": 200_000});
        let m = Meta::from_json(&eog).unwrap();
        assert_eq!(
            (m.game_id, m.queue_id, m.game_creation),
            (6, Some(0), Some(100_000))
        );
        assert!(m.is_custom());
        for bad in [json!({}), json!({"gameId": 0}), json!({"gameId": "../x"})] {
            assert!(Meta::from_json(&bad).is_none());
        }
        assert!(has_players(&json!({"teams": [{"players": [{}]}]})));
        assert!(!has_players(&json!({"teams": [{"players": []}]})));
        assert!(!has_players(&json!({})));
    }

    #[test]
    fn save_dedupe_and_queue() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        assert!(
            store
                .save(Kind::History, &meta(1), b"{\"a\":1}", true)
                .unwrap()
        );
        assert!(
            !store
                .save(Kind::History, &meta(1), b"{\"a\":1}", true)
                .unwrap()
        );
        assert!(store.save(Kind::Eog, &meta(1), b"{\"b\":1}", true).unwrap());
        assert!(store.save(Kind::History, &meta(2), b"{}", false).unwrap());
        assert!(store.has(1, Kind::History));
        assert!(!store.has(2, Kind::Eog));
        assert_eq!(store.pending_count(), 2);

        let p = store.next_pending(now_ms()).unwrap();
        assert_eq!(std::fs::read(&p.path).unwrap(), b"{\"a\":1}");
        store.mark_retry(p.id, p.attempts, "offline", 0);
        // Backed off: the other payload comes first.
        let q = store.next_pending(1).unwrap();
        assert_ne!(q.id, p.id);
        store.mark_uploaded(q.id);
        assert!(store.next_pending(1).is_none());
        assert_eq!(store.next_pending(RETRY_BASE_MS).unwrap().id, p.id);
        store.mark_rejected(p.id, "bad");

        let games = store.recent(10);
        assert_eq!(games.len(), 2);
        let g1 = games.iter().find(|g| g.game_id == 1).unwrap();
        assert_eq!(g1.kinds, vec!["eog", "history"]);
        assert_eq!(g1.state, "uploaded");
        assert_eq!(
            games.iter().find(|g| g.game_id == 2).unwrap().state,
            "skipped"
        );

        store.unskip();
        store.retry_all();
        assert_eq!(store.pending_count(), 2);
    }
}
