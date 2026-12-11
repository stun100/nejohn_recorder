# DDR.gg 경기 기록기 (desktop recorder)

A small tray / menu-bar app for Windows and macOS. It reads finished games from the
local League client and uploads them to DDR.gg, where they show up on `/match`.
Replaces the old `lolco` CLI. The website it uploads to is in `../nejohn_website`.

Built with **Tauri 2** (Rust + the system webview): ~10 MB, and when the window is
closed only the Rust process keeps running in the tray.

## How a game is captured

The client's local API (LCU) is unofficial, so the app uses three independent paths:

1. **End-of-game stats** (`/lol-end-of-game/v1/eog-stats-block`), tried every 2 s in
   every post-game phase (`WaitingForStats`, `PreEndOfGame`, `EndOfGame`) for up to
   3 minutes. lolco only tried during `EndOfGame` for ~6 s, which is why games went missing.
2. **Match history backfill** (`/lol-match-history/v1/games/{id}`): on connect, 30 s after
   each game and every 10 minutes, any of the last 20 games not stored yet is fetched in
   full. This also recovers games played while the app wasn't running.
3. Raw responses are written to disk before anything else and never overwritten.

The client is found from the `LeagueClientUx` process's command line (any install
folder), then from lockfiles. Saved payloads go to an upload queue (SQLite) that retries
with backoff and survives restarts. The server merges the same game sent by several
friends.

**모든 게임 올리기** (Settings, on by default for now) uploads ranked/normal games too;
turn it off to upload custom games only.

## Linking to DDR.gg

Click **DDR.gg 연결**: the browser opens `/desktop/link?code=…` on DDR.gg, you check the
code and click 연결, and the app receives a device token (kept in the macOS Keychain /
Windows Credential Manager). Linked devices can be removed on `/me`.

## Develop

Needs Rust (stable), Node 22 and pnpm. The DDR.gg server must be running
(`pnpm dev` in `../nejohn_website`; set **DDR.gg 주소** in the app's settings to its URL).

```sh
pnpm install
pnpm tauri dev
```

Checks:

```sh
cd src-tauri
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
# against a running server, with a device token:
DDRGG_E2E_URL=http://localhost:3000 DDRGG_E2E_TOKEN=... cargo test -- --ignored
```

## Build

```sh
DDRGG_URL=https://your-ddr-gg-domain pnpm tauri build
```

`DDRGG_URL` is the default server baked into the app (otherwise `http://localhost:3000`).

### On GitHub

`.github/workflows/build.yml` runs the checks and builds the macOS `.dmg` (Intel + Apple
Silicon) and the Windows installer (`.exe`) on every push. Download them from the run's
**Artifacts** (Actions tab → the run → bottom of the page).

To publish a release that friends can download:

1. Set the repository variable `DDRGG_URL` (Settings → Secrets and variables → Actions →
   Variables) to the website's address.
2. Raise `version` in `src-tauri/tauri.conf.json` (and `package.json`, `src-tauri/Cargo.toml`).
3. Commit, then tag and push: `git tag v0.1.0 && git push origin v0.1.0`.

The workflow then attaches both installers to a GitHub Release for that tag.

The builds are not code-signed: on macOS right-click the app → Open the first time; on
Windows choose "More info → Run anyway".

Logs: macOS `~/Library/Logs/gg.ddr.recorder/`, Windows `%LOCALAPPDATA%\gg.ddr.recorder\logs\`
(also opened from Settings → 로그 폴더 열기).
