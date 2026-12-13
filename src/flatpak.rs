//! Client for the `flatpak` CLI, scoped to the Flathub remote.
//!
//! Faseela ships flatpak + the signed Flathub descriptor
//! (`/usr/share/flatpak/remotes.d/flathub.flatpakrepo`) in every flavor,
//! so this module only drives the CLI: tab-separated `--columns` output
//! for catalog/search/installed/updates, `remote-info` for details, and
//! streamed `install`/`uninstall`/`update` for mutations. Reads stay
//! unprivileged; mutations run through `pkexec` (unless disabled), the
//! same path nawa mutations take. They cannot rely on flatpak's own
//! polkit system helper: the store spawns the CLI with no tty and
//! `-y`, so the helper may not interact and refuses every deploy
//! ("Flatpak system operation Deploy not allowed for user", no dialog
//! ever shown). Under pkexec flatpak runs as root against the explicit
//! `--system` installation (`/var/lib/flatpak`): the Flathub descriptor
//! in `/usr/share/flatpak/remotes.d/` and the system remote config are
//! exactly what root reads, root's `HOME`/user installation is never
//! the target, and polkit shows the usual admin prompt (dialogless on
//! the live session's empty password, a password prompt once
//! installed). No data is invented: offline or missing-remote failures
//! surface as [`FlatpakError`] with flatpak's own message.

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};

/// One Flathub application row (catalog, search, installed, or update).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlatpakApp {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub version: String,
    pub branch: String,
    /// Remote the row came from (`flathub` for catalog rows).
    pub remote: String,
    pub installed: bool,
    pub installed_version: Option<String>,
    /// Installed size as flatpak reports it (e.g. `12.3 MB`), if known.
    pub size: Option<String>,
}

/// Detail fields from `remote-info` (+ installed state from `info`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlatpakInfo {
    pub app: FlatpakApp,
    pub description: String,
    pub license: String,
    pub runtime: String,
    pub download_size: Option<String>,
    pub installed_size: Option<String>,
}

/// A mutating flatpak operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlatpakAction {
    Install,
    Remove,
    Update,
}

/// Human failure text from flatpak; never raw machine output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatpakError {
    message: String,
    causes: Vec<String>,
}

impl FlatpakError {
    fn new(message: impl Into<String>) -> Self {
        FlatpakError {
            message: message.into(),
            causes: Vec::new(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn causes(&self) -> &[String] {
        &self.causes
    }
}

impl std::fmt::Display for FlatpakError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)?;
        for cause in &self.causes {
            write!(f, ": {cause}")?;
        }
        Ok(())
    }
}

pub struct Client {
    bin: PathBuf,
    remote: String,
    use_pkexec: bool,
}

