pub mod capture;
pub mod config;
pub mod lcu;
pub mod server;
pub mod store;

use capture::{Capture, Captured};
use config::Settings;
use lcu::{
    client::LcuClient,
    discover::{Credentials, discover},
};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use store::{GameRow, Store, now_ms};
use sysinfo::System;
use tauri::{
    AppHandle, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder, WindowEvent,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::Notify;

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkView {
    pub user_code: String,
    pub verify_url: String,
}

/// Everything the window shows, besides the game list.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub client_connected: bool,
    pub phase: Option<String>,
    pub linked: bool,
    pub account: Option<String>,
    pub account_error: Option<String>,
    pub link: Option<LinkView>,
    pub link_error: Option<String>,
    pub upload_error: Option<String>,
    pub pending: i64,
    pub last_capture_at: Option<i64>,
}

pub struct Shared {
    settings: Mutex<Settings>,
    settings_path: PathBuf,
    token: Mutex<Option<String>>,
    status: Mutex<Status>,
    store: Store,
    http: reqwest::Client,
    wake_uploader: Notify,
    log_dir: PathBuf,
}

type Sh<'a> = State<'a, Arc<Shared>>;

impl Shared {
    fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }
    fn update(&self, app: &AppHandle, f: impl FnOnce(&mut Status)) {
        {
            let mut s = self.status.lock().unwrap();
            f(&mut s);
            s.pending = self.store.pending_count();
        }
        let _ = app.emit("changed", ());
        refresh_tray(app, &self.status.lock().unwrap());
    }
}

// ---- commands for the window ----

#[tauri::command]
fn get_status(sh: Sh) -> Status {
    let mut s = sh.status.lock().unwrap().clone();
    s.pending = sh.store.pending_count();
    s
}

#[tauri::command]
fn get_settings(sh: Sh) -> Settings {
    sh.settings()
}

#[tauri::command]
fn list_games(sh: Sh) -> Vec<GameRow> {
    sh.store.recent(50)
}

#[tauri::command]
fn save_settings(app: AppHandle, sh: Sh, settings: Settings) -> Result<(), String> {
    let before = sh.settings();
    let mut next = settings;
    next.autostart_initialized = before.autostart_initialized;
    next.close_hint_shown = before.close_hint_shown;
    next.lockfile = next.lockfile.filter(|l| !l.trim().is_empty());
    if next.server_url.trim().is_empty() {
        next.server_url = config::DEFAULT_SERVER.to_owned();
    }
    next.save(&sh.settings_path).map_err(|e| e.to_string())?;
    let server_changed = next.server() != before.server();
    if next.upload_all_games && !before.upload_all_games {
        sh.store.unskip();
    }
    *sh.settings.lock().unwrap() = next;
    if server_changed {
        // A token only works on the server that issued it.
        sign_out_inner(&app, &sh);
    }
    sh.wake_uploader.notify_one();
    sh.update(&app, |_| {});
    Ok(())
}

#[tauri::command]
async fn start_link(app: AppHandle, sh: Sh<'_>) -> Result<(), String> {
    let server = sh.settings().server();
    let name = System::host_name().unwrap_or_else(|| "데스크톱".into());
    let start = match server::start_link(&sh.http, &server, &name).await {
        Ok(s) => s,
        Err(e) => {
            sh.update(&app, |s| s.link_error = Some(e.clone()));
            return Err(e);
        }
    };
    sh.update(&app, |s| {
        s.link = Some(LinkView {
            user_code: start.user_code.clone(),
            verify_url: start.verify_url.clone(),
        });
        s.link_error = None;
    });
    let _ = app.opener().open_url(&start.verify_url, None::<&str>);
    let sh = Arc::clone(&sh);
    tauri::async_runtime::spawn(async move { poll_link(app, sh, server, start).await });
    Ok(())
}

