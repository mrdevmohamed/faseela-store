//! Client for the nawa machine API (schema 1).
//!
//! Every read runs `nawa <verb> ... --json` and parses the single JSON
//! document nawa prints on stdout. Mutations ([`Client::run`]) go through
//! `pkexec` (unless disabled) with the verb as argv1 so polkit can match
//! `org.faseela.nawa.<verb>`, and stream stderr progress lines to a callback.
//!
//! Parsing is tolerant/additive: unknown fields are ignored and missing
//! fields default, per the schema-1 compatibility promise. Failures are
//! returned as [`NawaError`]: the machine API's `error.message` plus its
//! causes, already reduced to human text — the raw JSON error document
//! never reaches the UI. Localizing/prefixing them is the UI's job.

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};

use serde::Deserialize;

use crate::i18n::Lang;

/// A package group from `group list --available --json`.
///
/// `name`/`description` are the canonical (English) text; nawa also
/// emits optional localized pairs (`name_en`/`description_en`,
/// `name_ar`/`description_ar`) when the catalog carries them. Older
/// nawa/catalogs omit the pairs, hence `Option` + `#[serde(default)]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Group {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub name_en: Option<String>,
    #[serde(default)]
    pub description_en: Option<String>,
    #[serde(default)]
    pub name_ar: Option<String>,
    #[serde(default)]
    pub description_ar: Option<String>,
    #[serde(default)]
    pub installed: bool,
    /// Package names that are always part of the group.
    #[serde(default)]
    pub mandatory: Vec<String>,
    /// Package names installed by default (wire name `default`).
    #[serde(default)]
    pub r#default: Vec<String>,
    /// Package names the user may opt into.
    #[serde(default)]
    pub optional: Vec<String>,
}

impl Group {
    /// Group name in `lang`: English picks `name_en`, Arabic picks
    /// `name_ar`, each falling back to the canonical `name` (and, only
    /// if that is empty too, to the other language's name rather than
    /// rendering a blank title). Empty/whitespace localized values
    /// count as absent.
    pub fn display_name(&self, lang: Lang) -> &str {
        pick_localized(
            lang,
            self.name_en.as_deref(),
            self.name_ar.as_deref(),
            &self.name,
        )
    }

    /// Group description in `lang`; same fallback chain as
    /// [`Group::display_name`].
    pub fn display_description(&self, lang: Lang) -> &str {
        pick_localized(
            lang,
            self.description_en.as_deref(),
            self.description_ar.as_deref(),
            &self.description,
        )
    }
}

/// Preferred-language text, else the canonical text, else the other
/// language's text, else empty.
fn pick_localized<'a>(
    lang: Lang,
    english: Option<&'a str>,
    arabic: Option<&'a str>,
    canonical: &'a str,
) -> &'a str {
    let (preferred, other) = match lang {
        Lang::English => (english, arabic),
        Lang::Arabic => (arabic, english),
    };
    [preferred, Some(canonical), other]
        .into_iter()
        .flatten()
        .find(|text| !text.trim().is_empty())
        .unwrap_or("")
}

/// One hit from `search TERM --json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SearchResult {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub rel: u32,
    #[serde(default)]
    pub arch: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub license: Vec<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub installed: bool,
    /// `"version-rel"` of the installed copy, if installed.
    #[serde(default)]
    pub installed_version: Option<String>,
}

/// Flattened `info NAME --json`: the nested `package`, its `depends`, and
/// its `installed_detail` merged into one struct.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageInfo {
    pub name: String,
    pub version: String,
    pub rel: u32,
    pub arch: String,
    pub summary: String,
    pub license: Vec<String>,
    pub category: Option<String>,
    pub installed: bool,
    /// `"version-rel"` of the installed copy, if installed.
    pub installed_version: Option<String>,
    pub depends_run: Vec<String>,
    pub depends_build: Vec<String>,
    /// Installed size in bytes, if installed and known.
    pub installed_size: Option<u64>,
    /// Install reason (`explicit`/`dependency`/`group`), if installed.
    pub reason: Option<String>,
}

/// One installed package from `query --json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct InstalledPackage {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub rel: u32,
    #[serde(default)]
    pub arch: String,
    /// `explicit`, `dependency`, or `group`.
    #[serde(default)]
    pub reason: String,
    /// Installed size in bytes, if known.
    #[serde(default)]
    pub size: Option<u64>,
}

/// One available update from `outdated --from repo --json`, flattened.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Update {
    pub name: String,
    pub installed_version: String,
    pub installed_rel: u32,
    pub available_version: String,
    pub available_rel: u32,
}

/// One row of a normalized [`Plan`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanPackage {
    pub name: String,
    /// `"version-rel"` (empty only for upgrade removals, which carry no
    /// version in the wire document).
    pub version: String,
    /// `install`, `upgrade`, or `remove`.
    pub action: String,
    /// Download size in bytes, if known.
    pub download_size: Option<u64>,
    /// Installed size in bytes, if known.
    pub installed_size: Option<u64>,
    /// Free-form note from nawa (e.g. `explicit`, `dependency`,
    /// `explicitly replaced by X before its installation`); may be empty.
    pub reason: String,
}

/// A dry-run plan, normalized across the install (`plan`), `upgrade`, and
/// `remove` wire documents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub packages: Vec<PlanPackage>,
    /// Total download size in bytes (sum of known sizes).
    pub download_total: u64,
    /// Total installed size in bytes (sum of known sizes).
    pub installed_total: u64,
    /// True when nawa refuses to apply this plan as-is (blocked upgrade,
    /// or a removal still required by packages outside the set).
    pub blocked: bool,
    /// Assessment/warning lines explaining the plan, notably when blocked.
    pub notes: Vec<String>,
}

/// A mutating operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Install,
    Remove,
    Upgrade,
}

impl Action {
    fn verb(self) -> &'static str {
        match self {
            Action::Install => "install",
            Action::Remove => "remove",
            Action::Upgrade => "upgrade",
        }
    }
}

/// One progress event streamed from a mutation's stderr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// A `[current/total] ...` line; `label` is the text after the bracket,
    /// e.g. `fetching curl-8.10-1 from the repository`.
    Step {
        current: usize,
        total: usize,
        label: String,
    },
    /// Any other stderr line, verbatim (trimmed, ANSI escapes stripped),
    /// e.g. `nawa: ok: done — 2 packages installed in 12s`.
    Line(String),
}

/// nawa machine-API client.
#[derive(Debug, Clone)]
pub struct Client {
    bin: PathBuf,
    use_pkexec: bool,
}