struct Captured {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

const APP_COLUMNS: &str = "name,description,application,version,branch";

impl Client {
    /// Binary from `FASEELA_STORE_FLATPAK_BIN` (default `flatpak`),
    /// remote from `FASEELA_STORE_FLATPAK_REMOTE` (default `flathub`),
    /// pkexec enabled unless `FASEELA_STORE_PKEXEC=0` (the same toggle
    /// as nawa mutations, so the fake-flatpak dev flow stays promptless).
    pub fn from_env() -> Self {
        let bin = std::env::var_os("FASEELA_STORE_FLATPAK_BIN")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("flatpak"));
        let remote = std::env::var("FASEELA_STORE_FLATPAK_REMOTE")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "flathub".to_string());
        let use_pkexec = std::env::var_os("FASEELA_STORE_PKEXEC")
            .map(|value| value != "0")
            .unwrap_or(true);
        Client {
            bin,
            remote,
            use_pkexec,
        }
    }

    /// Whole Flathub app catalog: `remote-ls <remote> --app`.
    /// First run downloads remote metadata; offline it errors honestly.
    pub fn catalog(&self) -> Result<Vec<FlatpakApp>, FlatpakError> {
        let out = self.capture(&[
            "remote-ls",
            &self.remote,
            "--app",
            &format!("--columns={APP_COLUMNS}"),
        ])?;
        if out.status.success() {
            Ok(mark_installed(
                parse_apps(&out.stdout, &self.remote),
                &self.installed_ids(),
            ))
        } else {
            Err(error_from(&out))
        }
    }

    /// Search Flathub: `search --columns=... TERM`, filtered to the
    /// configured remote (search spans every configured remote).
    pub fn search(&self, term: &str) -> Result<Vec<FlatpakApp>, FlatpakError> {
        let out = self.capture(&["search", &format!("--columns={APP_COLUMNS},remotes"), term])?;
        if out.status.success() || out.stdout.contains('\t') {
            let apps = parse_search(&out.stdout, &self.remote);
            return Ok(mark_installed(apps, &self.installed_ids()));
        }
        // flatpak exits 1 with "No matches found" for an empty result.
        if out.stderr.to_lowercase().contains("no matches") {
            return Ok(Vec::new());
        }
        Err(error_from(&out))
    }

    /// Installed apps: `list --app`.
    pub fn installed(&self) -> Result<Vec<FlatpakApp>, FlatpakError> {
        let out = self.capture(&[
            "list",
            "--app",
            "--columns=name,description,application,version,branch,origin,size",
        ])?;
        if out.status.success() {
            Ok(parse_installed(&out.stdout))
        } else {
            Err(error_from(&out))
        }
    }

    /// Apps with updates: `remote-ls --updates --app`.
    pub fn updates(&self) -> Result<Vec<FlatpakApp>, FlatpakError> {
        let out = self.capture(&[
            "remote-ls",
            "--updates",
            "--app",
            &format!("--columns={APP_COLUMNS}"),
        ])?;
        if out.status.success() {
            let mut apps = parse_apps(&out.stdout, &self.remote);
            let installed = self.installed().unwrap_or_default();
            for app in &mut apps {
                app.installed = true;
                app.installed_version = installed
                    .iter()
                    .find(|row| row.id == app.id)
                    .map(|row| row.version.clone());
            }
            Ok(apps)
        } else {
            Err(error_from(&out))
        }
    }

    /// Detail: `remote-info <remote> ID`, plus installed state.
    pub fn info(&self, id: &str) -> Result<FlatpakInfo, FlatpakError> {
        let out = self.capture(&["remote-info", &self.remote, id])?;
        if !out.status.success() {
            return Err(error_from(&out));
        }
        let mut info = parse_info(&out.stdout, id, &self.remote);
        if let Ok(local) = self.capture(&["info", id])
            && local.status.success()
        {
            let local_info = parse_info(&local.stdout, id, &self.remote);
            info.app.installed = true;
            info.app.installed_version = Some(local_info.app.version);
            if info.installed_size.is_none() {
                info.installed_size = local_info.installed_size;
            }
        }
        Ok(info)
    }

    /// Apply install/remove/update to `ids` (empty update = all),
    /// streaming human progress lines. Runs through pkexec when
    /// enabled: `pkexec /usr/bin/flatpak install --system -y flathub …`
    /// (see the module docs for why flatpak's own helper cannot ask).
    pub fn run(
        &self,
        action: FlatpakAction,
        ids: &[String],
        on_line: &mut dyn FnMut(String),
    ) -> Result<(), FlatpakError> {
        if action != FlatpakAction::Update && ids.is_empty() {
            return Err(FlatpakError::new("no applications specified"));
        }
        let (program, args) = self.run_command(action, ids);
        let mut child = Command::new(&program)
            .args(&args)
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| {
                FlatpakError::new(format!("failed to run {}: {err}", program.display()))
            })?;
        let stdout_pipe = child.stdout.take();
        let stdout_thread = std::thread::spawn(move || {
            let mut lines = Vec::new();
            if let Some(pipe) = stdout_pipe {
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    lines.push(line);
                }
            }
            lines
        });
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        let status = child.wait().map_err(|err| {
            FlatpakError::new(format!("failed to wait for {}: {err}", program.display()))
        })?;
        for line in stdout_thread.join().unwrap_or_default() {
            let line = strip_ansi(&line);
            if !line.trim().is_empty() {
                on_line(line.trim().to_string());
            }
        }
        if status.success() {
            return Ok(());
        }
        // pkexec: 126 = authorization dismissed/denied, 127 = not authorized
        // (or the program could not be executed). It usually explains itself
        // on stderr; only fill in when it said nothing. (Same handling as
        // nawa mutations.)
        if self.use_pkexec && stderr.trim().is_empty() && matches!(status.code(), Some(126 | 127)) {
            return Err(FlatpakError::new(format!(
                "authorization was dismissed or denied (pkexec exited with code {})",
                status.code().unwrap_or_default()
            )));
        }
        Err(error_from(&Captured {
            status,
            stdout: String::new(),
            stderr,
        }))
    }

    /// Program + argv for a mutation. Under pkexec the verb is argv1
    /// after the binary (`exec.argv1`), so a polkit action could match
    /// it later exactly like nawa's; no global flags precede it.
    fn run_command(&self, action: FlatpakAction, ids: &[String]) -> (PathBuf, Vec<String>) {
        let args = run_args(action, &self.remote, ids);
        if self.use_pkexec {
            let mut full = vec![self.pkexec_bin().to_string_lossy().into_owned()];
            full.extend(args);
            (PathBuf::from("pkexec"), full)
        } else {
            (self.bin.clone(), args)
        }
    }

    /// Binary path as pkexec should see it. Polkit matches
    /// `exec.path=/usr/bin/flatpak`, so a bare `flatpak` becomes
    /// `/usr/bin/flatpak`; any other path is passed as given.
    fn pkexec_bin(&self) -> PathBuf {
        if self.bin == *"flatpak" {
            PathBuf::from("/usr/bin/flatpak")
        } else {
            self.bin.clone()
        }
    }

    fn installed_ids(&self) -> Vec<(String, String)> {
        self.installed()
            .map(|apps| apps.into_iter().map(|app| (app.id, app.version)).collect())
            .unwrap_or_default()
    }

    fn capture(&self, args: &[&str]) -> Result<Captured, FlatpakError> {
        let output = Command::new(&self.bin)
            .args(args)
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .output()
            .map_err(|err| {
                FlatpakError::new(format!("failed to run {}: {err}", self.bin.display()))
            })?;
        Ok(Captured {
            status: output.status,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// Mutation argv: explicit `--system` so the target is always the
/// system installation — under pkexec that is what keeps root's own
/// user installation (`/root/.local/share/flatpak`) out of the picture
/// — and `-y` because the GUI confirm dialog already asked.
fn run_args(action: FlatpakAction, remote: &str, ids: &[String]) -> Vec<String> {
    let mut args: Vec<String> = match action {
        FlatpakAction::Install => {
            vec![
                "install".into(),
                "--system".into(),
                "-y".into(),
                remote.into(),
            ]
        }
        FlatpakAction::Remove => vec!["uninstall".into(), "--system".into(), "-y".into()],
        FlatpakAction::Update => vec!["update".into(), "--system".into(), "-y".into()],
    };
    args.extend(ids.iter().cloned());
    args
}

fn mark_installed(mut apps: Vec<FlatpakApp>, installed: &[(String, String)]) -> Vec<FlatpakApp> {
    for app in &mut apps {
        if let Some((_, version)) = installed.iter().find(|(id, _)| *id == app.id) {
            app.installed = true;
            app.installed_version = Some(version.clone());
        }
    }
    apps
}

/// Tab-separated app rows: name, description, application, version, branch.
pub(crate) fn parse_apps(stdout: &str, remote: &str) -> Vec<FlatpakApp> {
    stdout
        .lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 3 || cols[2].trim().is_empty() {
                return None;
            }
            Some(FlatpakApp {
                name: cols[0].trim().to_string(),
                summary: cols[1].trim().to_string(),
                id: cols[2].trim().to_string(),
                version: cols
                    .get(3)
                    .map(|v| v.trim().to_string())
                    .unwrap_or_default(),
                branch: cols
                    .get(4)
                    .map(|v| v.trim().to_string())
                    .unwrap_or_default(),
                remote: remote.to_string(),
                ..FlatpakApp::default()
            })
        })
        .collect()
}

/// Search rows carry a trailing comma-separated `remotes` column; keep
/// only rows offered by the configured remote.
pub(crate) fn parse_search(stdout: &str, remote: &str) -> Vec<FlatpakApp> {
    stdout
        .lines()
        .filter(|line| {
            line.rsplit('\t')
                .next()
                .is_some_and(|remotes| remotes.split(',').any(|name| name.trim() == remote))
        })
        .flat_map(|line| parse_apps(line, remote))
        .collect()
}

/// Installed rows: name, description, application, version, branch,
/// origin, size.
pub(crate) fn parse_installed(stdout: &str) -> Vec<FlatpakApp> {
    stdout
        .lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 3 || cols[2].trim().is_empty() {
                return None;
            }
            Some(FlatpakApp {
                name: cols[0].trim().to_string(),
                summary: cols[1].trim().to_string(),
                id: cols[2].trim().to_string(),
                version: cols
                    .get(3)
                    .map(|v| v.trim().to_string())
                    .unwrap_or_default(),
                branch: cols
                    .get(4)
                    .map(|v| v.trim().to_string())
                    .unwrap_or_default(),
                remote: cols
                    .get(5)
                    .map(|v| v.trim().to_string())
                    .unwrap_or_default(),
                installed: true,
                installed_version: cols.get(3).map(|v| v.trim().to_string()),
                size: cols
                    .get(6)
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty()),
            })
        })
        .collect()
}