async fn poll_link(app: AppHandle, sh: Arc<Shared>, server: String, start: server::LinkStart) {
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let still_ours = sh
            .status
            .lock()
            .unwrap()
            .link
            .as_ref()
            .is_some_and(|l| l.user_code == start.user_code);
        if !still_ours {
            return; // cancelled or replaced by a newer attempt
        }
        if now_ms() > start.expires_at {
            sh.update(&app, |s| {
                s.link = None;
                s.link_error =
                    Some("시간이 지나 코드가 만료되었습니다. 다시 연결해 주세요.".into());
            });
            return;
        }
        match server::poll_link(&sh.http, &server, &start.device_code).await {
            Ok(server::Poll::Approved { token, player_name }) => {
                let saved = config::save_token(&token);
                *sh.token.lock().unwrap() = Some(token);
                sh.update(&app, |s| {
                    s.link = None;
                    s.linked = true;
                    s.account = Some(player_name);
                    s.account_error = None;
                    s.link_error = saved.err();
                });
                sh.wake_uploader.notify_one();
                show_window(&app);
                return;
            }
            Ok(server::Poll::Expired) => {
                sh.update(&app, |s| {
                    s.link = None;
                    s.link_error = Some("코드가 만료되었습니다. 다시 연결해 주세요.".into());
                });
                return;
            }
            Ok(server::Poll::Pending) | Err(_) => {}
        }
    }
}

#[tauri::command]
fn cancel_link(app: AppHandle, sh: Sh) {
    sh.update(&app, |s| s.link = None);
}

fn sign_out_inner(app: &AppHandle, sh: &Shared) {
    config::delete_token();
    *sh.token.lock().unwrap() = None;
    sh.update(app, |s| {
        s.linked = false;
        s.account = None;
        s.account_error = None;
        s.link = None;
    });
}

#[tauri::command]
fn sign_out(app: AppHandle, sh: Sh) {
    sign_out_inner(&app, &sh);
}

#[tauri::command]
fn retry_uploads(app: AppHandle, sh: Sh) {
    sh.store.retry_all();
    sh.wake_uploader.notify_one();
    sh.update(&app, |s| s.upload_error = None);
}

#[tauri::command]
fn open_matches_page(app: AppHandle, sh: Sh) {
    let url = format!("{}/match", sh.settings().server());
    let _ = app.opener().open_url(url, None::<&str>);
}

#[tauri::command]
fn open_data_folder(app: AppHandle, sh: Sh) {
    let _ = app
        .opener()
        .open_path(sh.store.dir().to_string_lossy(), None::<&str>);
}

#[tauri::command]
fn open_log_folder(app: AppHandle, sh: Sh) {
    let _ = app
        .opener()
        .open_path(sh.log_dir.to_string_lossy(), None::<&str>);
}

/// Quits completely (closing the window only hides it to the tray).
#[tauri::command]
fn quit_app(app: AppHandle) {
    app.exit(0);
}

#[tauri::command]
fn get_autostart(app: AppHandle) -> bool {
    app.autolaunch().is_enabled().unwrap_or(false)
}

#[tauri::command]
fn set_autostart(app: AppHandle, enabled: bool) -> Result<(), String> {
    let al = app.autolaunch();
    if enabled { al.enable() } else { al.disable() }.map_err(|e| e.to_string())
}

// ---- background tasks ----