struct Captured {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

impl Client {
    /// Build from the environment: binary from `FASEELA_STORE_NAWA_BIN`
    /// (default `nawa`), pkexec enabled unless `FASEELA_STORE_PKEXEC=0`.
    pub fn from_env() -> Self {
        let bin = std::env::var_os("FASEELA_STORE_NAWA_BIN")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("nawa"));
        let use_pkexec = std::env::var_os("FASEELA_STORE_PKEXEC")
            .map(|value| value != "0")
            .unwrap_or(true);
        Client { bin, use_pkexec }
    }

    /// Available groups: `group list --available --json`.
    pub fn groups(&self) -> Result<Vec<Group>, NawaError> {
        let out = self.capture(&["group", "list", "--available", "--json"])?;
        if out.status.success() {
            parse_groups(&out.stdout)
        } else {
            Err(parse_error(
                &out.stderr,
                Some(&out.stdout),
                out.status.code(),
            ))
        }
    }

    /// Search recipes: `search TERM --json`. No matches is `Ok(vec![])`,
    /// even though nawa exits 1 for an empty result set.
    pub fn search(&self, term: &str) -> Result<Vec<SearchResult>, NawaError> {
        let out = self.capture(&["search", term, "--json"])?;
        if out.status.success() {
            return parse_search(&out.stdout);
        }
        if let Ok(results) = parse_search(&out.stdout)
            && results.is_empty()
        {
            return Ok(results);
        }
        Err(parse_error(
            &out.stderr,
            Some(&out.stdout),
            out.status.code(),
        ))
    }

    /// Package details: `info NAME --json`.
    pub fn info(&self, name: &str) -> Result<PackageInfo, NawaError> {
        let out = self.capture(&["info", name, "--json"])?;
        if out.status.success() {
            parse_info(&out.stdout)
        } else {
            Err(parse_error(
                &out.stderr,
                Some(&out.stdout),
                out.status.code(),
            ))
        }
    }

    /// All installed packages: `query --json`.
    pub fn installed(&self) -> Result<Vec<InstalledPackage>, NawaError> {
        let out = self.capture(&["query", "--json"])?;
        if out.status.success() {
            parse_installed(&out.stdout)
        } else {
            Err(parse_error(
                &out.stderr,
                Some(&out.stdout),
                out.status.code(),
            ))
        }
    }

    /// Available updates from the repository: `outdated --from repo --json`.
    pub fn outdated(&self) -> Result<Vec<Update>, NawaError> {
        let out = self.capture(&["outdated", "--from", "repo", "--json"])?;
        if out.status.success() {
            parse_outdated(&out.stdout)
        } else {
            Err(parse_error(
                &out.stderr,
                Some(&out.stdout),
                out.status.code(),
            ))
        }
    }

    /// Dry-run `action` for `names` and return the normalized plan.
    /// Installs plan `--from-repo`; an empty `names` for
    /// [`Action::Upgrade`] means "upgrade everything". A blocked plan
    /// (document on stdout, exit 1) is returned as `Ok` with
    /// `blocked == true` and explanatory `notes`, not as an error.
    pub fn plan(&self, action: Action, names: &[String]) -> Result<Plan, NawaError> {
        check_names(action, names)?;
        let args = plan_args(action, names);
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.capture(&arg_refs)?;
        if out.status.success() {
            return parse_plan(action, &out.stdout);
        }
        // nawa prints the plan document before refusing a blocked plan.
        if let Ok(plan) = parse_plan(action, &out.stdout)
            && (plan.blocked || !plan.notes.is_empty())
        {
            return Ok(plan);
        }
        Err(parse_error(
            &out.stderr,
            Some(&out.stdout),
            out.status.code(),
        ))
    }

    /// Apply `action` to `names` (empty = everything, for
    /// [`Action::Upgrade`] only), streaming stderr progress to
    /// `on_progress`. Runs through pkexec when enabled, with the verb as
    /// argv1: `pkexec /usr/bin/nawa install --from-repo --yes --json ...`.
    pub fn run(
        &self,
        action: Action,
        names: &[String],
        on_progress: &mut dyn FnMut(Progress),
    ) -> Result<(), NawaError> {
        check_names(action, names)?;
        let (program, args) = self.run_command(action, names);
        let mut child = Command::new(&program)
            .args(&args)
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| NawaError::new(format!("failed to run {}: {err}", program.display())))?;

        // Drain stdout (the plan document) on a thread so a full pipe can
        // never block the child while we stream stderr.
        let stdout_pipe = child.stdout.take();
        let stdout_thread = std::thread::spawn(move || {
            let mut buf = String::new();
            if let Some(mut pipe) = stdout_pipe {
                let _ = pipe.read_to_string(&mut buf);
            }
            buf
        });

        let mut stderr_lines: Vec<String> = Vec::new();
        // Brace depth while inside a JSON document printed on stderr, so a
        // pretty-printed error document is suppressed line by line too.
        // (Braces inside strings are counted as well; the error document
        // is the last thing nawa prints, so over-suppressing trailing
        // progress is not a concern.)
        let mut json_depth = 0usize;
        if let Some(stderr_pipe) = child.stderr.take() {
            for line in BufReader::new(stderr_pipe).lines() {
                let line = match line {
                    Ok(line) => line,
                    Err(_) => break,
                };
                // The machine-readable error document is reported through
                // the returned Err, not as a progress line: raw JSON must
                // never reach the progress log.
                let in_json = json_depth > 0;
                if in_json || line.trim_start().starts_with('{') {
                    json_depth = json_depth
                        .saturating_add(line.matches('{').count())
                        .saturating_sub(line.matches('}').count());
                }
                if !line.trim().is_empty() && !in_json && !is_json_doc_line(&line) {
                    on_progress(parse_progress_line(&line));
                }
                stderr_lines.push(line);
            }
        }

        let status = child.wait().map_err(|err| {
            NawaError::new(format!("failed to wait for {}: {err}", program.display()))
        })?;
        let stdout = stdout_thread.join().unwrap_or_default();