/// `remote-info`/`info` key: value block. The first line is
/// "Name - Summary"; the rest are `Key: value` pairs.
pub(crate) fn parse_info(stdout: &str, id: &str, remote: &str) -> FlatpakInfo {
    let mut info = FlatpakInfo {
        app: FlatpakApp {
            id: id.to_string(),
            remote: remote.to_string(),
            ..FlatpakApp::default()
        },
        ..FlatpakInfo::default()
    };
    for (index, line) in stdout.lines().enumerate() {
        let line = line.trim();
        if index == 0 {
            if let Some((name, summary)) = line.split_once(" - ") {
                info.app.name = name.trim().to_string();
                info.app.summary = summary.trim().to_string();
            } else {
                info.app.name = line.to_string();
            }
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().to_string();
        match key.trim() {
            "Version" => info.app.version = value,
            "Branch" => info.app.branch = value,
            "License" => info.license = value,
            "Runtime" => info.runtime = value,
            "Download" => info.download_size = Some(value),
            "Installed" => info.installed_size = Some(value),
            "Description" => info.description = value,
            _ => {}
        }
    }
    if info.app.name.is_empty() {
        info.app.name = id.to_string();
    }
    info
}

fn error_from(out: &Captured) -> FlatpakError {
    let human: Vec<String> = out
        .stderr
        .lines()
        .map(|line| strip_ansi(line).trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    if let Some((message, causes)) = human.split_first() {
        return FlatpakError {
            message: message.clone(),
            causes: causes.iter().take(3).cloned().collect(),
        };
    }
    FlatpakError::new(match out.status.code() {
        Some(code) => format!("flatpak exited with code {code}"),
        None => "flatpak was terminated by a signal".to_string(),
    })
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            let mut peek = chars.clone();
            if peek.next() == Some('[') {
                chars = peek;
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
                continue;
            }
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_catalog_rows() {
        let apps = parse_apps(
            "Calculator\tPerform arithmetic calculations\torg.gnome.Calculator\t47.1\tstable\n\
             Text Editor\tEdit text files\torg.gnome.TextEditor\t47.1\tstable\n",
            "flathub",
        );
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].id, "org.gnome.Calculator");
        assert_eq!(apps[0].name, "Calculator");
        assert_eq!(apps[0].version, "47.1");
        assert_eq!(apps[0].remote, "flathub");
        assert!(!apps[0].installed);
    }

    #[test]
    fn search_keeps_only_configured_remote() {
        let apps = parse_search(
            "Calculator\tPerform arithmetic\torg.gnome.Calculator\t47.1\tstable\tflathub\n\
             Other\tElsewhere\torg.example.Other\t1.0\tstable\tother-remote\n",
            "flathub",
        );
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].id, "org.gnome.Calculator");
    }

    #[test]
    fn parses_installed_rows_with_size() {
        let apps = parse_installed(
            "Calculator\tPerform arithmetic\torg.gnome.Calculator\t47.1\tstable\tflathub\t12.3 MB\n",
        );
        assert_eq!(apps.len(), 1);
        assert!(apps[0].installed);
        assert_eq!(apps[0].installed_version.as_deref(), Some("47.1"));
        assert_eq!(apps[0].size.as_deref(), Some("12.3 MB"));
    }

    #[test]
    fn parses_remote_info() {
        let info = parse_info(
            "Calculator - Perform arithmetic calculations\n\n\
                  ID: org.gnome.Calculator\n\
             Version: 47.1\n\
              Branch: stable\n\
             License: GPL-3.0-or-later\n\
            Download: 1.2 MB\n\
           Installed: 12.3 MB\n\
             Runtime: org.gnome.Platform/x86_64/47\n",
            "org.gnome.Calculator",
            "flathub",
        );
        assert_eq!(info.app.name, "Calculator");
        assert_eq!(info.app.summary, "Perform arithmetic calculations");
        assert_eq!(info.app.version, "47.1");
        assert_eq!(info.license, "GPL-3.0-or-later");
        assert_eq!(info.download_size.as_deref(), Some("1.2 MB"));
        assert_eq!(info.installed_size.as_deref(), Some("12.3 MB"));
        assert_eq!(info.runtime, "org.gnome.Platform/x86_64/47");
    }

    #[test]
    fn run_args_are_system_scope_and_noninteractive() {
        assert_eq!(
            run_args(
                FlatpakAction::Install,
                "flathub",
                &["org.gnome.Calculator".to_string()]
            ),
            [
                "install",
                "--system",
                "-y",
                "flathub",
                "org.gnome.Calculator"
            ]
        );
        assert_eq!(
            run_args(
                FlatpakAction::Remove,
                "flathub",
                &["org.gnome.Calculator".to_string()]
            ),
            ["uninstall", "--system", "-y", "org.gnome.Calculator"]
        );
        assert_eq!(
            run_args(FlatpakAction::Update, "flathub", &[]),
            ["update", "--system", "-y"]
        );
    }

    #[test]
    fn run_command_goes_through_pkexec() {
        // Mutations must not run unprivileged: with no tty flatpak's
        // system helper cannot polkit-interact and refuses the deploy.
        let client = Client {
            bin: PathBuf::from("flatpak"),
            remote: "flathub".to_string(),
            use_pkexec: true,
        };
        let (program, args) = client.run_command(
            FlatpakAction::Install,
            &["org.gnome.Calculator".to_string()],
        );
        assert_eq!(program, PathBuf::from("pkexec"));
        assert_eq!(
            args,
            vec![
                "/usr/bin/flatpak",
                "install",
                "--system",
                "-y",
                "flathub",
                "org.gnome.Calculator"
            ]
        );

        let (program, args) = client.run_command(FlatpakAction::Update, &[]);
        assert_eq!(program, PathBuf::from("pkexec"));
        assert_eq!(args, vec!["/usr/bin/flatpak", "update", "--system", "-y"]);

        let (_, args) =
            client.run_command(FlatpakAction::Remove, &["org.gnome.Calculator".to_string()]);
        assert_eq!(
            args,
            vec![
                "/usr/bin/flatpak",
                "uninstall",
                "--system",
                "-y",
                "org.gnome.Calculator"
            ]
        );
    }

    #[test]
    fn run_command_without_pkexec_uses_bin_as_given() {
        // FASEELA_STORE_PKEXEC=0 (fake-flatpak dev flow): direct spawn.
        let client = Client {
            bin: PathBuf::from("/opt/store/tools/fake-flatpak"),
            remote: "flathub".to_string(),
            use_pkexec: false,
        };
        let (program, args) = client.run_command(
            FlatpakAction::Install,
            &["org.gnome.Calculator".to_string()],
        );
        assert_eq!(program, PathBuf::from("/opt/store/tools/fake-flatpak"));
        assert_eq!(
            args,
            vec![
                "install",
                "--system",
                "-y",
                "flathub",
                "org.gnome.Calculator"
            ]
        );

        // A custom bin path is also passed to pkexec as given.
        let client = Client {
            bin: PathBuf::from("/opt/store/tools/fake-flatpak"),
            remote: "flathub".to_string(),
            use_pkexec: true,
        };
        let (program, args) =
            client.run_command(FlatpakAction::Remove, &["org.gnome.Calculator".to_string()]);
        assert_eq!(program, PathBuf::from("pkexec"));
        assert_eq!(args[0], "/opt/store/tools/fake-flatpak");
        assert_eq!(args[1], "uninstall");
    }

    #[test]
    fn mark_installed_flags_known_ids() {
        let apps = mark_installed(
            parse_apps(
                "Calculator\tSum\torg.gnome.Calculator\t47.1\tstable\n",
                "flathub",
            ),
            &[("org.gnome.Calculator".to_string(), "47.0".to_string())],
        );
        assert!(apps[0].installed);
        assert_eq!(apps[0].installed_version.as_deref(), Some("47.0"));
    }
}
