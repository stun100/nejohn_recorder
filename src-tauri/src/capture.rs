//! Decides when to read game data from the client. Three independent paths,
//! so one missed screen no longer loses a game:
//! 1. End-of-game stats, tried on every tick of every post-game phase
//!    (WaitingForStats, PreEndOfGame, EndOfGame) for up to 3 minutes.
//! 2. Match history backfill on connect, 30 s after a game and every 10
//!    minutes: any recent game not stored yet is fetched in full.
//! 3. The raw bytes are kept on disk before anything else (see store.rs).

use crate::{
    lcu::client::{Api, ApiError},
    store::{Kind, Meta, Store, has_players},
};
use serde_json::Value;
use std::time::{Duration, Instant};

const POST_GAME: [&str; 3] = ["WaitingForStats", "PreEndOfGame", "EndOfGame"];
const EOG_WINDOW: Duration = Duration::from_secs(180);
const BACKFILL_AFTER_GAME: Duration = Duration::from_secs(30);
const BACKFILL_EVERY: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq)]
pub struct Captured {
    pub meta: Meta,
    pub kind: Kind,
    /// False when stored but not queued (non-custom game while only customs upload).
    pub queued: bool,
}

pub struct Capture {
    pub phase: Option<String>,
    post_game_since: Option<Instant>,
    eog_done: bool,
    backfill_at: Instant,
}

impl Capture {
    /// Backfills right away: a fresh connection may have missed games.
    pub fn new(now: Instant) -> Self {
        Self {
            phase: None,
            post_game_since: None,
            eog_done: false,
            backfill_at: now,
        }
    }

    pub async fn tick(
        &mut self,
        api: &impl Api,
        store: &Store,
        upload_all: bool,
        now: Instant,
    ) -> Result<Vec<Captured>, ApiError> {
        let mut captured = Vec::new();
        let phase = api.phase().await?;
        let in_post_game = POST_GAME.contains(&phase.as_str());
        if self.phase.as_deref() != Some(phase.as_str()) {
            tracing::info!(phase, "Game phase changed");
            let was_post_game = self
                .phase
                .as_deref()
                .is_some_and(|p| POST_GAME.contains(&p));
            if in_post_game && !was_post_game {
                self.post_game_since = Some(now);
                self.eog_done = false;
            }
            if was_post_game && !in_post_game {
                self.backfill_at = self.backfill_at.min(now + BACKFILL_AFTER_GAME);
            }
            if phase == "InProgress" {
                // Also look again soon after a game, in case its stats never showed.
                self.backfill_at = self.backfill_at.max(now + BACKFILL_AFTER_GAME);
            }
            self.phase = Some(phase.clone());
        }

        let since = self.post_game_since.unwrap_or(now);
        if in_post_game && !self.eog_done && now.duration_since(since) < EOG_WINDOW {
            match api.eog().await {
                Ok(bytes) => match parse(&bytes) {
                    Some((meta, value)) if has_players(&value) => {
                        let queued = upload_all || meta.is_custom();
                        match store.save(Kind::Eog, &meta, &bytes, queued) {
                            Ok(new) => {
                                tracing::info!(game_id = meta.game_id, "End-of-game stats saved");
                                self.eog_done = true;
                                if new {
                                    captured.push(Captured {
                                        meta,
                                        kind: Kind::Eog,
                                        queued,
                                    });
                                }
                            }
                            Err(error) => tracing::error!(%error, "Cannot save end-of-game stats"),
                        }
                    }
                    _ => tracing::debug!("End-of-game stats not ready yet"),
                },
                Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized),
                Err(error) => tracing::debug!(?error, "End-of-game stats not available yet"),
            }
        } else if in_post_game && !self.eog_done && now.duration_since(since) >= EOG_WINDOW {
            tracing::warn!("End-of-game stats never arrived; match history will be used");
            self.eog_done = true;
        }

        if now >= self.backfill_at && phase != "InProgress" {
            self.backfill_at = now + BACKFILL_EVERY;
            captured.extend(backfill(api, store, upload_all).await?);
        }
        Ok(captured)
    }
}

