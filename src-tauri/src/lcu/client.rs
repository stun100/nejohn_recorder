//! Local League client API (LCU) over HTTPS with Basic auth.

use super::discover::Credentials;
use serde_json::Value;
use std::{future::Future, time::Duration};

#[derive(Debug)]
pub enum ApiError {
    /// Wrong credentials: the client restarted with a new token.
    Unauthorized,
    /// Client not reachable (closed, starting, or not responding).
    Unavailable,
    Status(u16),
    Invalid,
}

/// One entry of the current summoner's match history list.
#[derive(Debug, Clone, PartialEq)]
pub struct GameSummary {
    pub game_id: u64,
    pub queue_id: Option<i64>,
    pub game_type: Option<String>,
}

impl GameSummary {
    pub fn is_custom(&self) -> bool {
        self.game_type.as_deref() == Some("CUSTOM_GAME") || self.queue_id == Some(0)
    }
}

pub trait Api {
    fn phase(&self) -> impl Future<Output = Result<String, ApiError>> + Send;
    fn eog(&self) -> impl Future<Output = Result<Vec<u8>, ApiError>> + Send;
    fn recent_games(&self) -> impl Future<Output = Result<Vec<GameSummary>, ApiError>> + Send;
    fn game(&self, game_id: u64) -> impl Future<Output = Result<Vec<u8>, ApiError>> + Send;
}

pub struct LcuClient {
    http: reqwest::Client,
    credentials: Credentials,
}

impl LcuClient {
    pub fn new(credentials: Credentials) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            // The client serves a certificate signed by Riot's own root.
            .danger_accept_invalid_certs(true)
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self { http, credentials })
    }

    async fn get(&self, endpoint: &str) -> Result<Vec<u8>, ApiError> {
        let response = self
            .http
            .get(format!(
                "https://127.0.0.1:{}{endpoint}",
                self.credentials.port
            ))
            .basic_auth("riot", Some(&self.credentials.password))
            .send()
            .await
            .map_err(|_| ApiError::Unavailable)?;
        let status = response.status().as_u16();
        if status == 401 || status == 403 {
            return Err(ApiError::Unauthorized);
        }
        if !response.status().is_success() {
            return Err(ApiError::Status(status));
        }
        response
            .bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|_| ApiError::Unavailable)
    }
}

impl Api for LcuClient {
    async fn phase(&self) -> Result<String, ApiError> {
        serde_json::from_slice(&self.get("/lol-gameflow/v1/gameflow-phase").await?)
            .map_err(|_| ApiError::Invalid)
    }

    async fn eog(&self) -> Result<Vec<u8>, ApiError> {
        self.get("/lol-end-of-game/v1/eog-stats-block").await
    }

    async fn recent_games(&self) -> Result<Vec<GameSummary>, ApiError> {
        let bytes = self
            .get("/lol-match-history/v1/products/lol/current-summoner/matches?begIndex=0&endIndex=20")
            .await?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| ApiError::Invalid)?;
        Ok(summaries(&value))
    }

    async fn game(&self, game_id: u64) -> Result<Vec<u8>, ApiError> {
        self.get(&format!("/lol-match-history/v1/games/{game_id}"))
            .await
    }
}

/// Games from a match-history list (`{"games": {"games": [...]}}`).
pub fn summaries(value: &Value) -> Vec<GameSummary> {
    let list = value
        .pointer("/games/games")
        .or_else(|| value.get("games"))
        .and_then(Value::as_array);
    list.into_iter()
        .flatten()
        .filter_map(|g| {
            Some(GameSummary {
                game_id: crate::store::game_id(g)?,
                queue_id: g.get("queueId").and_then(Value::as_i64),
                game_type: g.get("gameType").and_then(Value::as_str).map(str::to_owned),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_list() {
        let v = serde_json::json!({"games": {"games": [
            {"gameId": 11, "queueId": 420, "gameType": "MATCHED_GAME"},
            {"gameId": 12, "queueId": 0, "gameType": "CUSTOM_GAME"},
            {"gameId": -1},
        ]}});
        let s = summaries(&v);
        assert_eq!(s.len(), 2);
        assert!(!s[0].is_custom());
        assert!(s[1].is_custom());
        assert!(summaries(&serde_json::json!({})).is_empty());
    }
}
