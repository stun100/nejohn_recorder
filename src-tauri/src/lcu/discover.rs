//! Finds the running League client and the credentials of its local API.
//!
//! First choice is the `LeagueClientUx` process's command line, which holds
//! the port and token and works for any install folder. Lockfiles are the
//! fallback: a path set in Settings, the one next to the running client,
//! then the default install locations.

use std::path::{Path, PathBuf};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

// Deliberately no Debug: the password must never appear in logs.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub port: u16,
    pub password: String,
}

impl Credentials {
    /// `LeagueClient:<pid>:<port>:<password>:https`
    pub fn from_lockfile(input: &str) -> Option<Self> {
        let parts: Vec<_> = input.trim_end_matches(['\r', '\n']).split(':').collect();
        if parts.len() != 5 || parts[4] != "https" || parts[3].is_empty() {
            return None;
        }
        let port = parts[2].parse::<u16>().ok().filter(|p| *p > 0)?;
        Some(Self {
            port,
            password: parts[3].to_owned(),
        })
    }

    /// `--app-port=1234 --remoting-auth-token=xyz` from the client's arguments.
    pub fn from_args<S: AsRef<str>>(args: &[S]) -> Option<Self> {
        let value = |key: &str| {
            args.iter()
                .find_map(|a| a.as_ref().strip_prefix(key))
                .map(|v| v.trim_matches('"').to_owned())
        };
        let port = value("--app-port=")?
            .parse::<u16>()
            .ok()
            .filter(|p| *p > 0)?;
        let password = value("--remoting-auth-token=").filter(|p| !p.is_empty())?;
        Some(Self { port, password })
    }
}

/// Install folder named on the client's command line, if any.
pub fn install_dir<S: AsRef<str>>(args: &[S]) -> Option<PathBuf> {
    args.iter()
        .find_map(|a| a.as_ref().strip_prefix("--install-directory="))
        .map(|v| PathBuf::from(v.trim_matches('"')))
}

pub fn default_lockfiles() -> Vec<PathBuf> {
    if cfg!(target_os = "windows") {
        vec![
            PathBuf::from(r"C:\Riot Games\League of Legends\lockfile"),
            PathBuf::from(r"D:\Riot Games\League of Legends\lockfile"),
        ]
    } else {
        vec![PathBuf::from(
            "/Applications/League of Legends.app/Contents/LoL/lockfile",
        )]
    }
}

fn read_lockfile(path: &Path) -> Option<Credentials> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| Credentials::from_lockfile(&s))
}

fn is_client_process(name: &str) -> bool {
    let name = name.trim_end_matches(".exe");
    name == "LeagueClientUx"
}

pub fn discover(sys: &mut System, lockfile_override: Option<&Path>) -> Option<Credentials> {
    if let Some(found) = lockfile_override.and_then(read_lockfile) {
        return Some(found);
    }
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let mut lockfiles = Vec::new();
    for process in sys.processes().values() {
        if !is_client_process(&process.name().to_string_lossy()) {
            continue;
        }
        let args: Vec<String> = process
            .cmd()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        if let Some(found) = Credentials::from_args(&args) {
            return Some(found);
        }
        if let Some(dir) = install_dir(&args) {
            lockfiles.push(dir.join("lockfile"));
        }
    }
    lockfiles.extend(default_lockfiles());
    lockfiles.iter().find_map(|p| read_lockfile(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockfile() {
        let c = Credentials::from_lockfile("LeagueClient:12:51234:secret:https\r\n").unwrap();
        assert_eq!(c.port, 51234);
        assert_eq!(c.password, "secret");
        for bad in [
            "",
            "LeagueClient:1:0:x:https",
            "LeagueClient:1:65536:x:https",
            "LeagueClient:1:1::https",
            "LeagueClient:1:1:x:http",
        ] {
            assert!(Credentials::from_lockfile(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn args() {
        let args = [
            "/Applications/League of Legends.app/Contents/LoL/LeagueClient.app/Contents/MacOS/LeagueClientUx",
            "--riotclient-auth-token=other",
            "--app-port=60123",
            "--remoting-auth-token=abc_DEF-1",
            "--install-directory=/Applications/League of Legends.app/Contents/LoL",
        ];
        let c = Credentials::from_args(&args).unwrap();
        assert_eq!(c.port, 60123);
        assert_eq!(c.password, "abc_DEF-1");
        assert_eq!(
            install_dir(&args).unwrap(),
            PathBuf::from("/Applications/League of Legends.app/Contents/LoL")
        );
        assert!(Credentials::from_args(&["--app-port=1"]).is_none());
        assert!(Credentials::from_args(&["--app-port=x", "--remoting-auth-token=a"]).is_none());
        // Windows quotes some values.
        let quoted = [
            "\"--app-port=5\"".trim_matches('"'),
            "--remoting-auth-token=\"t\"",
        ];
        assert_eq!(Credentials::from_args(&quoted).unwrap().password, "t");
    }

    #[test]
    fn process_names() {
        assert!(is_client_process("LeagueClientUx"));
        assert!(is_client_process("LeagueClientUx.exe"));
        assert!(!is_client_process("LeagueClientUxRender"));
        assert!(!is_client_process("LeagueClient"));
    }
}