        if status.success() {
            return Ok(());
        }
        let stderr = stderr_lines.join("\n");
        // pkexec: 126 = authorization dismissed/denied, 127 = not authorized
        // (or the program could not be executed). It usually explains itself
        // on stderr; only fill in when it said nothing.
        if self.use_pkexec && stderr.trim().is_empty() && matches!(status.code(), Some(126 | 127)) {
            return Err(NawaError::new(format!(
                "authorization was dismissed or denied (pkexec exited with code {})",
                status.code().unwrap_or_default()
            )));
        }
        Err(parse_error(&stderr, Some(&stdout), status.code()))
    }

    /// Run the binary directly (reads and dry-runs are unprivileged),
    /// capturing stdout and stderr.
    fn capture(&self, args: &[&str]) -> Result<Captured, NawaError> {
        let output = Command::new(&self.bin)
            .args(args)
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .output()
            .map_err(|err| {
                NawaError::new(format!("failed to run {}: {err}", self.bin.display()))
            })?;
        Ok(Captured {
            status: output.status,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// Program + argv for a mutation. Under pkexec the verb must be argv1
    /// (polkit matches `exec.argv1`), so no global flags precede it.
    fn run_command(&self, action: Action, names: &[String]) -> (PathBuf, Vec<String>) {
        let mut args: Vec<String> = vec![action.verb().to_string()];
        if action == Action::Install {
            args.push("--from-repo".to_string());
        }
        args.push("--yes".to_string());
        args.push("--json".to_string());
        args.extend(names.iter().cloned());

        if self.use_pkexec {
            let mut full = vec![self.pkexec_bin().to_string_lossy().into_owned()];
            full.extend(args);
            (PathBuf::from("pkexec"), full)
        } else {
            (self.bin.clone(), args)
        }
    }

    /// Binary path as pkexec should see it. Polkit matches
    /// `exec.path=/usr/bin/nawa`, so a bare `nawa` becomes `/usr/bin/nawa`;
    /// any other path is passed as given.
    fn pkexec_bin(&self) -> PathBuf {
        if self.bin == *"nawa" {
            PathBuf::from("/usr/bin/nawa")
        } else {
            self.bin.clone()
        }
    }
}

fn check_names(action: Action, names: &[String]) -> Result<(), NawaError> {
    if action != Action::Upgrade && names.is_empty() {
        return Err(NawaError::new("no packages specified"));
    }
    Ok(())
}

fn plan_args(action: Action, names: &[String]) -> Vec<String> {
    let mut args: Vec<String> = vec![action.verb().to_string()];
    if action == Action::Install {
        args.push("--from-repo".to_string());
    }
    args.push("--dry-run".to_string());
    args.push("--json".to_string());
    args.extend(names.iter().cloned());
    args
}

// ---------------------------------------------------------------------------
// Wire documents (schema 1) and their parsers.
// ---------------------------------------------------------------------------

fn parse_doc<T>(stdout: &str, what: &str) -> Result<T, NawaError>
where
    T: for<'de> Deserialize<'de>,
{
    // An error document where a result document was expected (on stdout
    // instead of stderr) is still an error, never an empty result.
    if let Some(error) = error_from_doc(stdout) {
        return Err(error);
    }
    serde_json::from_str(stdout.trim())
        .map_err(|err| NawaError::new(format!("could not parse nawa {what} response: {err}")))
}

#[derive(Deserialize)]
struct GroupsDoc {
    #[serde(default)]
    groups: Vec<Group>,
}

pub(crate) fn parse_groups(stdout: &str) -> Result<Vec<Group>, NawaError> {
    Ok(parse_doc::<GroupsDoc>(stdout, "group list")?.groups)
}

#[derive(Deserialize)]
struct SearchDoc {
    #[serde(default)]
    results: Vec<SearchResult>,
}

pub(crate) fn parse_search(stdout: &str) -> Result<Vec<SearchResult>, NawaError> {
    Ok(parse_doc::<SearchDoc>(stdout, "search")?.results)
}

#[derive(Deserialize)]
struct InfoDoc {
    package: InfoPackage,
}

#[derive(Deserialize)]
struct InfoPackage {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    rel: u32,
    #[serde(default)]
    arch: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    license: Vec<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    installed: bool,
    #[serde(default)]
    installed_version: Option<String>,
    #[serde(default)]
    depends: Depends,
    #[serde(default)]
    installed_detail: Option<InstalledDetail>,
}

#[derive(Default, Deserialize)]
struct Depends {
    #[serde(default)]
    build: Vec<String>,
    #[serde(default)]
    run: Vec<String>,
}

#[derive(Deserialize)]
struct InstalledDetail {
    #[serde(default)]
    reason: String,
    #[serde(default)]
    size: Option<u64>,
}

pub(crate) fn parse_info(stdout: &str) -> Result<PackageInfo, NawaError> {
    let package = parse_doc::<InfoDoc>(stdout, "info")?.package;
    let (installed_size, reason) = match package.installed_detail {
        Some(detail) => (
            detail.size,
            if detail.reason.is_empty() {
                None
            } else {
                Some(detail.reason)
            },
        ),
        None => (None, None),
    };
    Ok(PackageInfo {
        name: package.name,
        version: package.version,
        rel: package.rel,
        arch: package.arch,
        summary: package.summary,
        license: package.license,
        category: package.category,
        installed: package.installed,
        installed_version: package.installed_version,
        depends_run: package.depends.run,
        depends_build: package.depends.build,
        installed_size,
        reason,
    })
}

#[derive(Deserialize)]
struct QueryDoc {
    #[serde(default)]
    packages: Vec<InstalledPackage>,
}

pub(crate) fn parse_installed(stdout: &str) -> Result<Vec<InstalledPackage>, NawaError> {
    Ok(parse_doc::<QueryDoc>(stdout, "query")?.packages)
}

#[derive(Deserialize)]
struct OutdatedDoc {
    #[serde(default)]
    updates: Vec<OutdatedRow>,
}

#[derive(Deserialize)]
struct OutdatedRow {
    #[serde(default)]
    name: String,
    #[serde(default)]
    installed: VersionRel,
    #[serde(default)]
    available: VersionRel,
}

#[derive(Default, Deserialize)]
struct VersionRel {
    #[serde(default)]
    version: String,
    #[serde(default)]
    rel: u32,
}

pub(crate) fn parse_outdated(stdout: &str) -> Result<Vec<Update>, NawaError> {
    let doc = parse_doc::<OutdatedDoc>(stdout, "outdated")?;
    Ok(doc
        .updates
        .into_iter()
        .map(|row| Update {
            name: row.name,
            installed_version: row.installed.version,
            installed_rel: row.installed.rel,
            available_version: row.available.version,
            available_rel: row.available.rel,
        })
        .collect())
}

// --- Plans -----------------------------------------------------------------

#[derive(Deserialize)]
struct CommandDoc {
    #[serde(default)]
    command: String,
}

/// Parse a plan document, dispatching on its `command` field and falling
/// back to the requested action's shape.
pub(crate) fn parse_plan(action: Action, stdout: &str) -> Result<Plan, NawaError> {
    let command = parse_doc::<CommandDoc>(stdout, "plan")
        .map(|doc| doc.command)
        .unwrap_or_default();
    match command.as_str() {
        "plan" => parse_install_plan(stdout),
        "upgrade" => parse_upgrade_plan(stdout),
        "remove" => parse_remove_plan(stdout),
        _ => match action {
            Action::Install => parse_install_plan(stdout),
            Action::Upgrade => parse_upgrade_plan(stdout),
            Action::Remove => parse_remove_plan(stdout),
        },
    }
}

fn version_rel(version: &str, rel: Option<u32>) -> String {
    match rel {
        Some(rel) if !version.is_empty() => format!("{version}-{rel}"),
        _ => version.to_string(),
    }
}

#[derive(Deserialize)]
struct InstallPlanDoc {
    #[serde(default)]
    packages: Vec<InstallPlanRow>,
    #[serde(default)]
    totals: Option<PlanTotals>,
}

#[derive(Deserialize)]
struct InstallPlanRow {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    rel: Option<u32>,
    /// `repo`, `build`, or `remove` (explicitly replaced package).
    #[serde(default)]
    source: String,
    #[serde(default)]
    download_size: Option<u64>,
    #[serde(default)]
    installed_size: Option<u64>,
    #[serde(default)]
    reason: String,
}

#[derive(Deserialize)]
struct PlanTotals {
    #[serde(default)]
    download_size: u64,
    #[serde(default)]
    installed_size: u64,
}

pub(crate) fn parse_install_plan(stdout: &str) -> Result<Plan, NawaError> {
    let doc = parse_doc::<InstallPlanDoc>(stdout, "plan")?;
    let packages: Vec<PlanPackage> = doc
        .packages
        .into_iter()
        .map(|row| PlanPackage {
            name: row.name,
            version: version_rel(&row.version, row.rel),
            action: if row.source == "remove" {
                "remove".to_string()
            } else {
                "install".to_string()
            },
            download_size: row.download_size,
            installed_size: row.installed_size,
            reason: human_text(row.reason),
        })
        .collect();
    let (download_total, installed_total) = match doc.totals {
        Some(totals) => (totals.download_size, totals.installed_size),
        None => sum_sizes(&packages),
    };
    Ok(Plan {
        packages,
        download_total,
        installed_total,
        blocked: false,
        notes: Vec::new(),
    })
}

#[derive(Deserialize)]
struct UpgradePlanDoc {
    #[serde(default)]
    packages: Vec<UpgradePlanRow>,
    #[serde(default)]
    removals: Vec<String>,
    #[serde(default)]
    blocked: bool,
    #[serde(default)]
    notes: Vec<String>,
}

#[derive(Deserialize)]
struct UpgradePlanRow {
    #[serde(default)]
    name: String,
    /// `upgrade` or `install` (a newly required dependency).
    #[serde(default)]
    action: String,
    #[serde(default)]
    available: UpgradeAvailable,
}

#[derive(Default, Deserialize)]
struct UpgradeAvailable {
    #[serde(default)]
    version: String,
    #[serde(default)]
    rel: u32,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    installed_size: Option<u64>,
}

pub(crate) fn parse_upgrade_plan(stdout: &str) -> Result<Plan, NawaError> {
    let doc = parse_doc::<UpgradePlanDoc>(stdout, "upgrade")?;
    let mut packages: Vec<PlanPackage> = doc
        .packages
        .into_iter()
        .map(|row| PlanPackage {
            name: row.name,
            version: version_rel(&row.available.version, Some(row.available.rel)),
            reason: match row.action.as_str() {
                "upgrade" => "update".to_string(),
                "install" => "dependency".to_string(),
                _ => String::new(),
            },
            action: row.action,
            download_size: row.available.size,
            installed_size: row.available.installed_size,
        })
        .collect();
    for name in doc.removals {
        packages.push(PlanPackage {
            name,
            version: String::new(),
            action: "remove".to_string(),
            download_size: None,
            installed_size: None,
            reason: "removed by upgrade".to_string(),
        });
    }
    // The upgrade document has no totals; sum the known sizes.
    let (download_total, installed_total) = sum_sizes(&packages);
    Ok(Plan {
        packages,
        download_total,
        installed_total,
        blocked: doc.blocked,
        notes: doc.notes.into_iter().map(human_text).collect(),
    })
}

#[derive(Deserialize)]
struct RemovePlanDoc {
    #[serde(default)]
    packages: Vec<RemovePlanRow>,
}

#[derive(Deserialize)]
struct RemovePlanRow {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    rel: u32,
    #[serde(default)]
    size: Option<u64>,
    /// Installed packages outside the removal set still requiring this one.
    #[serde(default)]
    dependents: Vec<String>,
}

pub(crate) fn parse_remove_plan(stdout: &str) -> Result<Plan, NawaError> {
    let doc = parse_doc::<RemovePlanDoc>(stdout, "remove")?;
    let mut notes: Vec<String> = Vec::new();
    let packages: Vec<PlanPackage> = doc
        .packages
        .into_iter()
        .map(|row| {
            let reason = if row.dependents.is_empty() {
                String::new()
            } else {
                let note = format!(
                    "{} is still required by {}",
                    row.name,
                    row.dependents.join(", ")
                );
                notes.push(note.clone());
                note
            };
            PlanPackage {
                name: row.name,
                version: version_rel(&row.version, Some(row.rel)),
                action: "remove".to_string(),
                download_size: None,
                installed_size: row.size,
                reason,
            }
        })
        .collect();
    // A real removal would refuse while dependents outside the set remain,
    // so surface that as a blocked plan with the warnings as notes.
    let blocked = !notes.is_empty();
    let (_, installed_total) = sum_sizes(&packages);
    Ok(Plan {
        packages,
        download_total: 0,
        installed_total,
        blocked,
        notes,
    })
}

fn sum_sizes(packages: &[PlanPackage]) -> (u64, u64) {
    packages
        .iter()
        .fold((0u64, 0u64), |(download, installed), row| {
            (
                download.saturating_add(row.download_size.unwrap_or(0)),
                installed.saturating_add(row.installed_size.unwrap_or(0)),
            )
        })
}

// --- Errors and progress ----------------------------------------------------

/// A failure from nawa, already reduced to human text: the outermost
/// `error.message` from the machine API's error document, with its
/// `causes` chain kept apart so the UI can show them as secondary detail.
/// The raw JSON document itself is never carried here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NawaError {
    message: String,
    causes: Vec<String>,
}

impl NawaError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        NawaError {
            message: message.into(),
            causes: Vec::new(),
        }
    }

    /// The outermost failure context, e.g. `install curl`.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The chain under the message, outermost first, e.g. `["disk full"]`.
    pub fn causes(&self) -> &[String] {
        &self.causes
    }
}

