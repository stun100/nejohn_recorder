//! DDR.gg API: device linking and uploads.

use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

pub fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .user_agent(concat!("ddrgg-recorder/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("HTTP client")
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkStart {
    pub device_code: String,
    pub user_code: String,
    pub verify_url: String,
    pub expires_at: i64,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum Poll {
    Pending,
    Expired,
    #[serde(rename_all = "camelCase")]
    Approved {
        token: String,
        player_name: String,
    },
}

#[derive(Debug, Deserialize)]
struct Me {
    name: String,
}

#[derive(Debug, Deserialize)]
struct ErrorBody {
    error: String,
}

pub async fn start_link(
    http: &reqwest::Client,
    server: &str,
    name: &str,
) -> Result<LinkStart, String> {
    let res = http
        .post(format!("{server}/api/desktop/link"))
        .json(&json!({ "name": name }))
        .send()
        .await
        .map_err(|_| format!("{server}에 연결할 수 없습니다."))?;
    if !res.status().is_success() {
        return Err(format!("서버 오류 ({})", res.status().as_u16()));
    }
    res.json()
        .await
        .map_err(|_| "서버 응답을 읽을 수 없습니다.".to_owned())
}

pub async fn poll_link(
    http: &reqwest::Client,
    server: &str,
    device_code: &str,
) -> Result<Poll, String> {
    let res = http
        .post(format!("{server}/api/desktop/link/poll"))
        .json(&json!({ "deviceCode": device_code }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    res.json().await.map_err(|e| e.to_string())
}

pub enum Auth {
    Ok(String),
    Revoked,
    Offline,
}

/// Who the token belongs to.
pub async fn me(http: &reqwest::Client, server: &str, token: &str) -> Auth {
    match http
        .get(format!("{server}/api/desktop/me"))
        .bearer_auth(token)
        .send()
        .await
    {
        Ok(r) if r.status().as_u16() == 401 => Auth::Revoked,
        Ok(r) if r.status().is_success() => match r.json::<Me>().await {
            Ok(me) => Auth::Ok(me.name),
            Err(_) => Auth::Offline,
        },
        _ => Auth::Offline,
    }
}

pub enum Upload {
    Done,
    /// Token no longer valid.
    Revoked,
    /// The server refused this payload; retrying won't help.
    Rejected(String),
    /// Try later.
    Retry(String),
}

pub async fn upload(http: &reqwest::Client, server: &str, token: &str, body: Vec<u8>) -> Upload {
    let res = match http
        .post(format!("{server}/api/matches"))
        .bearer_auth(token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return Upload::Retry("서버에 연결할 수 없습니다.".into()),
    };
    let status = res.status().as_u16();
    if res.status().is_success() {
        return Upload::Done;
    }
    if status == 401 {
        return Upload::Revoked;
    }
    let message = res
        .json::<ErrorBody>()
        .await
        .map(|b| b.error)
        .unwrap_or_else(|_| format!("HTTP {status}"));
    if (400..500).contains(&status) && status != 408 && status != 429 {
        Upload::Rejected(message)
    } else {
        Upload::Retry(message)
    }
}

/// Talks to a real DDR.gg server; run with
/// `DDRGG_E2E_URL=http://localhost:3000 DDRGG_E2E_TOKEN=<device token> cargo test -- --ignored`.
#[cfg(test)]
mod e2e {
    use super::*;

    #[tokio::test]
    #[ignore]
    async fn upload_to_server() {
        let server = std::env::var("DDRGG_E2E_URL").expect("DDRGG_E2E_URL");
        let token = std::env::var("DDRGG_E2E_TOKEN").expect("DDRGG_E2E_TOKEN");
        let http = http();
        assert!(matches!(me(&http, &server, &token).await, Auth::Ok(_)));
        assert!(matches!(me(&http, &server, "wrong").await, Auth::Revoked));
        let id = 7_100_000_000 + (crate::store::now_ms() % 1_000_000) as u64;
        let body = format!(
            r#"{{"gameId":{id},"queueId":0,"gameType":"CUSTOM_GAME","gameCreation":{},"gameDuration":1200,
               "participantIdentities":[{{"participantId":1,"player":{{"puuid":"puuid-0","gameName":"Player0","tagLine":"EUW"}}}}],
               "participants":[{{"participantId":1,"teamId":100,"championId":157,"spell1Id":4,"spell2Id":14,
                 "stats":{{"kills":7,"deaths":1,"assists":3,"win":true,"champLevel":16,"item0":3153,"totalMinionsKilled":201}}}}],
               "teams":[{{"teamId":100,"win":"Win"}}]}}"#,
            crate::store::now_ms()
        );
        assert!(matches!(
            upload(&http, &server, &token, body.clone().into_bytes()).await,
            Upload::Done
        ));
        // Uploading the same game again is fine (several friends record it).
        assert!(matches!(
            upload(&http, &server, &token, body.into_bytes()).await,
            Upload::Done
        ));
        assert!(matches!(
            upload(&http, &server, &token, b"{}".to_vec()).await,
            Upload::Rejected(_)
        ));
        assert!(matches!(
            upload(&http, &server, "wrong", b"{}".to_vec()).await,
            Upload::Revoked
        ));
        assert!(matches!(
            upload(&http, "http://127.0.0.1:9", &token, b"{}".to_vec()).await,
            Upload::Retry(_)
        ));
    }
}