fn parse(bytes: &[u8]) -> Option<(Meta, Value)> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    Some((Meta::from_json(&value)?, value))
}

async fn backfill(
    api: &impl Api,
    store: &Store,
    upload_all: bool,
) -> Result<Vec<Captured>, ApiError> {
    let games = match api.recent_games().await {
        Ok(g) => g,
        Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized),
        Err(error) => {
            tracing::warn!(?error, "Match history unavailable");
            return Ok(Vec::new());
        }
    };
    let mut captured = Vec::new();
    for game in games {
        if !upload_all && !game.is_custom() {
            continue;
        }
        if store.has(game.game_id, Kind::History) {
            continue;
        }
        let bytes = match api.game(game.game_id).await {
            Ok(b) => b,
            Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized),
            Err(error) => {
                tracing::warn!(
                    game_id = game.game_id,
                    ?error,
                    "Cannot read game from history"
                );
                continue;
            }
        };
        let Some((meta, value)) = parse(&bytes) else {
            tracing::warn!(game_id = game.game_id, "Unreadable game from history");
            continue;
        };
        if !has_players(&value) {
            continue;
        }
        let queued = upload_all || meta.is_custom();
        match store.save(Kind::History, &meta, &bytes, queued) {
            Ok(true) => {
                tracing::info!(game_id = meta.game_id, "Game saved from match history");
                captured.push(Captured {
                    meta,
                    kind: Kind::History,
                    queued,
                });
            }
            Ok(false) => {}
            Err(error) => tracing::error!(%error, "Cannot save game from history"),
        }
    }
    Ok(captured)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lcu::client::GameSummary;
    use std::{collections::VecDeque, sync::Mutex};

    #[derive(Default)]
    struct Mock {
        phases: Mutex<VecDeque<&'static str>>,
        eogs: Mutex<VecDeque<Result<Vec<u8>, ApiError>>>,
        history: Mutex<Vec<GameSummary>>,
        eog_calls: Mutex<usize>,
        game_calls: Mutex<Vec<u64>>,
    }

    impl Api for Mock {
        async fn phase(&self) -> Result<String, ApiError> {
            let mut p = self.phases.lock().unwrap();
            let phase = if p.len() > 1 {
                p.pop_front().unwrap()
            } else {
                p[0]
            };
            Ok(phase.to_owned())
        }
        async fn eog(&self) -> Result<Vec<u8>, ApiError> {
            *self.eog_calls.lock().unwrap() += 1;
            self.eogs
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Err(ApiError::Status(404)))
        }
        async fn recent_games(&self) -> Result<Vec<GameSummary>, ApiError> {
            Ok(self.history.lock().unwrap().clone())
        }
        async fn game(&self, id: u64) -> Result<Vec<u8>, ApiError> {
            self.game_calls.lock().unwrap().push(id);
            let custom = self
                .history
                .lock()
                .unwrap()
                .iter()
                .any(|g| g.game_id == id && g.is_custom());
            Ok(format!(
                r#"{{"gameId":{id},"queueId":{},"gameType":"{}","participants":[{{"championId":1}}]}}"#,
                if custom { 0 } else { 420 },
                if custom { "CUSTOM_GAME" } else { "MATCHED_GAME" }
            )
            .into_bytes())
        }
    }

    fn mock(phases: &[&'static str]) -> Mock {
        let m = Mock::default();
        *m.phases.lock().unwrap() = phases.iter().copied().collect();
        m
    }

    fn eog(id: u64) -> Vec<u8> {
        format!(r#"{{"gameId":{id},"gameType":"CUSTOM_GAME","gameLength":60,"teams":[{{"teamId":100,"players":[{{"championId":1}}]}}]}}"#).into_bytes()
    }

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        (dir, store)
    }

    #[tokio::test]
    async fn eog_arrives_late_in_any_post_game_phase() {
        let (_d, store) = store();
        let api = mock(&[
            "InProgress",
            "WaitingForStats",
            "PreEndOfGame",
            "PreEndOfGame",
            "Lobby",
        ]);
        api.eogs.lock().unwrap().extend([
            Err(ApiError::Status(404)),
            Ok(b"{}".to_vec()), // empty while stats load
            Ok(eog(77)),
        ]);
        let t0 = Instant::now();
        let mut c = Capture::new(t0 + Duration::from_secs(3600)); // no backfill here
        let mut all = Vec::new();
        for i in 0..5 {
            all.extend(
                c.tick(&api, &store, false, t0 + Duration::from_secs(2 * i))
                    .await
                    .unwrap(),
            );
        }
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].meta.game_id, 77);
        assert!(all[0].queued);
        assert_eq!(*api.eog_calls.lock().unwrap(), 3);
        assert!(store.has(77, Kind::Eog));
    }

    #[tokio::test]
    async fn eog_gives_up_after_window() {
        let (_d, store) = store();
        let api = mock(&["EndOfGame"]);
        let t0 = Instant::now();
        let mut c = Capture::new(t0 + Duration::from_secs(3600));
        c.tick(&api, &store, false, t0).await.unwrap();
        c.tick(&api, &store, false, t0 + EOG_WINDOW).await.unwrap();
        c.tick(
            &api,
            &store,
            false,
            t0 + EOG_WINDOW + Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(*api.eog_calls.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn backfill_recovers_missed_games_once() {
        let (_d, store) = store();
        let api = mock(&["Lobby"]);
        *api.history.lock().unwrap() = vec![
            GameSummary {
                game_id: 1,
                queue_id: Some(0),
                game_type: Some("CUSTOM_GAME".into()),
            },
            GameSummary {
                game_id: 2,
                queue_id: Some(420),
                game_type: Some("MATCHED_GAME".into()),
            },
        ];
        let t0 = Instant::now();
        let mut c = Capture::new(t0);
        // Only custom games when "all games" is off.
        let got = c.tick(&api, &store, false, t0).await.unwrap();
        assert_eq!(
            got.iter().map(|g| g.meta.game_id).collect::<Vec<_>>(),
            vec![1]
        );
        // Next run (10 min later), with all games on: only the new one is fetched.
        let got = c
            .tick(&api, &store, true, t0 + BACKFILL_EVERY)
            .await
            .unwrap();
        assert_eq!(
            got.iter().map(|g| g.meta.game_id).collect::<Vec<_>>(),
            vec![2]
        );
        assert_eq!(*api.game_calls.lock().unwrap(), vec![1, 2]);
        // Not again before the next interval.
        assert!(
            c.tick(
                &api,
                &store,
                true,
                t0 + BACKFILL_EVERY + Duration::from_secs(5)
            )
            .await
            .unwrap()
            .is_empty()
        );
    }

    #[tokio::test]
    async fn skipped_results_screen_is_backfilled_after_the_game() {
        let (_d, store) = store();
        // The lobby owner sends everyone back before stats were readable.
        let api = mock(&["InProgress", "WaitingForStats", "Lobby"]);
        *api.history.lock().unwrap() = vec![GameSummary {
            game_id: 9,
            queue_id: Some(0),
            game_type: Some("CUSTOM_GAME".into()),
        }];
        let t0 = Instant::now();
        let mut c = Capture::new(t0 + BACKFILL_EVERY);
        c.tick(&api, &store, false, t0).await.unwrap();
        c.tick(&api, &store, false, t0 + Duration::from_secs(2))
            .await
            .unwrap();
        c.tick(&api, &store, false, t0 + Duration::from_secs(4))
            .await
            .unwrap();
        assert!(!store.has(9, Kind::History));
        let got = c
            .tick(
                &api,
                &store,
                false,
                t0 + Duration::from_secs(4) + BACKFILL_AFTER_GAME,
            )
            .await
            .unwrap();
        assert_eq!(got.len(), 1);
        assert!(store.has(9, Kind::History));
    }

    #[tokio::test]
    async fn auth_errors_bubble_up() {
        let (_d, store) = store();
        let api = mock(&["EndOfGame"]);
        api.eogs
            .lock()
            .unwrap()
            .push_back(Err(ApiError::Unauthorized));
        let t0 = Instant::now();
        let mut c = Capture::new(t0 + BACKFILL_EVERY);
        assert!(matches!(
            c.tick(&api, &store, false, t0).await,
            Err(ApiError::Unauthorized)
        ));
    }
}