impl std::fmt::Display for NawaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)?;
        for cause in &self.causes {
            write!(f, ": {cause}")?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct ErrorDoc {
    #[serde(default)]
    error: Option<ErrorBody>,
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    message: String,
    #[serde(default)]
    causes: Vec<String>,
}

/// Parse one candidate error document. Key order and spacing are
/// irrelevant — real nawa serializes through `serde_json::Value`, whose
/// map sorts keys, so the document on the wire is
/// `{"error":{"causes":[...],"message":"..."},"schema":1}`, NOT the
/// schema-first shape in the docs example. Anything that is not an error
/// document (a result document, human text) yields `None`.
fn parse_error_doc(text: &str) -> Option<NawaError> {
    let body = serde_json::from_str::<ErrorDoc>(text).ok()?.error?;
    let mut causes: Vec<String> = body
        .causes
        .into_iter()
        .filter(|cause| !cause.trim().is_empty())
        .collect();
    let message = if body.message.trim().is_empty() {
        if causes.is_empty() {
            return None;
        }
        causes.remove(0)
    } else {
        body.message
    };
    Some(NawaError { message, causes })
}

/// Find an error document anywhere in `text`: the whole text, a single
/// line (human progress lines may precede it, a prefix may precede the
/// brace), or a pretty-printed multi-line document.
fn error_from_doc(text: &str) -> Option<NawaError> {
    if let Some(error) = parse_error_doc(text.trim()) {
        return Some(error);
    }
    let lines: Vec<&str> = text.lines().collect();
    for (index, line) in lines.iter().enumerate().rev() {
        let Some(start) = line.find('{') else {
            continue;
        };
        if let Some(error) = parse_error_doc(line[start..].trim()) {
            return Some(error);
        }
        if line.trim_start().starts_with('{') {
            for end in (index + 1..=lines.len()).rev() {
                let candidate = lines[index..end].join("\n");
                if let Some(error) = parse_error_doc(candidate.trim()) {
                    return Some(error);
                }
            }
        }
    }
    None
}

/// Reduce a free-text field from a result document (plan notes, package
/// reasons) to human text: if it somehow carries an error document, show
/// that document's message instead of the raw JSON.
fn human_text(text: String) -> String {
    match error_from_doc(&text) {
        Some(error) => error.message,
        None => text,
    }
}

/// Whether a stderr line is (the start of) a JSON document rather than a
/// human progress line. Progress lines never start with a brace.
fn is_json_doc_line(line: &str) -> bool {
    line.trim_start().starts_with('{')
}

/// Whether a line is a JSON fragment that must not be shown as human
/// error text (an unparseable or empty error document, its continuation
/// lines, ...).
fn is_json_fragment(line: &str) -> bool {
    let line = line.trim();
    line.starts_with(['{', '}', '[', ']', '"'])
        || line.contains("\"error\"")
        || line.contains("\"schema\"")
        || line.contains("\"causes\"")
}

/// Extract the failure from a nawa invocation: the error document on
/// stderr (per the machine API), defensively also one on stdout, else
/// the human stderr text with progress lines and JSON fragments removed
/// (first line as the message, the next few as causes — never a raw
/// stderr dump), else a generic exit-status message.
pub(crate) fn parse_error(stderr: &str, stdout: Option<&str>, exit_code: Option<i32>) -> NawaError {
    if let Some(error) = error_from_doc(stderr) {
        return error;
    }
    if let Some(error) = stdout.and_then(error_from_doc) {
        return error;
    }
    let human: Vec<String> = stderr
        .lines()
        .map(|line| strip_ansi(line).trim().to_string())
        .filter(|line| {
            !line.is_empty()
                && !is_json_fragment(line)
                && !matches!(parse_progress_line(line), Progress::Step { .. })
                && !line.starts_with("nawa: ok:")
        })
        .collect();
    if let Some((message, causes)) = human.split_first() {
        return NawaError {
            message: message.clone(),
            causes: causes.iter().take(3).cloned().collect(),
        };
    }
    NawaError::new(match exit_code {
        Some(code) => format!("nawa exited with code {code}"),
        None => "nawa was terminated by a signal".to_string(),
    })
}

/// Parse one stderr line into a [`Progress`] event. Lines look like
/// `nawa: [3/7] installing curl-8.10-1 … ok (12s)`; anything else is a
/// plain [`Progress::Line`].
pub(crate) fn parse_progress_line(line: &str) -> Progress {
    let cleaned = strip_ansi(line);
    let text = cleaned.trim();
    let body = text
        .strip_prefix("nawa:")
        .map(str::trim_start)
        .unwrap_or(text);
    if let Some(rest) = body.strip_prefix('[')
        && let Some((counts, label)) = rest.split_once(']')
        && let Some((current, total)) = counts.split_once('/')
        && let (Ok(current), Ok(total)) = (
            current.trim().parse::<usize>(),
            total.trim().parse::<usize>(),
        )
    {
        return Progress::Step {
            current,
            total,
            label: label.trim().to_string(),
        };
    }
    Progress::Line(text.to_string())
}

/// Strip ANSI CSI escape sequences (colors) — `NO_COLOR=1` is set for the
/// child, but be tolerant of a binary that colors anyway.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            // CSI sequence: ESC [ params... final byte in @..=~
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

    // Fixtures are the schema-1 examples from the machine API reference.

    #[test]
    fn parses_search() {
        let results = parse_search(
            r##"{"schema":1,"command":"search","term":"zip","results":[{"name":"zip","version":"3.0","rel":2,"arch":"x86_64","summary":"Info-ZIP compression utility","license":["Info-ZIP"],"category":"tools","installed":true,"installed_version":"3.0-2"},{"name":"unzip","version":"6.0","rel":1,"arch":"x86_64","summary":"list, test and extract compressed files","license":["Info-ZIP"],"category":null,"installed":false,"installed_version":null}]}"##,
        )
        .unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].name, "zip");
        assert_eq!(results[0].rel, 2);
        assert_eq!(results[0].category.as_deref(), Some("tools"));
        assert!(results[0].installed);
        assert_eq!(results[0].installed_version.as_deref(), Some("3.0-2"));
        assert_eq!(results[1].category, None);
        assert!(!results[1].installed);
        assert_eq!(results[1].installed_version, None);
    }

    #[test]
    fn parses_empty_search() {
        let results =
            parse_search(r##"{"schema":1,"command":"search","term":"nope","results":[]}"##)
                .unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn parses_info_flattened() {
        let info = parse_info(
            r##"{"schema":1,"command":"info","package":{"name":"curl","version":"8.10","rel":1,"arch":"x86_64","summary":"command line tool for transferring data","license":["MIT"],"category":"net","installed":true,"installed_version":"8.9-1","recipe_path":"/usr/share/nawa/recipes/net/curl/recipe.toml","source":"https://curl.se/download/curl-8.10.tar.xz","source_sha256_pinned":true,"depends":{"build":["pkgconf"],"run":["glibc","openssl"],"check":[]},"sandbox":{"network":false,"sysfs":false},"installed_detail":{"version":"8.9","rel":1,"arch":"x86_64","reason":"explicit","install_date":1700000000,"size":4096,"files":12,"run_deps":["glibc"]}}}"##,
        )
        .unwrap();
        assert_eq!(info.name, "curl");
        assert_eq!(info.version, "8.10");
        assert_eq!(info.depends_run, vec!["glibc", "openssl"]);
        assert_eq!(info.depends_build, vec!["pkgconf"]);
        assert_eq!(info.installed_size, Some(4096));
        assert_eq!(info.reason.as_deref(), Some("explicit"));
    }

    #[test]
    fn parses_info_not_installed() {
        let info = parse_info(
            r##"{"schema":1,"command":"info","package":{"name":"curl","version":"8.10","rel":1,"arch":"x86_64","summary":"s","license":[],"category":null,"installed":false,"installed_version":null,"depends":{"build":[],"run":[],"check":[]},"installed_detail":null}}"##,
        )
        .unwrap();
        assert!(!info.installed);
        assert_eq!(info.installed_size, None);
        assert_eq!(info.reason, None);
    }

    #[test]
    fn parses_query() {
        let packages = parse_installed(
            r##"{"schema":1,"command":"query","packages":[{"name":"curl","version":"8.9","rel":1,"arch":"x86_64","reason":"explicit","install_date":1700000000,"size":4096,"run_deps":["glibc"]}]}"##,
        )
        .unwrap();
        assert_eq!(packages.len(), 1);
        assert_eq!(packages[0].name, "curl");
        assert_eq!(packages[0].reason, "explicit");
        assert_eq!(packages[0].size, Some(4096));
    }

    #[test]
    fn parses_outdated_flattened() {
        let updates = parse_outdated(
            r##"{"schema":1,"command":"outdated","source":"repo","updates":[{"name":"curl","installed":{"version":"8.9","rel":1},"available":{"version":"8.10","rel":1}}]}"##,
        )
        .unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].name, "curl");
        assert_eq!(updates[0].installed_version, "8.9");
        assert_eq!(updates[0].installed_rel, 1);
        assert_eq!(updates[0].available_version, "8.10");
        assert_eq!(updates[0].available_rel, 1);
    }

    #[test]
    fn parses_groups_available() {
        let groups = parse_groups(
            r##"{"schema":1,"command":"group list","groups":[{"id":"dev","name":"Development","description":"compilers and tools","installed":false,"mandatory":["gcc"],"default":["make"],"optional":["gdb"]}]}"##,
        )
        .unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].id, "dev");
        assert_eq!(groups[0].name, "Development");
        assert!(!groups[0].installed);
        assert_eq!(groups[0].mandatory, vec!["gcc"]);
        assert_eq!(groups[0].r#default, vec!["make"]);
        assert_eq!(groups[0].optional, vec!["gdb"]);
        // Older nawa omits the localized pairs: they default to None
        // and both languages fall back to the canonical text.
        assert_eq!(groups[0].name_en, None);
        assert_eq!(groups[0].name_ar, None);
        assert_eq!(groups[0].display_name(Lang::English), "Development");
        assert_eq!(groups[0].display_name(Lang::Arabic), "Development");
        assert_eq!(
            groups[0].display_description(Lang::Arabic),
            "compilers and tools"
        );
    }

    #[test]
    fn group_display_picks_the_ui_language() {
        let groups = parse_groups(
            r##"{"schema":1,"command":"group list","groups":[{"id":"internet","name":"Internet","description":"Browsers and communication apps","name_en":"Internet","description_en":"Browsers and communication apps","name_ar":"الإنترنت","description_ar":"متصفحات وتطبيقات تواصل","installed":true,"mandatory":["firefox"],"default":[],"optional":[]}]}"##,
        )
        .unwrap();
        let group = &groups[0];
        assert_eq!(group.name_ar.as_deref(), Some("الإنترنت"));
        assert_eq!(group.display_name(Lang::English), "Internet");
        assert_eq!(group.display_name(Lang::Arabic), "الإنترنت");
        assert_eq!(
            group.display_description(Lang::English),
            "Browsers and communication apps"
        );
        assert_eq!(
            group.display_description(Lang::Arabic),
            "متصفحات وتطبيقات تواصل"
        );
    }

    #[test]
    fn group_display_falls_back_to_canonical_then_other_language() {
        // Only Arabic localized text (canonical is English): English
        // falls back to the canonical name, Arabic uses name_ar.
        let group = Group {
            name: "Multimedia".to_string(),
            description: "Audio and video".to_string(),
            name_ar: Some("الوسائط".to_string()),
            ..Group::default()
        };
        assert_eq!(group.display_name(Lang::English), "Multimedia");
        assert_eq!(group.display_name(Lang::Arabic), "الوسائط");
        assert_eq!(group.display_description(Lang::Arabic), "Audio and video");

        // Only English localized text (canonical is Arabic, the old
        // catalog shape): Arabic falls back to the canonical name.
        let group = Group {
            name: "الإنترنت".to_string(),
            name_en: Some("Internet".to_string()),
            ..Group::default()
        };
        assert_eq!(group.display_name(Lang::English), "Internet");
        assert_eq!(group.display_name(Lang::Arabic), "الإنترنت");

        // Empty/whitespace localized values count as absent.
        let group = Group {
            name: "Games".to_string(),
            name_en: Some("  ".to_string()),
            name_ar: Some(String::new()),
            ..Group::default()
        };
        assert_eq!(group.display_name(Lang::English), "Games");
        assert_eq!(group.display_name(Lang::Arabic), "Games");

        // No canonical text either: the other language beats a blank.
        let group = Group {
            name_ar: Some("الألعاب".to_string()),
            ..Group::default()
        };
        assert_eq!(group.display_name(Lang::English), "الألعاب");
        assert_eq!(Group::default().display_name(Lang::English), "");
        assert_eq!(Group::default().display_description(Lang::Arabic), "");
    }

    #[test]
    fn parses_install_plan() {
        let plan = parse_install_plan(
            r##"{"schema":1,"command":"plan","dry_run":true,"repository":"https://example.org/stable","packages":[{"name":"libfoo","version":"1.0","rel":1,"source":"repo","download_size":1000,"installed_size":4000,"sha256":"aaa","reason":"dependency"},{"name":"app","version":"2.0","rel":1,"source":"repo","download_size":123456,"installed_size":654321,"sha256":"bbb","reason":"explicit"}],"totals":{"download_size":124456,"installed_size":658321,"unknown_installed_size":0}}"##,
        )
        .unwrap();
        assert!(!plan.blocked);
        assert!(plan.notes.is_empty());
        assert_eq!(plan.download_total, 124456);
        assert_eq!(plan.installed_total, 658321);
        assert_eq!(plan.packages.len(), 2);
        assert_eq!(plan.packages[0].action, "install");
        assert_eq!(plan.packages[0].version, "1.0-1");
        assert_eq!(plan.packages[1].name, "app");
        assert_eq!(plan.packages[1].download_size, Some(123456));
        assert_eq!(plan.packages[1].reason, "explicit");
    }

    #[test]
    fn parses_install_plan_replacement_rows() {
        let plan = parse_install_plan(
            r##"{"schema":1,"command":"plan","dry_run":true,"repository":null,"packages":[{"name":"oldpkg","version":"1.0","rel":1,"source":"remove","download_size":null,"installed_size":null,"sha256":null,"reason":"explicitly replaced by newpkg before its installation"},{"name":"newpkg","version":"2.0","rel":1,"source":"build","download_size":null,"installed_size":null,"sha256":null,"reason":"explicit (replaces 1.0-1)"}],"totals":{"download_size":0,"installed_size":0,"unknown_installed_size":2}}"##,
        )
        .unwrap();
        assert_eq!(plan.packages[0].action, "remove");
        assert_eq!(plan.packages[0].download_size, None);
        assert_eq!(plan.packages[1].action, "install");
        assert_eq!(plan.download_total, 0);
    }

    #[test]
    fn parses_upgrade_plan() {
        let plan = parse_upgrade_plan(
            r##"{"schema":1,"command":"upgrade","dry_run":true,"packages":[{"name":"curl","action":"upgrade","installed":{"version":"8.9","rel":1},"available":{"version":"8.10","rel":1,"arch":"x86_64","size":123456,"installed_size":654321,"sha256":"abc123","file":"curl-8.10-1.nawa.tar.zst"}},{"name":"libnew","action":"install","installed":null,"available":{"version":"1.0","rel":1,"arch":"x86_64","size":1000,"installed_size":4000,"sha256":"def456","file":"libnew-1.0-1.nawa.tar.zst"}}],"removals":[],"blocked":false,"notes":[]}"##,
        )
        .unwrap();
        assert!(!plan.blocked);
        assert_eq!(plan.packages.len(), 2);
        assert_eq!(plan.packages[0].action, "upgrade");
        assert_eq!(plan.packages[0].version, "8.10-1");
        assert_eq!(plan.packages[0].download_size, Some(123456));
        assert_eq!(plan.packages[1].action, "install");
        // Totals are summed from the rows; the wire doc has none.
        assert_eq!(plan.download_total, 124456);
        assert_eq!(plan.installed_total, 658321);
    }

    #[test]
    fn parses_upgrade_plan_blocked_with_removals() {
        let plan = parse_upgrade_plan(
            r##"{"schema":1,"command":"upgrade","dry_run":true,"packages":[],"removals":["oldlib"],"blocked":true,"notes":["oldlib is still required by app"]}"##,
        )
        .unwrap();
        assert!(plan.blocked);
        assert_eq!(plan.notes, vec!["oldlib is still required by app"]);
        assert_eq!(plan.packages.len(), 1);
        assert_eq!(plan.packages[0].name, "oldlib");
        assert_eq!(plan.packages[0].action, "remove");
        assert_eq!(plan.packages[0].version, "");
    }

    #[test]
    fn parses_remove_plan() {
        let plan = parse_remove_plan(
            r##"{"schema":1,"command":"remove","dry_run":true,"packages":[{"name":"app","version":"1.0","rel":1,"size":4096,"files":12,"dependents":[]},{"name":"libfoo","version":"1.0","rel":1,"size":2048,"files":3,"dependents":["otherapp"]}]}"##,
        )
        .unwrap();
        assert_eq!(plan.packages.len(), 2);
        assert_eq!(plan.packages[0].action, "remove");
        assert_eq!(plan.packages[0].version, "1.0-1");
        assert_eq!(plan.packages[0].installed_size, Some(4096));
        assert_eq!(plan.packages[0].download_size, None);
        assert_eq!(plan.installed_total, 6144);
        // libfoo is still required outside the set: blocked, with a note.
        assert!(plan.blocked);
        assert_eq!(plan.notes, vec!["libfoo is still required by otherapp"]);
    }

    #[test]
    fn parse_plan_dispatches_on_command() {
        let plan = parse_plan(
            Action::Upgrade,
            r##"{"schema":1,"command":"upgrade","dry_run":true,"packages":[],"removals":[],"blocked":false,"notes":[]}"##,
        )
        .unwrap();
        assert!(plan.packages.is_empty());
        assert!(!plan.blocked);
    }

    #[test]
    fn parses_error_doc_after_progress_lines() {
        let stderr = "nawa: [1/2] fetching curl-8.10-1 from the repository\n\
                      {\"schema\":1,\"error\":{\"message\":\"install curl\",\"causes\":[\"disk full\"]}}";
        let error = parse_error(stderr, None, Some(1));
        assert_eq!(error.message(), "install curl");
        assert_eq!(error.causes(), ["disk full"]);
    }

    #[test]
    fn parses_error_doc_in_real_nawa_key_order() {
        // Real nawa serializes through serde_json::Value, whose map sorts
        // keys: "error" before "schema", "causes" before "message". This
        // exact shape leaked to the user as raw JSON on the first ISO test.
        let stderr = "nawa: [1/2] fetching curl-8.10-1 from the repository\n\
                      {\"error\":{\"causes\":[\"disk full\"],\"message\":\"install curl\"},\"schema\":1}";
        let error = parse_error(stderr, None, Some(1));
        assert_eq!(error.message(), "install curl");
        assert_eq!(error.causes(), ["disk full"]);
        assert!(is_json_doc_line(
            "{\"error\":{\"causes\":[],\"message\":\"x\"},\"schema\":1}"
        ));
        assert!(!is_json_doc_line(
            "nawa: [1/2] fetching curl-8.10-1 from the repository"
        ));
    }

    #[test]
    fn parses_error_doc_without_causes() {
        let stderr = r##"{"error":{"causes":[],"message":"cannot remove libfoo (required by app): still required by installed packages; remove the dependents too, or pass --force"},"schema":1}"##;
        let error = parse_error(stderr, None, Some(1));
        assert_eq!(
            error.message(),
            "cannot remove libfoo (required by app): still required by installed packages; remove the dependents too, or pass --force"
        );
        assert!(error.causes().is_empty());
    }

    #[test]
    fn parses_pretty_printed_and_prefixed_error_docs() {
        let pretty = "nawa: working\n{\n  \"error\": {\n    \"causes\": [\"disk full\"],\n    \"message\": \"install curl\"\n  },\n  \"schema\": 1\n}";
        let error = parse_error(pretty, None, Some(1));
        assert_eq!(error.message(), "install curl");
        assert_eq!(error.causes(), ["disk full"]);

        let prefixed = "nawa: { \"schema\" : 1, \"error\" : { \"message\" : \"install curl\", \"causes\" : [] } }";
        let error = parse_error(prefixed, None, Some(1));
        assert_eq!(error.message(), "install curl");
    }

    #[test]
    fn parses_error_doc_on_stdout_defensively() {
        let stdout = r##"{"error":{"causes":["disk full"],"message":"install curl"},"schema":1}"##;
        let error = parse_error("", Some(stdout), Some(1));
        assert_eq!(error.message(), "install curl");
        assert_eq!(error.causes(), ["disk full"]);

        // A result document on stdout is not an error document, and an
        // error document where a result was expected is an Err, not an
        // empty result.
        assert!(parse_search(stdout).is_err());
        assert_eq!(parse_search(stdout).unwrap_err().message(), "install curl");
    }

    #[test]
    fn error_doc_with_only_causes_promotes_first_cause() {
        let stderr =
            r##"{"error":{"causes":["disk full","while writing /usr"],"message":""},"schema":1}"##;
        let error = parse_error(stderr, None, Some(1));
        assert_eq!(error.message(), "disk full");
        assert_eq!(error.causes(), ["while writing /usr"]);
    }

    #[test]
    fn empty_or_malformed_error_doc_never_leaks_raw_json() {
        for stderr in [
            r##"{"error":{"causes":[],"message":""},"schema":1}"##,
            r##"{"error":"disk full","schema":1}"##,
            r##"{"error":{"causes":[42],"message":"install curl"},"schema":1}"##,
            "{\"error\":{\"causes\":[\"disk full\"]",
        ] {
            let error = parse_error(stderr, None, Some(1));
            let shown = format!("{} {:?}", error.message(), error.causes());
            assert!(
                !shown.contains('{') && !shown.contains("\"schema\""),
                "raw JSON leaked for {stderr}: {shown}"
            );
            assert_eq!(error.message(), "nawa exited with code 1");
        }
    }

    #[test]
    fn error_message_falls_back_to_human_stderr() {
        // Clap usage errors are human text on stderr, exit 2: the first
        // line is the message, the usage dump is demoted to causes.
        let error = parse_error(
            "error: unexpected argument '--bogus' found\n\nUsage: nawa search [OPTIONS] <TERM>\n",
            None,
            Some(2),
        );
        assert_eq!(
            error.message(),
            "error: unexpected argument '--bogus' found"
        );
        assert_eq!(error.causes(), ["Usage: nawa search [OPTIONS] <TERM>"]);

        // Progress lines are not part of the failure text.
        let error = parse_error(
            "nawa: [1/2] fetching curl-8.10-1 from the repository\npkexec: authorization failed\n",
            None,
            Some(126),
        );
        assert_eq!(error.message(), "pkexec: authorization failed");
        assert!(error.causes().is_empty());

        assert_eq!(
            parse_error("", None, Some(1)).message(),
            "nawa exited with code 1"
        );
        assert_eq!(
            parse_error("  \n", None, None).message(),
            "nawa was terminated by a signal"
        );
    }

    #[test]
    fn parses_progress_step() {
        assert_eq!(
            parse_progress_line("nawa: [3/7] installing curl-8.10-1 … ok (12s)"),
            Progress::Step {
                current: 3,
                total: 7,
                label: "installing curl-8.10-1 … ok (12s)".to_string(),
            }
        );
        assert_eq!(
            parse_progress_line("nawa: [1/2] fetching libfoo-1.0-1 from the repository"),
            Progress::Step {
                current: 1,
                total: 2,
                label: "fetching libfoo-1.0-1 from the repository".to_string(),
            }
        );
    }

    #[test]
    fn parses_progress_plain_line() {
        assert_eq!(
            parse_progress_line("nawa: ok: done — 2 packages installed in 12s"),
            Progress::Line("nawa: ok: done — 2 packages installed in 12s".to_string())
        );
        assert_eq!(
            parse_progress_line("nawa: ok: removed app, libfoo"),
            Progress::Line("nawa: ok: removed app, libfoo".to_string())
        );
    }

    #[test]
    fn run_command_puts_verb_first_under_pkexec() {
        let client = Client {
            bin: PathBuf::from("nawa"),
            use_pkexec: true,
        };
        let (program, args) = client.run_command(Action::Install, &["curl".to_string()]);
        assert_eq!(program, PathBuf::from("pkexec"));
        assert_eq!(
            args,
            vec![
                "/usr/bin/nawa",
                "install",
                "--from-repo",
                "--yes",
                "--json",
                "curl"
            ]
        );

        let (program, args) = client.run_command(Action::Upgrade, &[]);
        assert_eq!(program, PathBuf::from("pkexec"));
        assert_eq!(args, vec!["/usr/bin/nawa", "upgrade", "--yes", "--json"]);
    }

    #[test]
    fn run_command_without_pkexec_uses_bin_as_given() {
        let client = Client {
            bin: PathBuf::from("/opt/nawa/bin/nawa"),
            use_pkexec: false,
        };
        let (program, args) =
            client.run_command(Action::Remove, &["app".to_string(), "libfoo".to_string()]);
        assert_eq!(program, PathBuf::from("/opt/nawa/bin/nawa"));
        assert_eq!(args, vec!["remove", "--yes", "--json", "app", "libfoo"]);

        // A custom bin path is also passed to pkexec as given.
        let client = Client {
            bin: PathBuf::from("/opt/nawa/bin/nawa"),
            use_pkexec: true,
        };
        let (_, args) = client.run_command(Action::Remove, &["app".to_string()]);
        assert_eq!(args[0], "/opt/nawa/bin/nawa");
        assert_eq!(args[1], "remove");
    }

    #[test]
    fn plan_args_are_dry_run_json() {
        assert_eq!(
            plan_args(Action::Install, &["curl".to_string()]),
            vec!["install", "--from-repo", "--dry-run", "--json", "curl"]
        );
        assert_eq!(
            plan_args(Action::Upgrade, &[]),
            vec!["upgrade", "--dry-run", "--json"]
        );
        assert_eq!(
            plan_args(Action::Remove, &["app".to_string()]),
            vec!["remove", "--dry-run", "--json", "app"]
        );
    }
}