async fn engine(app: AppHandle, sh: Arc<Shared>) {
    let mut sys = System::new();
    let mut client: Option<(Credentials, LcuClient)> = None;
    let mut capture = Capture::new(Instant::now());
    loop {
        if client.is_none() {
            let lockfile = sh.settings().lockfile.map(PathBuf::from);
            match discover(&mut sys, lockfile.as_deref()).map(|c| (c.clone(), LcuClient::new(c))) {
                Some((creds, Ok(api))) => {
                    tracing::info!("League client found");
                    client = Some((creds, api));
                    capture = Capture::new(Instant::now());
                }
                Some((_, Err(error))) => {
                    tracing::error!(%error, "Cannot create local HTTPS client")
                }
                None => {
                    if sh.status.lock().unwrap().client_connected {
                        sh.update(&app, |s| {
                            s.client_connected = false;
                            s.phase = None;
                        });
                    }
                }
            }
        }
        if let Some((_, api)) = &client {
            let upload_all = sh.settings().upload_all_games;
            match capture
                .tick(api, &sh.store, upload_all, Instant::now())
                .await
            {
                Ok(captured) => {
                    let phase = capture.phase.clone();
                    let changed = {
                        let s = sh.status.lock().unwrap();
                        !s.client_connected || s.phase != phase
                    };
                    if changed || !captured.is_empty() {
                        sh.update(&app, |s| {
                            s.client_connected = true;
                            s.phase = phase;
                            if !captured.is_empty() {
                                s.last_capture_at = Some(now_ms());
                            }
                        });
                    }
                    if !captured.is_empty() {
                        notify_captured(&app, &captured);
                        sh.wake_uploader.notify_one();
                    }
                }
                Err(error) => {
                    tracing::info!(?error, "League client unavailable; looking for it again");
                    client = None;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn notify_captured(app: &AppHandle, captured: &[Captured]) {
    // Backfills can bring many games at once: one notification is enough.
    let live = captured.iter().any(|c| c.kind == store::Kind::Eog);
    let body = if live {
        "방금 끝난 경기를 저장했습니다.".to_owned()
    } else {
        format!("지난 경기 {}개를 저장했습니다.", captured.len())
    };
    let _ = app
        .notification()
        .builder()
        .title("DDR.gg 경기 기록기")
        .body(body)
        .show();
}

async fn uploader(app: AppHandle, sh: Arc<Shared>) {
    // Check the saved token once at start.
    let saved = sh.token.lock().unwrap().clone();
    if let Some(token) = saved {
        let server = sh.settings().server();
        match server::me(&sh.http, &server, &token).await {
            server::Auth::Ok(name) => sh.update(&app, |s| {
                s.linked = true;
                s.account = Some(name);
            }),
            server::Auth::Revoked => revoked(&app, &sh),
            server::Auth::Offline => sh.update(&app, |s| {
                s.linked = true;
                s.account_error = Some("서버에 연결할 수 없습니다.".into());
            }),
        }
    }
    loop {
        upload_pending(&app, &sh).await;
        tokio::select! {
            _ = sh.wake_uploader.notified() => {}
            _ = tokio::time::sleep(Duration::from_secs(20)) => {}
        }
    }
}

fn revoked(app: &AppHandle, sh: &Shared) {
    config::delete_token();
    *sh.token.lock().unwrap() = None;
    sh.update(app, |s| {
        s.linked = false;
        s.account = None;
        s.account_error = Some("DDR.gg에서 연결이 해제되었습니다. 다시 연결해 주세요.".into());
    });
}

async fn upload_pending(app: &AppHandle, sh: &Arc<Shared>) {
    loop {
        let Some(token) = sh.token.lock().unwrap().clone() else {
            return;
        };
        let Some(item) = sh.store.next_pending(now_ms()) else {
            return;
        };
        let body = match std::fs::read(&item.path) {
            Ok(b) => b,
            Err(e) => {
                sh.store
                    .mark_rejected(item.id, &format!("파일을 읽을 수 없습니다: {e}"));
                continue;
            }
        };
        let server = sh.settings().server();
        match server::upload(&sh.http, &server, &token, body).await {
            server::Upload::Done => {
                tracing::info!(game_id = item.game_id, "Uploaded");
                sh.store.mark_uploaded(item.id);
                sh.update(app, |s| {
                    s.upload_error = None;
                    s.account_error = None;
                });
            }
            server::Upload::Revoked => {
                revoked(app, sh);
                return;
            }
            server::Upload::Rejected(msg) => {
                tracing::warn!(game_id = item.game_id, msg, "Upload rejected");
                sh.store.mark_rejected(item.id, &msg);
                sh.update(app, |_| {});
            }
            server::Upload::Retry(msg) => {
                tracing::warn!(game_id = item.game_id, msg, "Upload failed; will retry");
                sh.store.mark_retry(item.id, item.attempts, &msg, now_ms());
                sh.update(app, |s| s.upload_error = Some(msg));
                return; // server unreachable: wait before trying the rest
            }
        }
    }
}

// ---- window & tray ----

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    // The window is destroyed when closed, so only the small background
    // process stays in memory; it is rebuilt when opened again.
    match WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
        .title("DDR.gg 경기 기록기")
        .inner_size(420.0, 640.0)
        .min_inner_size(360.0, 480.0)
        .build()
    {
        Ok(w) => {
            let _ = w.set_focus();
        }
        Err(error) => tracing::error!(%error, "Cannot open window"),
    }
}

fn tray_tooltip(s: &Status) -> String {
    let client = if s.client_connected {
        "LoL 연결됨"
    } else {
        "LoL 대기 중"
    };
    let account = if s.linked {
        ""
    } else {
        " · DDR.gg 연결 필요"
    };
    let pending = if s.pending > 0 {
        format!(" · 업로드 대기 {}", s.pending)
    } else {
        String::new()
    };
    format!("DDR.gg 경기 기록기\n{client}{account}{pending}")
}

fn refresh_tray(app: &AppHandle, s: &Status) {
    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_tooltip(Some(tray_tooltip(s)));
    }
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "열기", true, None::<&str>)?;
    let web = MenuItem::with_id(app, "web", "DDR.gg 경기 기록 보기", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "종료", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &web, &quit])?;
    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip("DDR.gg 경기 기록기")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_window(app),
            "web" => {
                let sh = app.state::<Arc<Shared>>();
                let url = format!("{}/match", sh.settings().server());
                let _ = app.opener().open_url(url, None::<&str>);
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

/// The first time the window is closed, say that recording goes on in the tray.
fn first_close_hint(app: &AppHandle) {
    let sh = app.state::<Arc<Shared>>();
    let mut settings = sh.settings.lock().unwrap();
    if settings.close_hint_shown {
        return;
    }
    settings.close_hint_shown = true;
    let _ = settings.save(&sh.settings_path);
    let where_ = if cfg!(target_os = "macos") {
        "메뉴 막대"
    } else {
        "작업 표시줄 트레이(^)"
    };
    let _ = app
        .notification()
        .builder()
        .title("DDR.gg 경기 기록기는 계속 실행 중입니다")
        .body(format!(
            "창을 닫아도 경기를 계속 기록합니다. 완전히 끄려면 {where_}의 아이콘 → 종료를 누르세요."
        ))
        .show();
}

fn init_logging(log_dir: &Path) {
    let _ = std::fs::create_dir_all(log_dir);
    let file = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("recorder")
        .filename_suffix("log")
        .max_log_files(7)
        .build(log_dir);
    // Only our own code: HTTP internals could otherwise log credentials.
    let filter = tracing_subscriber::EnvFilter::new("recorder_lib=info");
    match file {
        Ok(file) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(file)
                .try_init();
        }
        Err(_) => {
            let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
        }
    }
}

pub fn run() {
    let start_hidden = std::env::args().any(|a| a == "--hidden");
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_window(app)
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--hidden"]),
        ))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .invoke_handler(tauri::generate_handler![
            get_status,
            get_settings,
            list_games,
            save_settings,
            start_link,
            cancel_link,
            sign_out,
            retry_uploads,
            open_matches_page,
            open_data_folder,
            open_log_folder,
            get_autostart,
            set_autostart,
            quit_app,
        ])
        .setup(move |app| {
            let paths = app.path();
            let data_dir = paths.app_data_dir()?;
            let log_dir = paths.app_log_dir()?;
            let settings_path = paths.app_config_dir()?.join("settings.json");
            init_logging(&log_dir);
            tracing::info!(version = env!("CARGO_PKG_VERSION"), "Recorder starting");

            let mut settings = Settings::load(&settings_path);
            if !settings.autostart_initialized && !cfg!(debug_assertions) {
                let _ = app.autolaunch().enable();
                settings.autostart_initialized = true;
                let _ = settings.save(&settings_path);
            }
            let store = Store::open(&data_dir).map_err(|e| e.to_string())?;
            let token = config::load_token();
            let shared = Arc::new(Shared {
                settings: Mutex::new(settings),
                settings_path,
                status: Mutex::new(Status {
                    linked: token.is_some(),
                    ..Status::default()
                }),
                token: Mutex::new(token),
                store,
                http: server::http(),
                wake_uploader: Notify::new(),
                log_dir,
            });
            app.manage(Arc::clone(&shared));

            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            build_tray(app.handle())?;
            if !start_hidden {
                show_window(app.handle());
            }
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(engine(handle.clone(), Arc::clone(&shared)));
            tauri::async_runtime::spawn(uploader(handle, shared));
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the app")
        .run(|app, event| match event {
            // Closing the window keeps recording in the tray; only "종료" quits.
            RunEvent::ExitRequested {
                code: None, api, ..
            } => api.prevent_exit(),
            RunEvent::WindowEvent {
                label,
                event: WindowEvent::Destroyed,
                ..
            } if label == "main" => first_close_hint(app),
            _ => {}
        });
}
