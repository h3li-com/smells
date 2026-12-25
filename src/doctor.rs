//! `smells doctor`: a deterministic integration preflight.
//!
//! Each check is a pure function of captured input so the verdict never
//! depends on network access or the consuming project's build.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::{Value, json};

use crate::{
    core::{
        analyze_captured,
        model::{CapturedInput, History},
    },
    coverage, input,
    policy::{self, SelectionOptions},
    report::{Finding, Report},
    suppressions::{self, ParsedSuppressions},
};

/// GitHub resolves the first CODEOWNERS file in this order.
const CODEOWNERS_PATHS: [&str; 3] = [".github/CODEOWNERS", "CODEOWNERS", "docs/CODEOWNERS"];
const STANDARD_POLICY_FILES: [&str; 5] = [
    "quality-policy.json",
    "rust-quality-policy.json",
    "python-quality-policy.json",
    "typescript-quality-policy.json",
    "smells-policy.json",
];
const DEFAULT_BASE_REFS: [&str; 2] = ["origin/main", "origin/master"];
const HISTORY_WINDOW: usize = 200;
const HOTSPOT_LIMIT: usize = 5;
const HISTORICAL_CHECKPOINT_COMMITS: usize = 10;
const CATEGORY_ORDER: [&str; 5] = [
    "bloaters",
    "object-orientation-abusers",
    "change-preventers",
    "dispensables",
    "couplers",
];

const RUST_STARTER_POLICY: &str = include_str!("../examples/quality-policy.json");
const PYTHON_STARTER_POLICY: &str = include_str!("../examples/python-quality-policy.json");
const TYPESCRIPT_STARTER_POLICY: &str = include_str!("../examples/typescript-quality-policy.json");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Status {
    Ok,
    Warn,
    Error,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Check {
    pub id: &'static str,
    pub status: Status,
    pub detail: String,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct DoctorReport {
    pub filter: Option<String>,
    pub checks: Vec<Check>,
    pub diagnostics: Option<Diagnostics>,
    pub burndown: Option<Burndown>,
    pub maturation: Option<Burndown>,
    /// Commands to run next, in order; empty when an error must be fixed first.
    pub next_steps: Vec<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Burndown {
    pub base_ref: String,
    pub base_commit: String,
    pub commits_elapsed: usize,
    pub days_elapsed: usize,
    pub historical_checkpoint: bool,
    pub base_score: u8,
    pub current_score: u8,
    pub score_delta: isize,
    pub base_blocking: usize,
    pub current_blocking: usize,
    pub blocking_delta: isize,
    pub base_review: usize,
    pub current_review: usize,
    pub review_delta: isize,
    pub base_ignored: usize,
    pub current_ignored: usize,
    pub ignored_delta: isize,
    /// Scanned source files at the base and now, so a blocker count that grew
    /// with the codebase reads against its density, not only its total.
    pub base_files: usize,
    pub current_files: usize,
    pub smell_deltas: Vec<SmellDelta>,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SmellDelta {
    pub smell: String,
    pub base_blocking: usize,
    pub current_blocking: usize,
    pub blocking_delta: isize,
    pub base_review: usize,
    pub current_review: usize,
    pub review_delta: isize,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct CategorySummary {
    pub category: String,
    pub active_smells: usize,
    pub total_smells: usize,
    pub blocking: usize,
    pub review: usize,
    pub clean_smells: Vec<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Diagnostics {
    pub score: u8,
    pub grade: &'static str,
    pub scanned_files: usize,
    pub blocking_findings: usize,
    pub ignored_findings: usize,
    pub review_signals: usize,
    pub matched_smells: usize,
    pub total_smells: usize,
    /// Smells the language pack cannot express, such as inheritance smells in Rust.
    pub not_applicable_smells: usize,
    /// Non-blocking CRAP findings left out because they assume 0% coverage.
    pub estimated_crap_hidden: usize,
    pub categories: Vec<CategorySummary>,
    pub smells: Vec<SmellDiagnostic>,
    pub hotspots: Vec<HotspotFile>,
}

/// Which non-blocking CRAP findings a diagnostics view leaves out. Blocking findings are
/// always kept so hiding never weakens the gate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CrapView {
    /// Hide only findings scored by the zero-coverage upper bound.
    Measured,
    /// Hide every non-blocking CRAP finding so a covered tree compares fairly with a base
    /// that has no coverage artifact.
    Comparable,
}

impl CrapView {
    fn hides(self, finding: &Finding) -> bool {
        !finding.blocking
            && finding.rule_id.ends_with(".function_crap")
            && match self {
                Self::Measured => {
                    finding
                        .evidence
                        .pointer("/provider_evidence/coverage_assumption_percent")
                        == Some(&json!(0))
                }
                Self::Comparable => true,
            }
    }
}

/// Penalties deducted from 100 for blocking findings and review signals.
pub(crate) fn health_score_penalties(
    scanned_files: usize,
    blocking_findings: usize,
    review_signals: usize,
) -> (u8, u8) {
    let files = scanned_files.max(10);
    let blocking_penalty = blocking_findings
        .saturating_mul(100)
        .div_ceil(files)
        .min(75);
    let review_penalty = (review_signals.saturating_mul(5) / files).min(25);
    (
        u8::try_from(blocking_penalty).unwrap_or(75),
        u8::try_from(review_penalty).unwrap_or(25),
    )
}

/// Scores findings per scanned file, so codebases of different sizes compare fairly:
/// every blocking finding per 100 files costs a point (at least one, at most 75), and
/// every review signal per 20 files costs a point (at most 25). A codebase under 10
/// files counts as 10, so one finding in a tiny project does not read as critical.
pub(crate) fn health_score(
    scanned_files: usize,
    blocking_findings: usize,
    review_signals: usize,
) -> u8 {
    let (blocking_penalty, review_penalty) =
        health_score_penalties(scanned_files, blocking_findings, review_signals);
    100u8.saturating_sub(blocking_penalty.saturating_add(review_penalty))
}

/// The grade of a scan that reported errors, whatever its score.
pub(crate) const INCOMPLETE_GRADE: &str = "Incomplete";

pub(crate) fn health_grade(score: u8) -> &'static str {
    if score >= 75 {
        "Great"
    } else if score >= 50 {
        "Needs work"
    } else {
        "Critical"
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SmellDiagnostic {
    pub smell: String,
    pub category: String,
    pub blocking: usize,
    pub ignored: usize,
    pub review: usize,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct HotspotFile {
    pub path: String,
    pub blocking: usize,
    pub review: usize,
    pub is_test: bool,
}

fn check(id: &'static str, status: Status, detail: impl Into<String>) -> Check {
    Check {
        id,
        status,
        detail: detail.into(),
    }
}

enum ResolvedPolicy {
    File(PathBuf),
    BuiltIn {
        rule_pack: &'static str,
        text: &'static str,
    },
}

fn resolve_policy(root: &Path, explicit: Option<&Path>) -> Result<ResolvedPolicy, String> {
    if let Some(path) = explicit {
        return Ok(ResolvedPolicy::File(path.to_path_buf()));
    }
    match standard_policy_files(root).as_slice() {
        [single] => Ok(ResolvedPolicy::File(root.join(single))),
        [] => infer_starter_policy(root),
        found => Err(format!(
            "multiple policy files found ({}); pass --policy FILE",
            found.join(", ")
        )),
    }
}

/// The standard policy file names present in `root`, in discovery order. `init`
/// and `doctor` share this list so `init` never writes a second policy beside one
/// that `doctor` already discovers.
pub(crate) fn standard_policy_files(root: &Path) -> Vec<&'static str> {
    STANDARD_POLICY_FILES
        .into_iter()
        .filter(|name| root.join(name).is_file())
        .collect()
}

/// The language (`rust`, `python` or `typescript`) of the policy `diagnose` would use,
/// or `None` when no single policy resolves and parses.
pub(crate) fn policy_language(root: &Path, explicit: Option<&Path>) -> Option<String> {
    let text = match resolve_policy(root, explicit).ok()? {
        ResolvedPolicy::File(path) => fs::read_to_string(path).ok()?,
        ResolvedPolicy::BuiltIn { text, .. } => text.to_string(),
    };
    policy::registry_for_policy(&text)
        .ok()
        .map(|registry| registry.language)
}

pub(crate) fn starter_policy_by_pack(rule_pack: &str) -> Option<(&'static str, &'static str)> {
    match rule_pack {
        "rust-v1" => Some(("rust-v1", RUST_STARTER_POLICY)),
        "python-v1" => Some(("python-v1", PYTHON_STARTER_POLICY)),
        "typescript-v1" => Some(("typescript-v1", TYPESCRIPT_STARTER_POLICY)),
        _ => None,
    }
}

pub(crate) fn infer_starter_pack(root: &Path) -> Result<(&'static str, &'static str), String> {
    match infer_starter_policy(root)? {
        ResolvedPolicy::BuiltIn { rule_pack, text } => Ok((rule_pack, text)),
        ResolvedPolicy::File(_) => unreachable!("infer_starter_policy only returns BuiltIn"),
    }
}

fn infer_starter_policy(root: &Path) -> Result<ResolvedPolicy, String> {
    let candidates: [(&[&str], &str, &str); 3] = [
        (&["Cargo.toml"], "rust-v1", RUST_STARTER_POLICY),
        (
            &["pyproject.toml", "setup.py", "requirements.txt"],
            "python-v1",
            PYTHON_STARTER_POLICY,
        ),
        (
            &["tsconfig.json", "package.json"],
            "typescript-v1",
            TYPESCRIPT_STARTER_POLICY,
        ),
    ];
    let matched: Vec<_> = candidates
        .into_iter()
        .filter(|(manifests, _, _)| manifests.iter().any(|file| root.join(file).is_file()))
        .collect();
    match matched.as_slice() {
        [(_, rule_pack, text)] => Ok(ResolvedPolicy::BuiltIn { rule_pack, text }),
        [] => Err(
            "no quality-policy.json found and language could not be inferred; pass --policy FILE"
                .into(),
        ),
        _ => Err(
            "no quality-policy.json found and multiple language manifests exist; pass --policy FILE"
                .into(),
        ),
    }
}

pub(crate) fn git_rev_parse(root: &Path, rev: &str) -> Option<String> {
    let output = Command::new("git")
        .args([
            "-C",
            &root.to_string_lossy(),
            "rev-parse",
            "--verify",
            "--quiet",
            rev,
        ])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!sha.is_empty()).then_some(sha)
}

fn detect_default_base(root: &Path) -> Option<&'static str> {
    DEFAULT_BASE_REFS
        .into_iter()
        .find(|candidate| git_rev_parse(root, candidate).is_some())
}

/// Finds a recent ancestor commit on `HEAD`'s first-parent line so `smells doctor`
/// on the default branch still reports a real recent burn rate instead of `+0`.
fn detect_historical_checkpoint(root: &Path) -> Option<String> {
    let max_count = format!("{}", HISTORICAL_CHECKPOINT_COMMITS + 1);
    let output = Command::new("git")
        .args([
            "-C",
            &root.to_string_lossy(),
            "rev-list",
            "--first-parent",
            "--max-count",
            &max_count,
            "HEAD",
        ])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let count = String::from_utf8_lossy(&output.stdout).lines().count();
    (count >= 2).then(|| format!("HEAD~{}", count - 1))
}

fn git_first_policy_commit(root: &Path, policy_path: &Path) -> Option<String> {
    let rel = relative_policy_path(root, policy_path);
    let output = Command::new("git")
        .args([
            "-C",
            &root.to_string_lossy(),
            "log",
            "--diff-filter=A",
            "--reverse",
            "--format=%H",
            "--",
            &rel,
        ])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(|line| line.trim().to_owned())
}

fn detect_adoption_commit(
    root: &Path,
    policy_source: &ResolvedPolicy,
    rule_pack: &str,
) -> Option<String> {
    if let ResolvedPolicy::File(path) = policy_source
        && let Some(commit) = git_first_policy_commit(root, path)
    {
        return Some(commit);
    }
    let ledger = crate::burn_rate::ledger_path(root)?;
    let entries = crate::burn_rate::load_ledger(&ledger);
    crate::burn_rate::origin_for_pack(&entries, rule_pack, &crate::burn_rate::ledger_scope(root))
        .filter(|entry| entry.is_adoption)
        .map(|entry| entry.commit.clone())
}

pub(crate) fn git_commit_timestamp(root: &Path, rev: &str) -> Option<u64> {
    let output = Command::new("git")
        .args([
            "-C",
            &root.to_string_lossy(),
            "show",
            "-s",
            "--format=%ct",
            rev,
        ])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

pub(crate) fn git_commit_distance(root: &Path, base_commit: &str) -> (usize, usize) {
    let range = format!("{base_commit}..HEAD");
    let commits = Command::new("git")
        .args(["-C", &root.to_string_lossy(), "rev-list", "--count", &range])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| {
            String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse::<usize>()
                .ok()
        })
        .unwrap_or(0);
    let days = match (
        git_commit_timestamp(root, base_commit),
        git_commit_timestamp(root, "HEAD"),
    ) {
        (Some(base_ts), Some(head_ts)) => {
            usize::try_from(head_ts.saturating_sub(base_ts) / 86_400).unwrap_or(usize::MAX)
        }
        _ => 0,
    };
    (commits, days)
}

/// Runs every preflight check and, when inputs are valid, builds compact codebase smell
/// diagnostics plus an optional (or auto-detected) `--base` burndown comparison.
#[cfg(test)]
pub(crate) fn diagnose(
    root: &Path,
    policy_path: Option<&Path>,
    coverage_path: Option<&Path>,
    base_ref: Option<&str>,
) -> DoctorReport {
    diagnose_with_selection(
        root,
        policy_path,
        coverage_path,
        base_ref,
        &SelectionOptions::default(),
    )
}

/// Runs `diagnose` scoped to an explicit category, smell, or policy-group selection.
pub(crate) fn diagnose_with_selection(
    root: &Path,
    policy_path: Option<&Path>,
    coverage_path: Option<&Path>,
    base_ref: Option<&str>,
    selection: &SelectionOptions,
) -> DoctorReport {
    let mut checks = Vec::new();
    let resolved = resolve_policy(root, policy_path);
    let policy_file = match &resolved {
        Ok(ResolvedPolicy::File(path)) => path.clone(),
        _ => root.join("quality-policy.json"),
    };
    let (diagnostics, burndown, maturation, coverage_file) = match &resolved {
        Ok(policy_source) => {
            let options = InputOptions {
                coverage_path,
                base_ref,
                selection,
            };
            diagnose_inputs(root, policy_source, options, &mut checks)
        }
        Err(error) => {
            checks.push(check("policy", Status::Error, error));
            (None, None, None, None)
        }
    };
    let filter_args = selection.cli_args();
    append_governance_checks_with_filters(root, &policy_file, &filter_args, &mut checks);
    let next_steps = match (&resolved, &diagnostics) {
        (Ok(policy_source), Some(diagnostics)) => next_steps_for_selection(
            root,
            policy_source,
            burndown.as_ref(),
            coverage_file.as_deref(),
            &checks,
            diagnostics.blocking_findings,
            &filter_args,
        ),
        (Err(_), _) => missing_policy_steps(root),
        _ => Vec::new(),
    };
    DoctorReport {
        filter: selection.filter_label(),
        checks,
        diagnostics,
        burndown,
        maturation,
        next_steps,
    }
}

/// `text` as one shell word, single-quoted unless every character is safe unquoted,
/// so a printed command still works when a path holds a space or a quote.
pub(crate) fn shell_word(text: &str) -> String {
    let safe =
        |character: char| character.is_ascii_alphanumeric() || "/._-:\\+@=,".contains(character);
    if !text.is_empty() && text.chars().all(safe) {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// `path` as one shell word.
pub(crate) fn shell_path(path: &Path) -> String {
    shell_word(&path.display().to_string())
}

/// An offline `smells init` command for `root` and an optional explicit `rule_pack`.
fn init_policy_command(root: &Path, rule_pack: Option<&str>) -> String {
    let mut command = String::from("smells init");
    if root != Path::new(".") {
        let _ = write!(command, " --path {}", shell_path(root));
    }
    if let Some(pack) = rule_pack {
        let _ = write!(command, " --rule-pack {pack}");
    }
    command
}

/// How to add a policy when `smells check` finds none in `root`: the offline `smells init`
/// command for the inferred language, or a pointer to subprojects / `smells doctor`.
pub(crate) fn missing_policy_hint(root: &Path) -> String {
    match infer_starter_policy(root) {
        Ok(ResolvedPolicy::BuiltIn { rule_pack, .. }) => format!(
            "run `{}` to save the {rule_pack} starter policy (add --hook for pre-commit), or run `smells doctor` to try smells without one",
            init_policy_command(root, None)
        ),
        _ => match starter_subprojects(root).as_slice() {
            [] => "run `smells init --rule-pack rust-v1|python-v1|typescript-v1`, pass --policy FILE, or run `smells doctor`".into(),
            found @ [(first, _), ..] => format!(
                "no single starter policy fits this folder, but it holds {}; run `smells init --path {}` or `smells doctor --path {}` to set one up",
                found
                    .iter()
                    .map(|(name, rule_pack)| format!("{name} ({rule_pack})"))
                    .collect::<Vec<_>>()
                    .join(", "),
                shell_path(&subfolder(root, first)),
                shell_path(&subfolder(root, first))
            ),
        },
    }
}

/// Immediate, non-hidden subfolders whose manifest picks a starter policy, as in a
/// monorepo with `backend/Cargo.toml` and `frontend/package.json`.
pub(crate) fn starter_subprojects(root: &Path) -> Vec<(String, &'static str)> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found: Vec<_> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with('.') {
                return None;
            }
            match infer_starter_policy(&entry.path()) {
                Ok(ResolvedPolicy::BuiltIn { rule_pack, .. }) => Some((name, rule_pack)),
                _ => None,
            }
        })
        .collect();
    found.sort();
    found
}

/// `name` under `root`, written without a leading `./` when `root` is the current folder.
pub(crate) fn subfolder(root: &Path, name: &str) -> PathBuf {
    if root == Path::new(".") {
        PathBuf::from(name)
    } else {
        root.join(name)
    }
}

/// What to run when doctor finds no policy and cannot pick a starter: doctor on each
/// subproject a manifest identifies, or else the offline `smells init` command for each language.
/// Several policy files at once need `--policy`, which the policy check already says.
fn missing_policy_steps(root: &Path) -> Vec<String> {
    if STANDARD_POLICY_FILES
        .iter()
        .any(|name| root.join(name).is_file())
    {
        return Vec::new();
    }
    let subprojects = starter_subprojects(root);
    if subprojects.is_empty() {
        return [
            ("Rust", "rust-v1"),
            ("Python", "python-v1"),
            ("TypeScript", "typescript-v1"),
        ]
        .into_iter()
        .map(|(language, rule_pack)| {
            format!(
                "for {language} code: {}",
                init_policy_command(root, Some(rule_pack))
            )
        })
        .collect();
    }
    subprojects
        .iter()
        .map(|(name, _)| {
            format!(
                "smells doctor --path {}",
                shell_path(&subfolder(root, name))
            )
        })
        .collect()
}

#[cfg(test)]
fn next_steps(
    root: &Path,
    policy_source: &ResolvedPolicy,
    burndown: Option<&Burndown>,
    coverage_file: Option<&str>,
    checks: &[Check],
    blocking: usize,
) -> Vec<String> {
    next_steps_for_selection(
        root,
        policy_source,
        burndown,
        coverage_file,
        checks,
        blocking,
        &[],
    )
}

fn next_steps_for_selection(
    root: &Path,
    policy_source: &ResolvedPolicy,
    burndown: Option<&Burndown>,
    coverage_file: Option<&str>,
    checks: &[Check],
    blocking: usize,
    filter_args: &[String],
) -> Vec<String> {
    let mut steps = Vec::new();
    let built_in_policy = matches!(policy_source, ResolvedPolicy::BuiltIn { .. });
    if built_in_policy {
        steps.push(init_policy_command(root, None));
    }
    // A check that would exit 2 is not a next step; the error has to be fixed first.
    if let Some(step) = error_step(checks, built_in_policy) {
        steps.push(step);
        return steps;
    }
    let ratchet = burndown.filter(|entry| !entry.historical_checkpoint);
    let check = check_command(root, policy_source, ratchet, coverage_file, filter_args);
    steps.push(check);
    // Doctor reports health and exits 0 with blockers present; the gate does not.
    // Say so, so the two exit codes never look contradictory.
    if ratchet.is_none() && blocking > 0 {
        steps.push(format!(
            "without --base, smells check exits 1 until the {blocking} blocking finding(s) above \
             are fixed or ignored (doctor exits 0: it reports health, it is not the gate); \
             pass --base <ref> to fail only on findings new since <ref>"
        ));
    }
    steps
}

/// The step that tells the user to fix the checks that errored, if any did.
fn error_step(checks: &[Check], built_in_policy: bool) -> Option<String> {
    let mut errors = checks
        .iter()
        .filter(|check| check.status == Status::Error)
        .peekable();
    errors.peek()?;
    let Some(scan) = errors.find(|check| check.id == "scan") else {
        return Some("fix the errors above, then rerun smells doctor".into());
    };
    Some(scan_error_step(&scan.detail, built_in_policy).into())
}

fn scan_error_step(detail: &str, built_in_policy: bool) -> &'static str {
    if detail.contains(crate::similarity::PAIR_BUDGET_EXCEEDED) {
        if built_in_policy {
            "rerun smells doctor after smells init raises limits.maximum_pairs for this repository"
        } else {
            "raise limits.maximum_pairs in the policy file, then rerun smells doctor"
        }
    } else {
        "fix the errors above (exclude intentionally broken files, such as parser \
         fixtures, with exclude_directories in quality-policy.json), then rerun smells doctor"
    }
}

fn capture_error_check(error: &input::CaptureError) -> Check {
    let id = match error {
        input::CaptureError::NonUtf8Source(_) | input::CaptureError::NoSourceFiles { .. } => "scan",
        input::CaptureError::Other(_) => "policy",
    };
    check(id, Status::Error, error.to_string())
}

/// The `smells check` command line that gates this folder.
fn check_command(
    root: &Path,
    policy_source: &ResolvedPolicy,
    ratchet: Option<&Burndown>,
    coverage_file: Option<&str>,
    filter_args: &[String],
) -> String {
    let mut check = String::from("smells check");
    if root != Path::new(".") {
        let _ = write!(check, " --path {}", shell_path(root));
    }
    // `smells check` finds only quality-policy.json on its own.
    if let ResolvedPolicy::File(path) = policy_source
        && !same_file(path, &root.join("quality-policy.json"))
    {
        let _ = write!(check, " --policy {}", shell_path(path));
    }
    for arg in filter_args {
        let _ = write!(check, " {}", shell_word(arg));
    }
    if let Some(burndown) = ratchet {
        let _ = write!(check, " --base {}", shell_word(&burndown.base_ref));
        if let Some(coverage) = coverage_file {
            let _ = write!(check, " --coverage {}", shell_word(coverage));
        }
    }
    check
}

/// Whether two paths name the same file, compared as written when either is missing.
fn same_file(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

/// `path` made absolute through its folder, so a policy file that does not exist yet
/// still resolves.
fn absolute_file(path: &Path) -> Option<PathBuf> {
    let path = std::path::absolute(path).ok()?;
    let existing = path.ancestors().find_map(|folder| {
        let canonical = fs::canonicalize(folder).ok()?;
        Some((folder, canonical))
    })?;
    let (folder, canonical) = existing;
    Some(canonical.join(path.strip_prefix(folder).ok()?))
}

/// Agent instructions apply from the nearest folder that has them, up to the Git
/// repository root, and GitHub reads CODEOWNERS only at that root, against paths
/// relative to it.
#[cfg(test)]
fn append_governance_checks(root: &Path, policy_file: &Path, checks: &mut Vec<Check>) {
    append_governance_checks_with_filters(root, policy_file, &[], checks);
}

fn append_governance_checks_with_filters(
    root: &Path,
    policy_file: &Path,
    filter_args: &[String],
    checks: &mut Vec<Check>,
) {
    let folders = repository_folders(root);
    let nearest = |name: &str| {
        folders
            .iter()
            .find_map(|folder| fs::read_to_string(folder.join(name)).ok())
    };
    checks.push(agents_check(nearest("AGENTS.md").as_deref()));
    checks.push(claude_check(nearest("CLAUDE.md").as_deref()));
    let repository = folders.last().expect("the scanned folder is listed");
    let codeowners = CODEOWNERS_PATHS.iter().find_map(|path| {
        fs::read_to_string(repository.join(path))
            .ok()
            .map(|text| (*path, text))
    });
    let policy_target = absolute_file(policy_file)
        .and_then(|policy| Some(policy.strip_prefix(repository).ok()?.to_path_buf()))
        .map(|policy| policy.to_string_lossy().replace('\\', "/"));
    let codeowners = codeowners
        .as_ref()
        .map(|(path, text)| (*path, text.as_str()));
    checks.push(match policy_target {
        Some(target) => codeowners_check(codeowners, &target),
        None => check(
            "codeowners",
            Status::Warn,
            format!(
                "{} is outside the repository, so CODEOWNERS cannot assign it an owner",
                policy_file.display()
            ),
        ),
    });
    if let Some(ignored) = ignored_artifacts(root) {
        checks.push(artifacts_check(&ignored));
    }
    if let Some(hooks) = pre_commit_hooks(root, repository) {
        checks.push(pre_commit_check_with_filters(&hooks, filter_args));
    }
}

/// Files `smells check` writes into the scanned folder, which belong in `.gitignore`.
const GENERATED_ARTIFACTS: [&str; 2] = ["smells-findings.log", "smells-report.json"];

/// The generated artifacts Git ignores under `root`, or `None` outside a repository.
fn ignored_artifacts(root: &Path) -> Option<Vec<String>> {
    let output = Command::new("git")
        .args(["-C", &root.to_string_lossy(), "check-ignore", "--"])
        .args(GENERATED_ARTIFACTS)
        .output()
        .ok()?;
    // 0 means some paths are ignored, 1 means none are; anything else is not a repository.
    matches!(output.status.code(), Some(0 | 1)).then(|| {
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    })
}

pub(crate) fn artifacts_check(ignored: &[String]) -> Check {
    let missing = GENERATED_ARTIFACTS
        .iter()
        .filter(|artifact| !ignored.iter().any(|path| path == *artifact))
        .copied()
        .collect::<Vec<_>>();
    if missing.is_empty() {
        check(
            "gitignore",
            Status::Ok,
            "generated smells artifacts are ignored",
        )
    } else {
        check(
            "gitignore",
            Status::Warn,
            format!(
                "{} not ignored; run `smells init` or add {} to .gitignore so scan output is never committed",
                missing.join(" and "),
                if missing.len() == 1 { "it" } else { "them" }
            ),
        )
    }
}

/// The pre-commit hook Git runs and the pre-commit.com configuration, as
/// `(path, text)` for each that exists, or `None` outside a repository.
fn pre_commit_hooks(root: &Path, repository: &Path) -> Option<Vec<(String, String)>> {
    let output = Command::new("git")
        .args([
            "-C",
            &root.to_string_lossy(),
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "hooks/pre-commit",
        ])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let hook = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let hook = fs::canonicalize(&hook).unwrap_or(hook);
    let read = |path: PathBuf| {
        let text = fs::read_to_string(&path).ok()?;
        let shown = path.strip_prefix(repository).unwrap_or(&path).display();
        Some((shown.to_string(), text))
    };
    let mut hooks: Vec<_> = [hook, repository.join(".pre-commit-config.yaml")]
        .into_iter()
        .filter_map(read)
        .collect();
    // A hook that runs `make` delegates to the repository's Makefile.
    if hooks.iter().any(|(_, text)| text.contains("make ")) {
        hooks.extend(read(repository.join("Makefile")));
    }
    Some(hooks)
}

#[cfg(test)]
pub(crate) fn pre_commit_check(hooks: &[(String, String)]) -> Check {
    pre_commit_check_with_filters(hooks, &[])
}

fn pre_commit_check_with_filters(hooks: &[(String, String)], filter_args: &[String]) -> Check {
    if let Some((path, _)) = hooks.iter().find(|(_, text)| text.contains("smells")) {
        return check("pre_commit_hook", Status::Ok, format!("{path} runs smells"));
    }
    let mut flags = String::new();
    for arg in filter_args {
        let _ = write!(flags, " {}", shell_word(arg));
    }
    check(
        "pre_commit_hook",
        Status::Warn,
        format!(
            "no pre-commit hook runs smells; run `smells init --hook{flags}` to install \
             `smells check --staged{flags} --base HEAD`"
        ),
    )
}

/// The folders from `root` up to the Git repository root that holds it, nearest first,
/// or only `root` outside a repository.
fn repository_folders(root: &Path) -> Vec<PathBuf> {
    let start = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let Some(top) = crate::input::repository_root_of(&start)
        .ok()
        .and_then(|top| fs::canonicalize(top).ok())
        .filter(|top| start.starts_with(top))
    else {
        return vec![start];
    };
    start
        .ancestors()
        .take_while(|folder| folder.starts_with(&top))
        .map(Path::to_path_buf)
        .collect()
}

#[derive(Clone, Copy)]
struct InputOptions<'a> {
    coverage_path: Option<&'a Path>,
    base_ref: Option<&'a str>,
    selection: &'a SelectionOptions,
}

fn diagnose_inputs(
    root: &Path,
    policy_source: &ResolvedPolicy,
    options: InputOptions<'_>,
    checks: &mut Vec<Check>,
) -> (
    Option<Diagnostics>,
    Option<Burndown>,
    Option<Burndown>,
    Option<String>,
) {
    let captured = match policy_source {
        ResolvedPolicy::File(path) => input::working_tree_capture(root, path, options.selection),
        ResolvedPolicy::BuiltIn { text, .. } => {
            input::working_tree_with_policy_text(root, text, options.selection)
        }
    };
    let mut captured = match captured {
        Ok(captured) => captured,
        Err(error) => {
            checks.push(capture_error_check(&error));
            return (None, None, None, None);
        }
    };
    checks.push(policy_check(
        policy_source,
        &captured,
        options.selection.filter_label().as_deref(),
    ));
    let coverage_file = attach_coverage(root, options.coverage_path, &mut captured, checks);
    checks.push(history_check(&captured.input.history));
    checks.push(suppression_check(&suppressions::parse(
        &captured.input.files,
        &captured.registry,
    )));
    if exit_code(checks) != 0 {
        return (None, None, None, coverage_file);
    }
    let Some(report) = diagnose_scan(&captured, checks) else {
        return (None, None, None, coverage_file);
    };
    let diagnostics =
        diagnostics_from_report_with_selection(&report, CrapView::Measured, options.selection);
    checks.push(coverage_check(
        coverage_file.as_deref(),
        &captured,
        diagnostics.estimated_crap_hidden,
    ));
    let comparable =
        diagnostics_from_report_with_selection(&report, CrapView::Comparable, options.selection);
    let burndown = run_burndown(
        root,
        policy_source,
        options.base_ref,
        options.selection,
        &comparable,
        checks,
    );
    let rule_pack = &captured.registry.rule_pack;
    let adoption_commit = detect_adoption_commit(root, policy_source, rule_pack);
    let maturation = run_maturation(
        root,
        policy_source,
        adoption_commit.as_deref(),
        burndown.as_ref().map(|entry| entry.base_commit.as_str()),
        options.selection,
        &comparable,
        checks,
    );
    if exit_code(checks) == 0 && options.selection.is_default() {
        seed_burn_rate_ledger(
            root,
            rule_pack,
            &comparable,
            burndown.as_ref(),
            maturation.as_ref(),
            adoption_commit.as_deref(),
        );
    }
    (Some(diagnostics), burndown, maturation, coverage_file)
}

/// Loads explicit or conventional LCOV into the captured input. A coverage file that is
/// present but unusable is an error rather than a silent fallback to the upper bound.
fn attach_coverage(
    root: &Path,
    explicit: Option<&Path>,
    captured: &mut CapturedInput,
    checks: &mut Vec<Check>,
) -> Option<String> {
    let path = explicit
        .map(Path::to_path_buf)
        .or_else(|| coverage::discover(root))?;
    let label = relative_policy_path(root, &path);
    match coverage::load(&path, root, &captured.input.files) {
        Ok(loaded) => {
            captured.input.coverage = Some(loaded);
            Some(label)
        }
        Err(error) => {
            checks.push(check(
                "coverage",
                Status::Error,
                format!("{label}: {error}"),
            ));
            None
        }
    }
}

fn coverage_hint(language: &str) -> &'static str {
    match language {
        "python" => "pytest --cov --cov-report=lcov:lcov.info",
        "typescript" => "vitest run --coverage --coverage.reporter=lcov",
        _ => "cargo llvm-cov --lcov --output-path lcov.info",
    }
}

/// Names the estimates still hidden for scanned files the LCOV omits, so the doctor
/// totals reconcile with `smells check`, which reports them.
fn measured_coverage_detail(file: &str, covered: usize, hidden: usize) -> String {
    let detail =
        format!("{file} covers {covered} scanned file(s); CRAP scores use measured line coverage");
    if hidden == 0 {
        return detail;
    }
    format!(
        "{detail}; hid {hidden} non-blocking CRAP estimate(s) in files it does not cover, which `smells check` still reports"
    )
}

fn missing_coverage_detail(language: &str, hidden: usize) -> String {
    let prefix = if hidden == 0 {
        "no LCOV coverage found; CRAP scores (complex untested functions) assume 0% coverage"
            .to_string()
    } else {
        format!(
            "no LCOV coverage found; hid {hidden} non-blocking CRAP estimate(s) (CRAP = complex untested functions; assumes 0% coverage)"
        )
    };
    format!(
        "{prefix}. Run `{}` (doctor and check offer to run it at a terminal unless you pass --no-prompt or declined before) or pass --coverage FILE",
        coverage_hint(language)
    )
}

fn coverage_check(file: Option<&str>, captured: &CapturedInput, hidden: usize) -> Check {
    match (file, captured.input.coverage.as_ref()) {
        (Some(file), Some(coverage)) => check(
            "coverage",
            Status::Ok,
            measured_coverage_detail(file, coverage.files.len(), hidden),
        ),
        _ => check(
            "coverage",
            Status::Warn,
            missing_coverage_detail(&captured.registry.language, hidden),
        ),
    }
}

fn policy_check(
    source: &ResolvedPolicy,
    captured: &crate::core::model::CapturedInput,
    filter: Option<&str>,
) -> Check {
    let policy = &captured.input.policy;
    let filter_note = filter
        .map(|label| format!(" (filter: {label})"))
        .unwrap_or_default();
    match source {
        ResolvedPolicy::File(_) => check(
            "policy",
            Status::Ok,
            format!(
                "{} pinned to scanner {}, {}/{} rules active{filter_note}",
                captured.registry.rule_pack,
                policy.scanner_version,
                policy.resolved.active_rule_ids.len(),
                captured.registry.rules.len()
            ),
        ),
        ResolvedPolicy::BuiltIn { rule_pack, .. } => check(
            "policy",
            Status::Warn,
            format!(
                "no quality-policy.json found; using built-in {rule_pack} starter policy ({}/{} rules active{filter_note})",
                policy.resolved.active_rule_ids.len(),
                captured.registry.rules.len()
            ),
        ),
    }
}

struct BurndownTarget {
    base_ref: String,
    strict: bool,
    historical_checkpoint: bool,
}

pub(crate) fn git_working_tree_dirty(root: &Path) -> bool {
    Command::new("git")
        .args(["-C", &root.to_string_lossy(), "status", "--porcelain"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .is_some_and(|output| !output.stdout.is_empty())
}

fn select_burndown_target(root: &Path, explicit_base: Option<&str>) -> Option<BurndownTarget> {
    if let Some(base) = explicit_base {
        return Some(BurndownTarget {
            base_ref: base.to_owned(),
            strict: true,
            historical_checkpoint: false,
        });
    }
    if let Some(default_ref) = detect_default_base(root) {
        let on_clean_default = git_rev_parse(root, "HEAD") == git_rev_parse(root, default_ref)
            && !git_working_tree_dirty(root);
        if !on_clean_default {
            return Some(BurndownTarget {
                base_ref: default_ref.to_owned(),
                strict: false,
                historical_checkpoint: false,
            });
        }
        return detect_historical_checkpoint(root)
            .map(|base_ref| BurndownTarget {
                base_ref,
                strict: false,
                historical_checkpoint: true,
            })
            .or_else(|| {
                Some(BurndownTarget {
                    base_ref: default_ref.to_owned(),
                    strict: false,
                    historical_checkpoint: false,
                })
            });
    }
    detect_historical_checkpoint(root).map(|base_ref| BurndownTarget {
        base_ref,
        strict: false,
        historical_checkpoint: true,
    })
}

fn run_burndown(
    root: &Path,
    policy_source: &ResolvedPolicy,
    explicit_base: Option<&str>,
    selection: &SelectionOptions,
    current: &Diagnostics,
    checks: &mut Vec<Check>,
) -> Option<Burndown> {
    let target = select_burndown_target(root, explicit_base)?;
    diagnose_burndown(root, policy_source, &target, selection, current, checks)
}

fn run_maturation(
    root: &Path,
    policy_source: &ResolvedPolicy,
    adoption_commit: Option<&str>,
    burndown_commit: Option<&str>,
    selection: &SelectionOptions,
    current: &Diagnostics,
    checks: &mut Vec<Check>,
) -> Option<Burndown> {
    let adoption_sha = adoption_commit?;
    let head = git_rev_parse(root, "HEAD")?;
    if adoption_sha == head || burndown_commit == Some(adoption_sha) {
        return None;
    }
    let target = BurndownTarget {
        base_ref: adoption_sha.to_owned(),
        strict: false,
        historical_checkpoint: true,
    };
    let mut maturation =
        diagnose_burndown(root, policy_source, &target, selection, current, checks)?;
    maturation.base_ref = "adoption".into();
    Some(maturation)
}

fn seed_burn_rate_ledger(
    root: &Path,
    rule_pack: &str,
    diagnostics: &Diagnostics,
    burndown: Option<&Burndown>,
    maturation: Option<&Burndown>,
    adoption_commit: Option<&str>,
) {
    if let Some(base) = maturation.or(burndown)
        && !base.base_commit.is_empty()
    {
        let is_adoption = adoption_commit == Some(base.base_commit.as_str());
        let snapshot = crate::burn_rate::BurnRateSnapshot {
            commit: base.base_commit.clone(),
            commit_timestamp: git_commit_timestamp(root, &base.base_commit).unwrap_or(0),
            rule_pack: rule_pack.to_owned(),
            scope: crate::burn_rate::ledger_scope(root),
            score: base.base_score,
            scanned_files: base.base_files,
            blocking: base.base_blocking,
            review: base.base_review,
            ignored: base.base_ignored,
            is_adoption,
        };
        let _ = crate::burn_rate::record_snapshot(root, snapshot, is_adoption);
    }
    if !git_working_tree_dirty(root)
        && let Some(head) = git_rev_parse(root, "HEAD")
    {
        let snapshot = crate::burn_rate::BurnRateSnapshot {
            commit: head.clone(),
            commit_timestamp: git_commit_timestamp(root, "HEAD").unwrap_or(0),
            rule_pack: rule_pack.to_owned(),
            scope: crate::burn_rate::ledger_scope(root),
            score: diagnostics.score,
            scanned_files: diagnostics.scanned_files,
            blocking: diagnostics.blocking_findings,
            review: diagnostics.review_signals,
            ignored: diagnostics.ignored_findings,
            is_adoption: adoption_commit == Some(head.as_str()),
        };
        let _ = crate::burn_rate::record_snapshot(root, snapshot, true);
    }
}

fn diagnose_burndown(
    root: &Path,
    policy_source: &ResolvedPolicy,
    target: &BurndownTarget,
    selection: &SelectionOptions,
    current: &Diagnostics,
    checks: &mut Vec<Check>,
) -> Option<Burndown> {
    let reference = capture_base_reference(root, policy_source, &target.base_ref, selection);
    let reference = match reference {
        Ok(reference) => reference,
        Err(error) => {
            record_base_error(target.strict, error, checks);
            return None;
        }
    };
    let base_diagnostics = match reference.captured.as_ref() {
        Some(captured) => match analyze_base_snapshot(captured, &target.base_ref, selection) {
            Ok(diagnostics) => Some(diagnostics),
            Err(error) => {
                record_base_error(target.strict, error, checks);
                return None;
            }
        },
        None => None,
    };
    let (commits_elapsed, days_elapsed) = git_commit_distance(root, &reference.reference_commit);
    let mut burndown = burndown_between(
        &reference.reference_ref,
        &reference.reference_commit,
        base_diagnostics.as_ref(),
        current,
    );
    burndown.commits_elapsed = commits_elapsed;
    burndown.days_elapsed = days_elapsed;
    burndown.historical_checkpoint = target.historical_checkpoint;
    Some(burndown)
}

fn capture_base_reference(
    root: &Path,
    policy_source: &ResolvedPolicy,
    base_ref: &str,
    selection: &SelectionOptions,
) -> Result<crate::core::model::ReferenceSnapshot, String> {
    match policy_source {
        ResolvedPolicy::File(path) => {
            input::git_ref_for_working_tree(root, base_ref, path, selection)
        }
        ResolvedPolicy::BuiltIn { text, .. } => {
            input::git_ref_for_working_tree_with_policy_text(root, base_ref, text, selection)
        }
    }
}

fn analyze_base_snapshot(
    captured: &crate::core::model::CapturedInput,
    base_ref: &str,
    selection: &SelectionOptions,
) -> Result<Diagnostics, String> {
    let report = analyze_captured(captured)?;
    if let Some(first) = report.errors.first() {
        return Err(format!(
            "base {base_ref} has {} scan error(s); first: {}",
            report.errors.len(),
            first.message
        ));
    }
    Ok(diagnostics_from_report_with_selection(
        &report,
        CrapView::Comparable,
        selection,
    ))
}

fn record_base_error(strict: bool, error: String, checks: &mut Vec<Check>) {
    if strict {
        checks.push(check("base_ref", Status::Error, error));
    }
}

pub(crate) fn burndown_between(
    base_ref: &str,
    base_commit: &str,
    base: Option<&Diagnostics>,
    current: &Diagnostics,
) -> Burndown {
    let base_score = base.map_or(100, |diag| diag.score);
    let base_blocking = base.map_or(0, |diag| diag.blocking_findings);
    let base_review = base.map_or(0, |diag| diag.review_signals);
    let base_ignored = base.map_or(0, |diag| diag.ignored_findings);
    let smell_deltas = compute_smell_deltas(
        base.map_or(&[][..], |diag| diag.smells.as_slice()),
        &current.smells,
    );
    Burndown {
        base_ref: base_ref.into(),
        base_commit: base_commit.into(),
        commits_elapsed: 0,
        days_elapsed: 0,
        historical_checkpoint: false,
        base_score,
        current_score: current.score,
        score_delta: isize::from(current.score) - isize::from(base_score),
        base_blocking,
        current_blocking: current.blocking_findings,
        blocking_delta: current.blocking_findings.cast_signed() - base_blocking.cast_signed(),
        base_review,
        current_review: current.review_signals,
        review_delta: current.review_signals.cast_signed() - base_review.cast_signed(),
        base_ignored,
        current_ignored: current.ignored_findings,
        ignored_delta: current.ignored_findings.cast_signed() - base_ignored.cast_signed(),
        base_files: base.map_or(0, |diag| diag.scanned_files),
        current_files: current.scanned_files,
        smell_deltas,
    }
}

fn compute_smell_deltas(base: &[SmellDiagnostic], current: &[SmellDiagnostic]) -> Vec<SmellDelta> {
    let base_map: BTreeMap<&str, (usize, usize)> = base
        .iter()
        .map(|row| (row.smell.as_str(), (row.blocking, row.review)))
        .collect();
    let current_map: BTreeMap<&str, (usize, usize)> = current
        .iter()
        .map(|row| (row.smell.as_str(), (row.blocking, row.review)))
        .collect();
    let names: BTreeSet<&str> = base_map.keys().chain(current_map.keys()).copied().collect();
    let mut deltas: Vec<SmellDelta> = names
        .into_iter()
        .filter_map(|smell| {
            let (base_blocking, base_review) = base_map.get(smell).copied().unwrap_or((0, 0));
            let (current_blocking, current_review) =
                current_map.get(smell).copied().unwrap_or((0, 0));
            let blocking_delta = current_blocking.cast_signed() - base_blocking.cast_signed();
            let review_delta = current_review.cast_signed() - base_review.cast_signed();
            (blocking_delta != 0 || review_delta != 0).then(|| SmellDelta {
                smell: smell.into(),
                base_blocking,
                current_blocking,
                blocking_delta,
                base_review,
                current_review,
                review_delta,
            })
        })
        .collect();
    deltas.sort_by(|left, right| {
        left.blocking_delta
            .cmp(&right.blocking_delta)
            .then_with(|| left.review_delta.cmp(&right.review_delta))
            .then_with(|| left.smell.cmp(&right.smell))
    });
    deltas
}

fn diagnose_scan(captured: &CapturedInput, checks: &mut Vec<Check>) -> Option<Report> {
    match analyze_captured(captured) {
        Ok(report) => {
            if let Some(first) = report.errors.first() {
                checks.push(check(
                    "scan",
                    Status::Error,
                    format!(
                        "{} scan error(s); first: {}",
                        report.errors.len(),
                        first.message
                    ),
                ));
            }
            Some(report)
        }
        Err(error) => {
            checks.push(check("scan", Status::Error, error));
            None
        }
    }
}

fn in_scope_smell(result: &crate::report::SmellResult, selection: &SelectionOptions) -> bool {
    match result.state {
        crate::report::SmellState::Excluded => false,
        crate::report::SmellState::NotApplicable => {
            selection.is_default()
                || selection.includes_smell_metadata(&result.smell_id, &result.category)
        }
        _ => true,
    }
}

pub(crate) fn diagnostics_from_report_with_selection(
    report: &Report,
    view: CrapView,
    selection: &SelectionOptions,
) -> Diagnostics {
    let (hidden, shown): (Vec<&Finding>, Vec<&Finding>) = report
        .evidence
        .findings
        .iter()
        .partition(|finding| view.hides(finding));
    let estimated_crap_hidden = hidden
        .iter()
        .filter(|finding| CrapView::Measured.hides(finding))
        .count();
    let count = |keep: fn(&Finding) -> bool| shown.iter().filter(|finding| keep(finding)).count();
    let blocking_findings = count(|finding| finding.blocking);
    let ignored_findings = count(|finding| finding.status == "ignored_match");
    let review_signals =
        count(|finding| matches!(finding.status.as_str(), "indicator" | "reported_by_role"));
    let signals: Vec<_> = shown.into_iter().map(FindingSignal::from_finding).collect();
    let smells = summarize_smells(&signals);
    let scoped_results: Vec<_> = report
        .smell_results
        .iter()
        .filter(|result| in_scope_smell(result, selection))
        .collect();
    let categories = summarize_categories(&scoped_results, &smells);
    let hotspots = summarize_hotspots(&signals);
    let scanned_files = report.scanned_files.len();
    let score = health_score(scanned_files, blocking_findings, review_signals);
    let (total_smells, not_applicable_smells) = if selection.is_default() {
        (
            report.summary.total_smell_patterns,
            report.summary.not_applicable_smell_patterns,
        )
    } else {
        (
            scoped_results.len(),
            scoped_results
                .iter()
                .filter(|result| result.state == crate::report::SmellState::NotApplicable)
                .count(),
        )
    };
    Diagnostics {
        score,
        // A scan with errors skipped code, so no score can vouch for the whole tree.
        grade: if report.errors.is_empty() {
            health_grade(score)
        } else {
            INCOMPLETE_GRADE
        },
        scanned_files,
        blocking_findings,
        ignored_findings,
        review_signals,
        // Count the rows the smell table shows, so a hidden CRAP estimate is not counted.
        matched_smells: smells.len(),
        total_smells,
        not_applicable_smells,
        estimated_crap_hidden,
        categories,
        smells,
        hotspots,
    }
}

struct FindingSignal<'a> {
    smell: &'a str,
    category: &'a str,
    path: &'a str,
    blocking: bool,
    ignored: bool,
}

impl<'a> FindingSignal<'a> {
    fn from_finding(finding: &'a Finding) -> Self {
        Self {
            smell: &finding.smell,
            category: &finding.category,
            path: &finding.location.path,
            blocking: finding.blocking,
            ignored: finding.status == "ignored_match",
        }
    }
}

fn summarize_smells(signals: &[FindingSignal<'_>]) -> Vec<SmellDiagnostic> {
    let mut grouped: BTreeMap<(&str, &str), Vec<&FindingSignal<'_>>> = BTreeMap::new();
    for signal in signals {
        grouped
            .entry((signal.smell, signal.category))
            .or_default()
            .push(signal);
    }
    let mut rows: Vec<SmellDiagnostic> = grouped
        .into_iter()
        .map(|((smell, category), items)| SmellDiagnostic {
            smell: smell.into(),
            category: category.into(),
            blocking: items.iter().filter(|item| item.blocking).count(),
            ignored: items.iter().filter(|item| item.ignored).count(),
            review: items
                .iter()
                .filter(|item| !item.blocking && !item.ignored)
                .count(),
        })
        .collect();
    rows.sort_by(|left, right| {
        right
            .blocking
            .cmp(&left.blocking)
            .then_with(|| right.review.cmp(&left.review))
            .then_with(|| right.ignored.cmp(&left.ignored))
            .then_with(|| left.smell.cmp(&right.smell))
    });
    rows
}

fn ordered_category_keys<'a>(grouped: &BTreeMap<&'a str, Vec<&'a str>>) -> Vec<&'a str> {
    let mut ordered_keys: Vec<&str> = CATEGORY_ORDER
        .into_iter()
        .filter(|category| grouped.contains_key(category))
        .collect();
    for category in grouped.keys() {
        if !ordered_keys.contains(category) {
            ordered_keys.push(category);
        }
    }
    ordered_keys
}

fn summarize_categories(
    smell_results: &[&crate::report::SmellResult],
    active: &[SmellDiagnostic],
) -> Vec<CategorySummary> {
    let active_by_smell: BTreeMap<&str, &SmellDiagnostic> =
        active.iter().map(|row| (row.smell.as_str(), row)).collect();
    let mut grouped: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for result in smell_results
        .iter()
        .filter(|result| result.state != crate::report::SmellState::NotApplicable)
    {
        grouped
            .entry(result.category.as_str())
            .or_default()
            .push(result.smell.as_str());
    }
    ordered_category_keys(&grouped)
        .into_iter()
        .map(|category| build_category_summary(category, &grouped[category], &active_by_smell))
        .collect()
}

fn build_category_summary(
    category: &str,
    smell_names: &[&str],
    active_by_smell: &BTreeMap<&str, &SmellDiagnostic>,
) -> CategorySummary {
    let mut active_smells = 0;
    let mut blocking = 0;
    let mut review = 0;
    let mut clean_smells = Vec::new();
    for name in smell_names {
        if let Some(row) = active_by_smell.get(name) {
            active_smells += 1;
            blocking += row.blocking;
            review += row.review;
        } else {
            clean_smells.push((*name).to_owned());
        }
    }
    clean_smells.sort();
    CategorySummary {
        category: category.into(),
        active_smells,
        total_smells: smell_names.len(),
        blocking,
        review,
        clean_smells,
    }
}

fn summarize_hotspots(signals: &[FindingSignal<'_>]) -> Vec<HotspotFile> {
    let mut grouped: BTreeMap<&str, Vec<&FindingSignal<'_>>> = BTreeMap::new();
    for signal in signals.iter().filter(|signal| !signal.ignored) {
        grouped.entry(signal.path).or_default().push(signal);
    }
    let mut rows: Vec<HotspotFile> = grouped
        .into_iter()
        .map(|(path, items)| HotspotFile {
            path: path.into(),
            blocking: items.iter().filter(|item| item.blocking).count(),
            review: items.iter().filter(|item| !item.blocking).count(),
            is_test: crate::core::test_suite::conventional_test_path(path),
        })
        .collect();
    rows.sort_by(|left, right| {
        left.is_test
            .cmp(&right.is_test)
            .then_with(|| right.blocking.cmp(&left.blocking))
            .then_with(|| right.review.cmp(&left.review))
            .then_with(|| left.path.cmp(&right.path))
    });
    rows.truncate(HOTSPOT_LIMIT);
    rows
}

fn relative_policy_path(root: &Path, policy_path: &Path) -> String {
    let absolute = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let policy = absolute(policy_path);
    policy
        .strip_prefix(absolute(root))
        .unwrap_or(&policy)
        .to_string_lossy()
        .replace('\\', "/")
}

pub(crate) fn history_check(history: &History) -> Check {
    if history.shallow {
        check(
            "git_history",
            Status::Error,
            "shallow clone ends before the history window holds 200 source-changing commits; fetch full history (fetch-depth: 0)",
        )
    } else if !history.available {
        check(
            "git_history",
            Status::Error,
            "Git history is unavailable, so history rules and --base cannot complete",
        )
    } else {
        check(
            "git_history",
            Status::Ok,
            format!(
                "complete; read the latest {} source-changing commit(s) (window: {HISTORY_WINDOW})",
                history.commits.len()
            ),
        )
    }
}

pub(crate) fn suppression_check(parsed: &ParsedSuppressions) -> Check {
    if let Some(error) = parsed.errors.first() {
        return check(
            "suppressions",
            Status::Error,
            format!(
                "{} invalid directive(s); first at {}:{}: {}",
                parsed.errors.len(),
                error.location.path,
                error.location.line,
                error.message
            ),
        );
    }
    let mut per_rule = BTreeMap::<&str, usize>::new();
    for directive in &parsed.directives {
        *per_rule
            .entry(directive.suppression.rule_id.as_str())
            .or_default() += 1;
    }
    let breakdown = per_rule
        .iter()
        .map(|(rule, count)| format!("{rule}={count}"))
        .collect::<Vec<_>>()
        .join(", ");
    let detail = if breakdown.is_empty() {
        "0 directives".to_string()
    } else {
        format!("{} directive(s): {breakdown}", parsed.directives.len())
    };
    check(
        "suppressions",
        Status::Ok,
        format!("{detail}; `smells check` verifies unused directives"),
    )
}

pub(crate) fn agents_check(agents: Option<&str>) -> Check {
    match agents {
        Some(text) if !text.trim().is_empty() => {
            check("agents_contract", Status::Ok, "AGENTS.md present")
        }
        Some(_) => check("agents_contract", Status::Warn, "AGENTS.md is empty"),
        None => check(
            "agents_contract",
            Status::Warn,
            "AGENTS.md missing; agents have no shared review contract",
        ),
    }
}

pub(crate) fn claude_check(claude: Option<&str>) -> Check {
    match claude {
        None => check("claude_import", Status::Ok, "CLAUDE.md not present"),
        Some(text) if text.lines().any(|line| line.trim() == "@AGENTS.md") => {
            check("claude_import", Status::Ok, "CLAUDE.md imports @AGENTS.md")
        }
        Some(_) => check(
            "claude_import",
            Status::Warn,
            "CLAUDE.md does not import @AGENTS.md",
        ),
    }
}

pub(crate) fn codeowners_check(codeowners: Option<(&str, &str)>, policy_path: &str) -> Check {
    let Some((file, text)) = codeowners else {
        return check(
            "codeowners",
            Status::Warn,
            "no CODEOWNERS file; policy changes need no owner review",
        );
    };
    match code_owners(text, policy_path) {
        Some(owners) => check(
            "codeowners",
            Status::Ok,
            format!("{file} assigns {policy_path} to {owners}"),
        ),
        None => check(
            "codeowners",
            Status::Warn,
            format!("{file} assigns no owner to {policy_path}"),
        ),
    }
}

/// Owners of `path` under CODEOWNERS semantics: the last matching rule wins,
/// and a matching rule without owners leaves the path unowned.
pub(crate) fn code_owners(text: &str, path: &str) -> Option<String> {
    let mut owners = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let pattern = fields.next().unwrap_or_default();
        if owner_pattern_matches(pattern, path) {
            let listed = fields.collect::<Vec<_>>();
            owners = (!listed.is_empty()).then(|| listed.join(" "));
        }
    }
    owners
}

/// Gitignore-style matching for the CODEOWNERS subset: a leading or inner `/`
/// anchors at the root, a trailing `/` matches directories only, `*` stays
/// within one path segment and `**` crosses segments.
pub(crate) fn owner_pattern_matches(pattern: &str, path: &str) -> bool {
    let directory_only = pattern.ends_with('/');
    let trimmed = pattern.trim_end_matches('/');
    let anchored = trimmed.contains('/');
    let trimmed = trimmed.trim_start_matches('/');
    let segments: Vec<&str> = path.split('/').collect();
    let usable = segments.len() - usize::from(directory_only);
    if anchored {
        (1..=usable).any(|end| glob(trimmed.as_bytes(), segments[..end].join("/").as_bytes()))
    } else {
        segments[..usable]
            .iter()
            .any(|segment| glob(trimmed.as_bytes(), segment.as_bytes()))
    }
}

fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern {
        [] => text.is_empty(),
        [b'*', b'*', rest @ ..] => (0..=text.len()).any(|skip| glob(rest, &text[skip..])),
        [b'*', rest @ ..] => {
            let segment = text
                .iter()
                .position(|byte| *byte == b'/')
                .unwrap_or(text.len());
            (0..=segment).any(|skip| glob(rest, &text[skip..]))
        }
        [b'?', rest @ ..] => {
            text.first().is_some_and(|byte| *byte != b'/') && glob(rest, &text[1..])
        }
        [expected, rest @ ..] => text.first() == Some(expected) && glob(rest, &text[1..]),
    }
}

fn burndown_to_json(burndown: &Burndown) -> Value {
    json!({
        "base_ref": burndown.base_ref,
        "base_commit": burndown.base_commit,
        "commits_elapsed": burndown.commits_elapsed,
        "days_elapsed": burndown.days_elapsed,
        "historical_checkpoint": burndown.historical_checkpoint,
        "trend": burn_rate_trend(burndown),
        "base_score": burndown.base_score,
        "current_score": burndown.current_score,
        "score_delta": burndown.score_delta,
        "base_blocking": burndown.base_blocking,
        "current_blocking": burndown.current_blocking,
        "blocking_delta": burndown.blocking_delta,
        "blocking_percent_change": crate::burn_rate::percent_change(
            burndown.base_blocking,
            burndown.blocking_delta,
        ),
        "base_review": burndown.base_review,
        "current_review": burndown.current_review,
        "review_delta": burndown.review_delta,
        "review_percent_change": crate::burn_rate::percent_change(
            burndown.base_review,
            burndown.review_delta,
        ),
        "base_ignored": burndown.base_ignored,
        "current_ignored": burndown.current_ignored,
        "ignored_delta": burndown.ignored_delta,
        "base_files": burndown.base_files,
        "current_files": burndown.current_files,
        "smell_deltas": burndown
            .smell_deltas
            .iter()
            .map(|row| json!({
                "smell": row.smell,
                "base_blocking": row.base_blocking,
                "current_blocking": row.current_blocking,
                "blocking_delta": row.blocking_delta,
                "base_review": row.base_review,
                "current_review": row.current_review,
                "review_delta": row.review_delta,
            }))
            .collect::<Vec<_>>(),
    })
}
/// Exit 2 when any check would make a scan incomplete; warnings are advisory.
pub(crate) fn exit_code(checks: &[Check]) -> u8 {
    if checks.iter().any(|check| check.status == Status::Error) {
        2
    } else {
        0
    }
}

pub(crate) fn to_json(report: &DoctorReport) -> Value {
    let diagnostics = report.diagnostics.as_ref().map(|diagnostics| {
        json!({
            "score": diagnostics.score,
            "grade": diagnostics.grade,
            "scanned_files": diagnostics.scanned_files,
            "blocking_findings": diagnostics.blocking_findings,
            "ignored_findings": diagnostics.ignored_findings,
            "review_signals": diagnostics.review_signals,
            "matched_smells": diagnostics.matched_smells,
            "total_smells": diagnostics.total_smells,
            "not_applicable_smells": diagnostics.not_applicable_smells,
            "estimated_crap_hidden": diagnostics.estimated_crap_hidden,
            "categories": diagnostics
                .categories
                .iter()
                .map(|row| json!({
                    "category": row.category,
                    "active_smells": row.active_smells,
                    "total_smells": row.total_smells,
                    "blocking": row.blocking,
                    "review": row.review,
                    "clean_smells": row.clean_smells,
                }))
                .collect::<Vec<_>>(),
            "smells": diagnostics
                .smells
                .iter()
                .map(|row| json!({
                    "smell": row.smell,
                    "category": row.category,
                    "blocking": row.blocking,
                    "ignored": row.ignored,
                    "review": row.review,
                }))
                .collect::<Vec<_>>(),
            "hotspots": diagnostics
                .hotspots
                .iter()
                .map(|row| json!({
                    "path": row.path,
                    "blocking": row.blocking,
                    "review": row.review,
                    "is_test": row.is_test,
                }))
                .collect::<Vec<_>>(),
        })
    });
    let burndown = report.burndown.as_ref().map(burndown_to_json);
    let maturation = report.maturation.as_ref().map(burndown_to_json);
    let mut root = json!({
        "status": if exit_code(&report.checks) == 0 { "checks_passed" } else { "checks_failed" },
        "exit_code": exit_code(&report.checks),
        "checks": report
            .checks
            .iter()
            .map(|check| json!({"id": check.id, "status": check.status.label(), "detail": check.detail}))
            .collect::<Vec<_>>(),
        "diagnostics": diagnostics,
        "burndown": burndown,
        "maturation": maturation,
        "next_steps": report.next_steps,
    });
    if let Some(filter) = &report.filter
        && let Some(object) = root.as_object_mut()
    {
        object.insert("filter".into(), json!(filter));
    }
    root
}

#[derive(Clone, Copy)]
struct Palette {
    color: bool,
}

impl Palette {
    fn paint(self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    fn count(self, value: usize, width: usize, active_code: &str) -> String {
        let formatted = format!("{value:>width$}");
        let code = if value == 0 { "2" } else { active_code };
        self.paint(code, &formatted)
    }

    fn delta(self, value: isize, width: usize, higher_is_better: bool) -> String {
        let formatted = format!("{value:>+width$}");
        let code = delta_color(value, higher_is_better);
        self.paint(code, &formatted)
    }
}

fn delta_color(value: isize, higher_is_better: bool) -> &'static str {
    match (value.signum(), higher_is_better) {
        (0, _) => "2",
        (1, true) | (-1, false) => "32",
        _ => "31",
    }
}

fn score_color(score: u8) -> &'static str {
    if score >= 75 {
        "32"
    } else if score >= 50 {
        "33"
    } else {
        "31"
    }
}

fn status_badge(status: Status, palette: Palette) -> String {
    match status {
        Status::Ok => palette.paint("32", "✓"),
        Status::Warn => palette.paint("33", "!"),
        Status::Error => palette.paint("31", "✗"),
    }
}

fn health_bar(score: u8, palette: Palette) -> String {
    let filled = usize::from(score) / 5;
    let empty = 20 - filled;
    format!(
        "{}{}",
        palette.paint(score_color(score), &"█".repeat(filled)),
        palette.paint("2", &"░".repeat(empty))
    )
}

/// Word-wraps `text` to `width` characters, indenting continuation lines with `indent` spaces.
fn wrap_hanging(text: &str, width: usize, indent: usize) -> String {
    let limit = width.max(36);
    if text.len() <= limit {
        return text.to_string();
    }
    let pad = " ".repeat(indent);
    let mut out = String::with_capacity(text.len() + 32);
    let mut line_len = 0usize;
    for word in text.split_whitespace() {
        if line_len == 0 {
            out.push_str(word);
            line_len = word.len();
        } else if line_len + 1 + word.len() <= limit {
            out.push(' ');
            out.push_str(word);
            line_len += 1 + word.len();
        } else {
            out.push('\n');
            out.push_str(&pad);
            out.push_str(word);
            line_len = word.len();
        }
    }
    out
}

pub(crate) fn to_table(report: &DoctorReport, color: bool) -> String {
    let palette = Palette { color };
    let mut output = format!(
        "{}\n",
        palette.paint(
            "1;36",
            &format!("smells doctor v{}", env!("CARGO_PKG_VERSION"))
        ),
    );
    if let Some(filter) = &report.filter {
        let _ = writeln!(
            output,
            "{}",
            palette.paint("36", &format!("Filter: {filter}"))
        );
    }
    let _ = writeln!(output, "\n{}", palette.paint("1", "Setup & Governance"));
    let id_width = report
        .checks
        .iter()
        .map(|check| check.id.len())
        .max()
        .unwrap_or(0);
    let detail_indent = 6 + id_width;
    let detail_width = 96usize.saturating_sub(detail_indent);
    for check in &report.checks {
        let detail = if color {
            wrap_hanging(&check.detail, detail_width, detail_indent)
        } else {
            check.detail.clone()
        };
        let _ = writeln!(
            output,
            "  {} {:<id_width$}  {detail}",
            status_badge(check.status, palette),
            check.id,
        );
    }
    if let Some(diagnostics) = &report.diagnostics {
        append_diagnostics_table(&mut output, diagnostics, palette);
    }
    if let Some(burndown) = &report.burndown {
        let short_commit: String = burndown.base_commit.chars().take(7).collect();
        append_burndown_table(
            &mut output,
            &format!("Burndown since {} ({short_commit})", burndown.base_ref),
            burndown,
            palette,
        );
    }
    if let Some(maturation) = &report.maturation {
        let short_commit: String = maturation.base_commit.chars().take(7).collect();
        append_burndown_table(
            &mut output,
            &format!("Maturation since adoption ({short_commit})"),
            maturation,
            palette,
        );
    }
    append_next_steps(&mut output, &report.next_steps, palette);
    output
}

fn append_next_steps(output: &mut String, steps: &[String], palette: Palette) {
    if steps.is_empty() {
        return;
    }
    let _ = write!(output, "\n{}\n", palette.paint("1", "Next steps"));
    for (index, step) in steps.iter().enumerate() {
        let _ = writeln!(output, "  {}. {step}", index + 1);
    }
}

fn append_diagnostics_table(output: &mut String, diagnostics: &Diagnostics, palette: Palette) {
    let color = score_color(diagnostics.score);
    let score_label = format!("{}/100", diagnostics.score);
    let _ = write!(
        output,
        "\n{}\n  {}  {}  {}\n  {} files · {} blocking · {} ignored · {} review warnings{} · {}\n",
        palette.paint("1", "Codebase Health"),
        health_bar(diagnostics.score, palette),
        palette.paint(&format!("1;{color}"), &score_label),
        palette.paint(color, diagnostics.grade),
        diagnostics.scanned_files,
        palette.paint(
            if diagnostics.blocking_findings > 0 {
                "1;31"
            } else {
                "32"
            },
            &diagnostics.blocking_findings.to_string(),
        ),
        diagnostics.ignored_findings,
        palette.paint(
            if diagnostics.review_signals > 0 {
                "33"
            } else {
                "2"
            },
            &diagnostics.review_signals.to_string(),
        ),
        hidden_estimates_note(diagnostics.estimated_crap_hidden),
        smells_matched(diagnostics),
    );
    let (blocking_penalty, review_penalty) = health_score_penalties(
        diagnostics.scanned_files,
        diagnostics.blocking_findings,
        diagnostics.review_signals,
    );
    let _ = writeln!(
        output,
        "  {}",
        palette.paint(
            "2",
            &format!(
                "Score formula: 100 base - {blocking_penalty} blocking - {review_penalty} review (75+ Great, 50-74 Needs work, <50 Critical)"
            ),
        ),
    );
    append_categories_section(
        output,
        &diagnostics.categories,
        diagnostics.smells.is_empty(),
        palette,
    );
    append_smells_section(output, &diagnostics.smells, palette);
    append_hotspots_section(output, &diagnostics.hotspots, palette);
}

fn category_label(category: &str) -> &str {
    match category {
        "bloaters" => "Bloaters",
        "object-orientation-abusers" => "OO Abusers",
        "change-preventers" => "Change Preventers",
        "dispensables" => "Dispensables",
        "couplers" => "Couplers",
        other => other,
    }
}

fn category_clean_note(row: &CategorySummary, palette: Palette) -> String {
    if row.active_smells == 0 {
        return palette.paint("32", "all clean");
    }
    if row.clean_smells.is_empty() {
        return palette.paint("33", "0 clean");
    }
    palette.paint("2", &format!("clean: {}", row.clean_smells.join(", ")))
}

fn append_categories_section(
    output: &mut String,
    categories: &[CategorySummary],
    all_clean: bool,
    palette: Palette,
) {
    if categories.is_empty() {
        return;
    }
    let width = categories
        .iter()
        .map(|row| category_label(&row.category).len())
        .max()
        .unwrap_or(0);
    let _ = writeln!(
        output,
        "\n{}",
        palette.paint("1", "By Category (applicable smells)")
    );
    for row in categories {
        let label = category_label(&row.category);
        let ratio = format!("{}/{} active", row.active_smells, row.total_smells);
        let ratio_styled = if row.active_smells == 0 {
            palette.paint("32", &format!("{ratio:<11}"))
        } else {
            palette.paint("33", &format!("{ratio:<11}"))
        };
        let _ = writeln!(
            output,
            "  {label:<width$}  {ratio_styled}  {}",
            category_clean_note(row, palette)
        );
    }
    if all_clean {
        let _ = writeln!(
            output,
            "  {}",
            palette.paint("32", "All applicable smells are clean.")
        );
    }
}

/// Names the CRAP estimates the table hides, so the review count reconciles with
/// `smells check`, which reports them.
fn hidden_estimates_note(hidden: usize) -> String {
    if hidden == 0 {
        return String::new();
    }
    format!(" (+{hidden} hidden 0%-coverage CRAP estimates)")
}

fn smells_matched(diagnostics: &Diagnostics) -> String {
    let not_applicable = diagnostics.not_applicable_smells;
    if not_applicable == 0 {
        return format!(
            "{}/{} smells matched",
            diagnostics.matched_smells, diagnostics.total_smells
        );
    }
    format!(
        "{}/{} applicable smells matched ({not_applicable} not applicable)",
        diagnostics.matched_smells,
        diagnostics.total_smells.saturating_sub(not_applicable)
    )
}

fn append_smells_section(output: &mut String, smells: &[SmellDiagnostic], palette: Palette) {
    if smells.is_empty() {
        return;
    }
    let smell_width = smells
        .iter()
        .map(|row| row.smell.len())
        .max()
        .unwrap_or(0)
        .max("Smell".len());
    let category_width = smells
        .iter()
        .map(|row| row.category.len())
        .max()
        .unwrap_or(0)
        .max("Category".len());
    let _ = write!(
        output,
        "\n{}\n  {}\n",
        palette.paint("1", "Smells (hard blockers first)"),
        palette.paint(
            "2",
            &format!(
                "{:<smell_width$}  {:<category_width$}  {:>8}  {:>7}  {:>6}",
                "Smell", "Category", "Blocking", "Ignored", "Review"
            ),
        ),
    );
    for row in smells {
        let _ = writeln!(
            output,
            "  {:<smell_width$}  {:<category_width$}  {}  {}  {}",
            row.smell,
            palette.paint("2", &format!("{:<category_width$}", row.category)),
            palette.count(row.blocking, 8, "1;31"),
            palette.count(row.ignored, 7, "36"),
            palette.count(row.review, 6, "33"),
        );
    }
}

fn hotspot_display_name(row: &HotspotFile) -> String {
    if row.is_test {
        format!("{} (test)", row.path)
    } else {
        row.path.clone()
    }
}

fn append_hotspots_section(output: &mut String, hotspots: &[HotspotFile], palette: Palette) {
    if hotspots.is_empty() {
        return;
    }
    let names: Vec<String> = hotspots.iter().map(hotspot_display_name).collect();
    let file_width = names
        .iter()
        .map(String::len)
        .max()
        .unwrap_or(0)
        .max("File".len());
    let _ = write!(
        output,
        "\n{}\n  {}\n",
        palette.paint("1", "Top Hotspot Files"),
        palette.paint(
            "2",
            &format!(
                "{:<file_width$}  {:>8}  {:>6}",
                "File", "Blocking", "Review"
            ),
        ),
    );
    for (row, display_name) in hotspots.iter().zip(&names) {
        let _ = writeln!(
            output,
            "  {:<file_width$}  {}  {}",
            display_name,
            palette.count(row.blocking, 8, "1;31"),
            palette.count(row.review, 6, "33"),
        );
    }
}

pub(crate) fn burn_rate_trend(burndown: &Burndown) -> &'static str {
    crate::burn_rate::trend_label(burndown.blocking_delta, burndown.review_delta)
}

fn format_burn_rate_line(burndown: &Burndown, palette: Palette) -> String {
    let trend = burn_rate_trend(burndown);
    let trend_color = match trend {
        "Improving" => "32",
        "Growing debt" => "31",
        _ => "2",
    };
    let span = crate::burn_rate::format_span(burndown.commits_elapsed, burndown.days_elapsed);
    if burndown.blocking_delta == 0 && burndown.review_delta == 0 {
        return format!(
            "Trend: {} · no net smell change {span}",
            palette.paint(trend_color, trend)
        );
    }
    let blocking = crate::burn_rate::format_delta_with_percent(
        burndown.base_blocking,
        burndown.blocking_delta,
        "blockers",
    );
    let review = crate::burn_rate::format_delta_with_percent(
        burndown.base_review,
        burndown.review_delta,
        "review",
    );
    let pace = crate::burn_rate::format_pace_for_deltas(
        burndown.blocking_delta,
        burndown.current_blocking,
        burndown.review_delta,
        burndown.current_review,
        burndown.commits_elapsed,
        burndown.days_elapsed,
    );
    let pace_suffix = if pace.is_empty() {
        String::new()
    } else {
        format!(" · {pace}")
    };
    format!(
        "Trend: {} · {blocking}, {review} {span}{}{pace_suffix}",
        palette.paint(trend_color, trend),
        format_growth(burndown),
    )
}

/// ` · files 140 -> 610, blockers per 100 files 2.9 -> 3.1` when the codebase
/// changed size, so a total that grew with the code is not read as decay alone.
fn format_growth(burndown: &Burndown) -> String {
    if burndown.base_files == 0 || burndown.base_files == burndown.current_files {
        return String::new();
    }
    format!(
        " · files {} -> {}, blockers per 100 files {} -> {}",
        burndown.base_files,
        burndown.current_files,
        blocker_density(burndown.base_blocking, burndown.base_files),
        blocker_density(burndown.current_blocking, burndown.current_files),
    )
}

fn blocker_density(blocking: usize, files: usize) -> String {
    // Blockers per 100 files in tenths, rounded half-up: blocking * 1000 / files.
    let tenths = (blocking.saturating_mul(1000) + files / 2)
        .checked_div(files)
        .unwrap_or(0);
    crate::burn_rate::format_tenths(tenths)
}

fn append_burndown_bullets(output: &mut String, burndown: &Burndown, palette: Palette) {
    let bullet = palette.paint("2", "•");
    let trend = burn_rate_trend(burndown);
    let trend_color = match trend {
        "Improving" => "32",
        "Growing debt" => "31",
        _ => "2",
    };
    let span = crate::burn_rate::format_span(burndown.commits_elapsed, burndown.days_elapsed);
    let fmt_pct = |base: usize, delta: isize| match crate::burn_rate::percent_change(base, delta) {
        Some(pct) => format!("{delta:+}, {pct:+}%"),
        None => format!("{delta:+}"),
    };
    let _ = writeln!(
        output,
        "  {bullet} Score    {} -> {} ({})",
        burndown.base_score,
        burndown.current_score,
        palette.delta(burndown.score_delta, 0, true),
    );
    let _ = writeln!(
        output,
        "  {bullet} Blockers {} -> {} ({})",
        burndown.base_blocking,
        burndown.current_blocking,
        palette.paint(
            delta_color(burndown.blocking_delta, false),
            &fmt_pct(burndown.base_blocking, burndown.blocking_delta),
        ),
    );
    let _ = writeln!(
        output,
        "  {bullet} Review   {} -> {} ({})",
        burndown.base_review,
        burndown.current_review,
        palette.paint(
            delta_color(burndown.review_delta, false),
            &fmt_pct(burndown.base_review, burndown.review_delta),
        ),
    );
    if burndown.base_ignored > 0 || burndown.current_ignored > 0 {
        let _ = writeln!(
            output,
            "  {bullet} Ignored  {} -> {} ({})",
            burndown.base_ignored,
            burndown.current_ignored,
            palette.delta(burndown.ignored_delta, 0, false),
        );
    }
    if burndown.base_files > 0 && burndown.base_files != burndown.current_files {
        let _ = writeln!(
            output,
            "  {bullet} Files    {} -> {} (blockers/100 files: {} -> {})",
            burndown.base_files,
            burndown.current_files,
            blocker_density(burndown.base_blocking, burndown.base_files),
            blocker_density(burndown.current_blocking, burndown.current_files),
        );
    }
    let pace = crate::burn_rate::format_pace_for_deltas(
        burndown.blocking_delta,
        burndown.current_blocking,
        burndown.review_delta,
        burndown.current_review,
        burndown.commits_elapsed,
        burndown.days_elapsed,
    );
    let pace_suffix = if pace.is_empty() {
        String::new()
    } else {
        format!(" · {pace}")
    };
    let _ = writeln!(
        output,
        "  {bullet} Trend    {} · {span}{pace_suffix}",
        palette.paint(trend_color, trend),
    );
}

fn append_burndown_table(
    output: &mut String,
    heading: &str,
    burndown: &Burndown,
    palette: Palette,
) {
    let _ = writeln!(output, "\n{}", palette.paint("1", heading));
    if palette.color {
        append_burndown_bullets(output, burndown, palette);
    } else {
        let _ = write!(
            output,
            "  Score: {} -> {} ({}) · Blockers: {} -> {} ({}) · Review: {} -> {} ({}) · Ignored: {} -> {} ({})\n  {}\n",
            burndown.base_score,
            burndown.current_score,
            palette.delta(burndown.score_delta, 0, true),
            burndown.base_blocking,
            burndown.current_blocking,
            palette.delta(burndown.blocking_delta, 0, false),
            burndown.base_review,
            burndown.current_review,
            palette.delta(burndown.review_delta, 0, false),
            burndown.base_ignored,
            burndown.current_ignored,
            palette.delta(burndown.ignored_delta, 0, false),
            format_burn_rate_line(burndown, palette),
        );
    }
    if burndown.smell_deltas.is_empty() {
        return;
    }
    let smell_width = burndown
        .smell_deltas
        .iter()
        .map(|row| row.smell.len())
        .max()
        .unwrap_or(0)
        .max("Smell".len());
    let _ = writeln!(
        output,
        "  {}",
        palette.paint(
            "2",
            &format!(
                "{:<smell_width$}  {:>4}  {:>7}  {:>5}  {:>6}",
                "Smell", "Base", "Current", "Delta", "Review"
            ),
        ),
    );
    for row in &burndown.smell_deltas {
        let _ = writeln!(
            output,
            "  {:<smell_width$}  {:>4}  {:>7}  {}  {}",
            row.smell,
            row.base_blocking,
            row.current_blocking,
            palette.delta(row.blocking_delta, 5, false),
            palette.delta(row.review_delta, 6, false),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{core::model::HistoryCommit, policy};

    fn suppressions_in(source: &str) -> ParsedSuppressions {
        let files = BTreeMap::from([("src/lib.rs".to_string(), source.to_string())]);
        suppressions::parse(&files, &policy::registry("rust-v1").unwrap())
    }

    #[test]
    fn coverage_hint_names_each_language_lcov_command() {
        assert_eq!(
            coverage_hint("python"),
            "pytest --cov --cov-report=lcov:lcov.info"
        );
        assert_eq!(
            coverage_hint("typescript"),
            "vitest run --coverage --coverage.reporter=lcov"
        );
        assert_eq!(
            coverage_hint("rust"),
            "cargo llvm-cov --lcov --output-path lcov.info"
        );
    }

    #[test]
    fn history_is_healthy_only_when_complete_and_unshallow() {
        let commit = |id: &str| HistoryCommit {
            id: id.into(),
            root: false,
            subject: String::new(),
            files: vec!["src/lib.rs".into()],
        };
        let complete = History {
            available: true,
            shallow: false,
            commits: vec![commit("a"), commit("b")],
        };
        assert_eq!(
            history_check(&complete),
            check(
                "git_history",
                Status::Ok,
                "complete; read the latest 2 source-changing commit(s) (window: 200)"
            )
        );
        let shallow = History {
            shallow: true,
            ..complete
        };
        let shallow = history_check(&shallow);
        assert_eq!(shallow.status, Status::Error);
        assert!(
            shallow.detail.contains("fetch-depth: 0"),
            "{}",
            shallow.detail
        );
        let missing = history_check(&History::default());
        assert_eq!(missing.status, Status::Error);
        assert!(missing.detail.contains("unavailable"), "{}", missing.detail);
    }

    #[test]
    fn suppressions_are_counted_per_rule_and_invalid_directives_fail_closed() {
        let parsed = suppressions_in(
            "// smells: ignore[rust.function_arguments] -- adapter contract\nfn a(_: u8) {}\n\
             // smells: ignore[rust.function_arguments] -- adapter contract\nfn b(_: u8) {}\n\
             // smells: ignore[rust.type_fields] -- serialized layout\nstruct C;\n",
        );
        assert_eq!(
            suppression_check(&parsed).detail,
            "3 directive(s): rust.function_arguments=2, rust.type_fields=1; \
             `smells check` verifies unused directives"
        );
        assert_eq!(suppression_check(&parsed).status, Status::Ok);
        assert_eq!(
            suppression_check(&suppressions_in("fn a() {}\n")).detail,
            "0 directives; `smells check` verifies unused directives"
        );
        let invalid = suppression_check(&suppressions_in(
            "fn a() {}\n// smells: ignore[rust.function_arguments]\nfn b() {}\n",
        ));
        assert_eq!(invalid.status, Status::Error);
        assert!(
            invalid
                .detail
                .starts_with("1 invalid directive(s); first at src/lib.rs:2: "),
            "{}",
            invalid.detail
        );
    }

    #[test]
    fn agent_contracts_warn_when_missing_empty_or_not_imported() {
        assert_eq!(agents_check(Some("# Rules\n")).status, Status::Ok);
        assert_eq!(agents_check(Some(" \n")).status, Status::Warn);
        assert_eq!(agents_check(None).status, Status::Warn);
        assert_eq!(claude_check(None).status, Status::Ok);
        assert_eq!(
            claude_check(Some("# Claude\n @AGENTS.md \n")).status,
            Status::Ok
        );
        assert_eq!(
            claude_check(Some("see @AGENTS.md first\n")).status,
            Status::Warn
        );
        assert_eq!(claude_check(Some("")).status, Status::Warn);
    }

    #[test]
    fn codeowners_use_the_last_matching_rule_and_allow_explicit_unowning() {
        let text = "# owners\n\n* @all\n*quality-policy.json @quality @lead\nlegacy/ \n";
        assert_eq!(
            code_owners(text, "quality-policy.json").as_deref(),
            Some("@quality @lead")
        );
        assert_eq!(code_owners(text, "src/lib.rs").as_deref(), Some("@all"));
        assert_eq!(code_owners(text, "legacy/quality-policy.json"), None);
        assert_eq!(code_owners("# * @all\n", "a.rs"), None);
        assert_eq!(
            code_owners("*.json @owners\n\n#policy.json\n", "#policy.json").as_deref(),
            Some("@owners")
        );
        assert_eq!(
            codeowners_check(Some(("CODEOWNERS", text)), "quality-policy.json"),
            check(
                "codeowners",
                Status::Ok,
                "CODEOWNERS assigns quality-policy.json to @quality @lead"
            )
        );
        assert_eq!(
            codeowners_check(Some(("CODEOWNERS", text)), "legacy/quality-policy.json"),
            check(
                "codeowners",
                Status::Warn,
                "CODEOWNERS assigns no owner to legacy/quality-policy.json"
            )
        );
        assert_eq!(
            codeowners_check(None, "quality-policy.json").status,
            Status::Warn
        );
    }

    #[test]
    fn summary_counts_name_hidden_estimates_and_inapplicable_smells() {
        assert_eq!(hidden_estimates_note(0), "");
        assert_eq!(
            hidden_estimates_note(3),
            " (+3 hidden 0%-coverage CRAP estimates)"
        );
        let mut diagnostics = Diagnostics {
            score: 90,
            grade: "Great",
            scanned_files: 1,
            blocking_findings: 0,
            ignored_findings: 0,
            review_signals: 0,
            matched_smells: 21,
            total_smells: 23,
            not_applicable_smells: 0,
            estimated_crap_hidden: 0,
            categories: Vec::new(),
            smells: Vec::new(),
            hotspots: Vec::new(),
        };
        assert_eq!(smells_matched(&diagnostics), "21/23 smells matched");
        diagnostics.not_applicable_smells = 2;
        assert_eq!(
            smells_matched(&diagnostics),
            "21/21 applicable smells matched (2 not applicable)"
        );
    }

    #[test]
    fn workflow_checks_warn_about_unignored_artifacts_and_missing_hooks() {
        let ignored = ["smells-findings.log".to_owned()];
        assert_eq!(
            artifacts_check(&ignored),
            check(
                "gitignore",
                Status::Warn,
                "smells-report.json not ignored; run `smells init` or add it to .gitignore so scan output is never committed"
            )
        );
        let all = GENERATED_ARTIFACTS.map(str::to_owned);
        assert_eq!(artifacts_check(&all).status, Status::Ok);
        let hook = |text: &str| vec![(".git/hooks/pre-commit".to_owned(), text.to_owned())];
        assert_eq!(
            pre_commit_check(&hook("exec smells check --staged\n")),
            check(
                "pre_commit_hook",
                Status::Ok,
                ".git/hooks/pre-commit runs smells"
            )
        );
        assert_eq!(pre_commit_check(&hook("cargo fmt\n")).status, Status::Warn);
        assert_eq!(pre_commit_check(&[]).status, Status::Warn);
    }

    #[test]
    fn owner_patterns_follow_gitignore_anchoring_and_globs() {
        let cases = [
            ("*", "any/path.rs", true),
            ("*quality-policy.json", "quality-policy.json", true),
            (
                "*quality-policy.json",
                "config/python-quality-policy.json",
                true,
            ),
            ("*quality-policy.json", "quality-policy.json.bak", false),
            ("AGENTS.md", "nested/AGENTS.md", true),
            ("src", "src/lib.rs", true),
            ("/quality-policy.json", "quality-policy.json", true),
            ("/quality-policy.json", "config/quality-policy.json", false),
            ("config/", "config/policy.json", true),
            ("config/", "config", false),
            ("/config/*.json", "config/policy.json", true),
            ("/config/*.json", "config/nested/policy.json", false),
            ("docs/**", "docs/a/b.md", true),
            ("/docs/**/b.md", "docs/a/c/b.md", true),
            ("?.md", "a.md", true),
            ("?.md", "ab.md", false),
            ("/x?y", "x/y", false),
            ("/x?y", "xzy", true),
        ];
        for (pattern, path, expected) in cases {
            assert_eq!(
                owner_pattern_matches(pattern, path),
                expected,
                "{pattern} vs {path}"
            );
        }
    }

    #[test]
    fn printed_paths_are_quoted_only_when_the_shell_would_split_them() {
        assert_eq!(
            shell_word("app/quality-policy.json"),
            "app/quality-policy.json"
        );
        assert_eq!(shell_word(r"C:\repo\app"), r"C:\repo\app");
        assert_eq!(shell_word("my app"), "'my app'");
        assert_eq!(shell_word("it's"), r"'it'\''s'");
        assert_eq!(shell_word("$HOME"), "'$HOME'");
        assert_eq!(shell_word(""), "''");
    }

    #[test]
    fn policy_paths_are_reported_relative_to_the_source_root() {
        assert_eq!(
            relative_policy_path(Path::new("."), Path::new("examples/quality-policy.json")),
            "examples/quality-policy.json"
        );
        assert_eq!(
            relative_policy_path(Path::new("."), Path::new("missing/policy.json")),
            "missing/policy.json"
        );
    }

    #[test]
    fn any_error_makes_the_doctor_unhealthy_while_warnings_stay_advisory() {
        let warned = DoctorReport {
            checks: vec![
                check("a", Status::Ok, "fine"),
                check("b", Status::Warn, "gap"),
            ],
            ..DoctorReport::default()
        };
        assert_eq!(exit_code(&warned.checks), 0);
        assert_eq!(
            to_json(&warned),
            json!({
                "status": "checks_passed",
                "exit_code": 0,
                "checks": [
                    {"id": "a", "status": "ok", "detail": "fine"},
                    {"id": "b", "status": "warn", "detail": "gap"},
                ],
                "diagnostics": null,
                "burndown": null,
                "maturation": null,
                "next_steps": [],
            })
        );
        assert_eq!(
            to_table(&warned, false),
            format!(
                "smells doctor v{}\n\nSetup & Governance\n  ✓ a  fine\n  ! b  gap\n",
                env!("CARGO_PKG_VERSION")
            )
        );
        let colored = to_table(&warned, true);
        assert!(colored.contains("\x1b[32m✓\x1b[0m"), "{colored}");
        assert!(colored.contains("\x1b[33m!\x1b[0m"), "{colored}");
        let failed = DoctorReport {
            checks: vec![check("c", Status::Error, "broken")],
            ..DoctorReport::default()
        };
        assert_eq!(exit_code(&failed.checks), 2);
        assert_eq!(to_json(&failed)["status"], "checks_failed");
        assert_eq!(to_json(&failed)["checks"][0]["status"], "error");
        assert!(to_table(&failed, true).contains("\x1b[31m✗\x1b[0m"));
    }

    #[test]
    fn health_score_and_grade_cover_every_band_and_cap() {
        assert_eq!(health_score(0, 0, 0), 100);
        assert_eq!(health_grade(100), "Great");
        assert_eq!(health_score(10, 0, 20), 90);
        assert_eq!(health_score(1, 0, 30), 85);
        assert_eq!(health_score(1, 1, 0), 90);
        assert_eq!(health_score(10, 0, 50), 75);
        assert_eq!(health_grade(75), "Great");
        // One blocking finding always costs a point, however large the codebase.
        assert_eq!(health_score(1000, 1, 0), 99);
        // The same density scores the same at any size.
        assert_eq!(health_score(1000, 100, 0), 90);
        assert_eq!(health_score(100, 10, 0), 90);
        assert_eq!(health_score(100, 26, 0), 74);
        assert_eq!(health_grade(74), "Needs work");
        assert_eq!(health_score(100, 50, 0), 50);
        assert_eq!(health_grade(50), "Needs work");
        assert_eq!(health_score(100, 50, 20), 49);
        assert_eq!(health_grade(49), "Critical");
        assert_eq!(health_score(1, 10, 60), 0);
        assert_eq!(health_grade(0), "Critical");
        assert_eq!(score_color(75), "32");
        assert_eq!(score_color(50), "33");
        assert_eq!(score_color(49), "31");
        assert_eq!(delta_color(0, true), "2");
        assert_eq!(delta_color(0, false), "2");
        assert_eq!(delta_color(2, true), "32");
        assert_eq!(delta_color(-2, true), "31");
        assert_eq!(delta_color(-2, false), "32");
        assert_eq!(delta_color(2, false), "31");
        let palette = Palette { color: true };
        assert_eq!(palette.count(0, 3, "31"), "\x1b[2m  0\x1b[0m");
        assert_eq!(palette.count(2, 3, "31"), "\x1b[31m  2\x1b[0m");
    }

    #[test]
    fn diagnostics_render_compact_smell_and_hotspot_tables_in_priority_order() {
        let report = DoctorReport {
            filter: None,
            checks: vec![check("policy", Status::Ok, "ok")],
            diagnostics: Some(Diagnostics {
                score: 80,
                grade: "Great",
                scanned_files: 6,
                blocking_findings: 2,
                ignored_findings: 1,
                review_signals: 4,
                matched_smells: 2,
                total_smells: 23,
                not_applicable_smells: 0,
                estimated_crap_hidden: 0,
                categories: Vec::new(),
                smells: vec![
                    SmellDiagnostic {
                        smell: "Dead Code".into(),
                        category: "dispensables".into(),
                        blocking: 2,
                        ignored: 0,
                        review: 0,
                    },
                    SmellDiagnostic {
                        smell: "Data Class".into(),
                        category: "dispensables".into(),
                        blocking: 0,
                        ignored: 1,
                        review: 4,
                    },
                ],
                hotspots: vec![HotspotFile {
                    path: "src/lib.rs".into(),
                    blocking: 2,
                    review: 4,
                    is_test: false,
                }],
            }),
            burndown: None,
            maturation: None,
            next_steps: Vec::new(),
        };
        let table = to_table(&report, false);
        assert!(
            table.contains("Codebase Health\n  ████████████████░░░░  80/100  Great\n"),
            "{table}"
        );
        assert!(
            table.contains(
                "6 files · 2 blocking · 1 ignored · 4 review warnings · 2/23 smells matched"
            ),
            "{table}"
        );
        assert!(
            table.contains("Dead Code   dispensables         2        0       0\n"),
            "{table}"
        );
        assert!(
            table.contains("Data Class  dispensables         0        1       4\n"),
            "{table}"
        );
        assert!(table.contains("Top Hotspot Files\n  File        Blocking  Review\n  src/lib.rs         2       4\n"), "{table}");
        assert!(to_table(&report, true).contains("\x1b[1;32m80/100\x1b[0m"));

        let json = to_json(&report);
        assert_eq!(json["diagnostics"]["score"], 80);
        assert_eq!(json["diagnostics"]["grade"], "Great");
        assert_eq!(json["diagnostics"]["scanned_files"], 6);
        assert_eq!(json["diagnostics"]["blocking_findings"], 2);
        assert_eq!(json["diagnostics"]["ignored_findings"], 1);
        assert_eq!(json["diagnostics"]["review_signals"], 4);
        assert_eq!(json["diagnostics"]["matched_smells"], 2);
        assert_eq!(json["diagnostics"]["total_smells"], 23);
        assert_eq!(json["diagnostics"]["smells"][0]["smell"], "Dead Code");
        assert_eq!(json["diagnostics"]["hotspots"][0]["path"], "src/lib.rs");
    }

    #[test]
    fn clean_diagnostics_omit_smell_and_hotspot_tables() {
        let clean = DoctorReport {
            filter: None,
            checks: vec![check("policy", Status::Ok, "ok")],
            diagnostics: Some(Diagnostics {
                score: 100,
                grade: "Great",
                scanned_files: 1,
                blocking_findings: 0,
                ignored_findings: 0,
                review_signals: 0,
                matched_smells: 0,
                total_smells: 23,
                not_applicable_smells: 0,
                estimated_crap_hidden: 0,
                categories: Vec::new(),
                smells: Vec::new(),
                hotspots: Vec::new(),
            }),
            burndown: None,
            maturation: None,
            next_steps: Vec::new(),
        };
        let clean_table = to_table(&clean, false);
        assert!(
            clean_table.contains("████████████████████  100/100  Great"),
            "{clean_table}"
        );
        assert!(!clean_table.contains("Smells (hard blockers first)"));
        assert!(!clean_table.contains("Top Hotspot Files"));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one fixture walks the full burndown table and its JSON"
    )]
    fn burndown_between_tracks_improvements_regressions_and_table_json_output() {
        let base = Diagnostics {
            score: 54,
            grade: "Needs work",
            scanned_files: 2,
            blocking_findings: 4,
            ignored_findings: 2,
            review_signals: 12,
            matched_smells: 4,
            total_smells: 23,
            not_applicable_smells: 0,
            estimated_crap_hidden: 0,
            categories: Vec::new(),
            smells: vec![
                SmellDiagnostic {
                    smell: "Long Method".into(),
                    category: "bloaters".into(),
                    blocking: 3,
                    ignored: 0,
                    review: 5,
                },
                SmellDiagnostic {
                    smell: "Dead Code".into(),
                    category: "dispensables".into(),
                    blocking: 1,
                    ignored: 0,
                    review: 0,
                },
                SmellDiagnostic {
                    smell: "Data Class".into(),
                    category: "dispensables".into(),
                    blocking: 0,
                    ignored: 0,
                    review: 2,
                },
                SmellDiagnostic {
                    smell: "Comments".into(),
                    category: "dispensables".into(),
                    blocking: 0,
                    ignored: 2,
                    review: 5,
                },
            ],
            hotspots: Vec::new(),
        };
        let current = Diagnostics {
            score: 87,
            grade: "Great",
            scanned_files: 2,
            blocking_findings: 1,
            ignored_findings: 1,
            review_signals: 7,
            matched_smells: 2,
            total_smells: 23,
            not_applicable_smells: 0,
            estimated_crap_hidden: 0,
            categories: Vec::new(),
            smells: vec![
                SmellDiagnostic {
                    smell: "Long Method".into(),
                    category: "bloaters".into(),
                    blocking: 1,
                    ignored: 0,
                    review: 2,
                },
                SmellDiagnostic {
                    smell: "Comments".into(),
                    category: "dispensables".into(),
                    blocking: 0,
                    ignored: 1,
                    review: 5,
                },
            ],
            hotspots: Vec::new(),
        };
        let burndown = burndown_between("v0.6.0", "04c02b49999", Some(&base), &current);
        assert_eq!(burndown.base_score, 54);
        assert_eq!(burndown.current_score, 87);
        assert_eq!(burndown.score_delta, 33);
        assert_eq!(burndown.blocking_delta, -3);
        assert_eq!(burndown.review_delta, -5);
        assert_eq!(burndown.ignored_delta, -1);
        assert_eq!(burndown.smell_deltas.len(), 3);
        assert_eq!(burndown.smell_deltas[0].smell, "Long Method");
        assert_eq!(burndown.smell_deltas[0].blocking_delta, -2);
        assert_eq!(burndown.smell_deltas[0].review_delta, -3);
        assert_eq!(burndown.smell_deltas[1].smell, "Dead Code");
        assert_eq!(burndown.smell_deltas[1].blocking_delta, -1);
        assert_eq!(burndown.smell_deltas[2].smell, "Data Class");
        assert_eq!(burndown.smell_deltas[2].blocking_delta, 0);
        assert_eq!(burndown.smell_deltas[2].review_delta, -2);

        let report = DoctorReport {
            checks: vec![check("policy", Status::Ok, "ok")],
            diagnostics: Some(current),
            burndown: Some(burndown),
            ..DoctorReport::default()
        };
        let table = to_table(&report, false);
        assert!(
            table.contains("Burndown since v0.6.0 (04c02b4)\n"),
            "{table}"
        );
        assert!(
            table.contains(
                "Score: 54 -> 87 (+33) · Blockers: 4 -> 1 (-3) · Review: 12 -> 7 (-5) · Ignored: 2 -> 1 (-1)\n"
            ),
            "{table}"
        );
        assert!(
            table.contains("Long Method     3        1     -2      -3\n"),
            "{table}"
        );
        assert!(
            table.contains("Dead Code       1        0     -1      +0\n"),
            "{table}"
        );
        assert!(
            table.contains("Data Class      0        0     +0      -2\n"),
            "{table}"
        );
        assert!(!table.contains("Comments        0        0"));
        assert!(to_table(&report, true).contains("\x1b[32m+33\x1b[0m"));

        let json = to_json(&report);
        assert_eq!(json["burndown"]["base_ref"], "v0.6.0");
        assert_eq!(json["burndown"]["score_delta"], 33);
        assert_eq!(json["burndown"]["blocking_delta"], -3);
        assert_eq!(json["burndown"]["ignored_delta"], -1);
        assert_eq!(json["burndown"]["smell_deltas"][0]["smell"], "Long Method");

        // When base has no files yet (None), current findings appear as positive deltas.
        let from_empty = burndown_between(
            "HEAD~1",
            "1111111",
            None,
            report.diagnostics.as_ref().unwrap(),
        );
        assert_eq!(from_empty.base_score, 100);
        assert_eq!(from_empty.score_delta, -13);
        assert_eq!(from_empty.base_blocking, 0);
        assert_eq!(from_empty.blocking_delta, 1);
    }

    #[test]
    fn summarize_smells_and_hotspots_order_blockers_before_reviews_and_cap_hotspots() {
        let make = |smell: &'static str, path: &'static str, blocking: bool, ignored: bool| {
            FindingSignal {
                smell,
                category: "dispensables",
                path,
                blocking,
                ignored,
            }
        };
        let findings = vec![
            make("Data Class", "src/a.rs", false, false),
            make("Data Class", "src/a.rs", false, false),
            make("Data Class", "src/b.rs", false, true),
            make("Dead Code", "src/c.rs", true, false),
            make("Comments", "src/d.rs", false, false),
            make("Comments", "src/e.rs", false, false),
            make("Comments", "src/f.rs", false, false),
            make("Comments", "src/g.rs", false, false),
        ];
        let smells = summarize_smells(&findings);
        assert_eq!(smells[0].smell, "Dead Code");
        assert_eq!(smells[0].blocking, 1);
        assert_eq!(smells[1].smell, "Comments");
        assert_eq!(smells[1].review, 4);
        assert_eq!(smells[2].smell, "Data Class");
        assert_eq!(smells[2].ignored, 1);
        assert_eq!(smells[2].review, 2);

        let hotspots = summarize_hotspots(&findings);
        assert_eq!(hotspots.len(), HOTSPOT_LIMIT);
        assert_eq!(hotspots[0].path, "src/c.rs");
        assert_eq!(hotspots[0].blocking, 1);
        assert_eq!(hotspots[1].path, "src/a.rs");
        assert_eq!(hotspots[1].review, 2);
        assert!(!hotspots.iter().any(|row| row.path == "src/b.rs"));
    }

    #[test]
    fn measured_coverage_detail_names_estimates_in_uncovered_files() {
        assert_eq!(
            measured_coverage_detail("lcov.info", 48, 0),
            "lcov.info covers 48 scanned file(s); CRAP scores use measured line coverage"
        );
        assert_eq!(
            measured_coverage_detail("lcov.info", 48, 104),
            "lcov.info covers 48 scanned file(s); CRAP scores use measured line coverage; hid 104 non-blocking CRAP estimate(s) in files it does not cover, which `smells check` still reports"
        );
    }

    #[test]
    fn policy_language_follows_the_policy_doctor_resolves() {
        let dir =
            std::env::temp_dir().join(format!("smells-doctor-language-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // A maturin crate has both manifests, so only its policy names the language.
        fs::write(dir.join("Cargo.toml"), "").unwrap();
        fs::write(dir.join("pyproject.toml"), "").unwrap();
        assert_eq!(policy_language(&dir, None), None);
        fs::write(dir.join("quality-policy.json"), RUST_STARTER_POLICY).unwrap();
        assert_eq!(policy_language(&dir, None).as_deref(), Some("rust"));
        let python = dir.join("python.json");
        fs::write(&python, PYTHON_STARTER_POLICY).unwrap();
        assert_eq!(
            policy_language(&dir, Some(&python)).as_deref(),
            Some("python")
        );
        fs::write(&python, "not json").unwrap();
        assert_eq!(policy_language(&dir, Some(&python)), None);
        assert_eq!(policy_language(&dir, Some(&dir.join("missing.json"))), None);
        let starter = dir.join("starter");
        fs::create_dir_all(&starter).unwrap();
        fs::write(starter.join("package.json"), "{}").unwrap();
        assert_eq!(
            policy_language(&starter, None).as_deref(),
            Some("typescript")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn infer_starter_policy_and_record_base_error_handle_all_manifest_combinations() {
        let base_dir =
            std::env::temp_dir().join(format!("smells-doctor-infer-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base_dir);
        fs::create_dir_all(&base_dir).unwrap();

        assert!(
            infer_starter_policy(&base_dir)
                .err()
                .unwrap()
                .contains("language could not be inferred")
        );

        for (manifest, expected_pack) in [
            ("Cargo.toml", "rust-v1"),
            ("pyproject.toml", "python-v1"),
            ("package.json", "typescript-v1"),
        ] {
            let dir = base_dir.join(expected_pack);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(manifest), "").unwrap();
            match infer_starter_policy(&dir) {
                Ok(ResolvedPolicy::BuiltIn { rule_pack, .. }) => {
                    assert_eq!(rule_pack, expected_pack);
                }
                _ => panic!("expected built-in {expected_pack}"),
            }
        }

        let multi = base_dir.join("multi");
        fs::create_dir_all(&multi).unwrap();
        fs::write(multi.join("Cargo.toml"), "").unwrap();
        fs::write(multi.join("package.json"), "").unwrap();
        assert!(
            infer_starter_policy(&multi)
                .err()
                .unwrap()
                .contains("multiple language manifests")
        );

        let custom = base_dir.join("custom");
        fs::create_dir_all(custom.join(".github")).unwrap();
        fs::write(custom.join("custom-policy.json"), "{}").unwrap();
        fs::write(
            custom.join(".github/CODEOWNERS"),
            "/custom-policy.json @team\n",
        )
        .unwrap();
        let report = diagnose(
            &custom,
            Some(&custom.join("custom-policy.json")),
            None,
            None,
        );
        let codeowners = report
            .checks
            .iter()
            .find(|entry| entry.id == "codeowners")
            .unwrap();
        assert_eq!(codeowners.status, Status::Ok);
        assert!(codeowners.detail.contains("custom-policy.json"));
        let _ = fs::remove_dir_all(&base_dir);

        let mut checks = Vec::new();
        record_base_error(false, "ignored".into(), &mut checks);
        assert!(checks.is_empty());
        record_base_error(true, "bad ref".into(), &mut checks);
        assert_eq!(checks, vec![check("base_ref", Status::Error, "bad ref")]);
    }

    #[test]
    fn governance_checks_search_up_to_the_repository_root() {
        let base_dir =
            std::env::temp_dir().join(format!("smells-doctor-governance-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base_dir);
        let repository = base_dir.join("repo");
        let backend = repository.join("backend");
        fs::create_dir_all(backend.join("src")).unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&repository)
            .status()
            .unwrap();
        assert!(init.success());
        fs::write(base_dir.join("CLAUDE.md"), "outside the repository\n").unwrap();
        fs::write(repository.join("AGENTS.md"), "# Rules\n").unwrap();
        fs::write(
            repository.join("CODEOWNERS"),
            "/backend/quality-policy.json @team\n",
        )
        .unwrap();
        fs::write(backend.join("CODEOWNERS"), "* @nobody\n").unwrap();
        let mut checks = Vec::new();
        append_governance_checks(&backend, &backend.join("quality-policy.json"), &mut checks);
        let details: Vec<_> = checks.iter().map(|check| check.detail.as_str()).collect();
        assert_eq!(
            details,
            [
                "AGENTS.md present",
                "CLAUDE.md not present",
                "CODEOWNERS assigns backend/quality-policy.json to @team",
                "smells-findings.log and smells-report.json not ignored; run `smells init` or add them to .gitignore so scan output is never committed",
                "no pre-commit hook runs smells; run `smells init --hook` to install `smells check --staged --base HEAD`",
            ]
        );
        fs::write(
            repository.join(".gitignore"),
            "smells-findings.log\nsmells-report.json\n",
        )
        .unwrap();
        fs::write(
            repository.join(".pre-commit-config.yaml"),
            "entry: smells check --staged --base HEAD\n",
        )
        .unwrap();
        let mut checks = Vec::new();
        append_governance_checks(&backend, &backend.join("quality-policy.json"), &mut checks);
        assert!(checks[3..].iter().all(|check| check.status == Status::Ok));
        assert_eq!(checks[4].detail, ".pre-commit-config.yaml runs smells");
        fs::remove_file(repository.join(".pre-commit-config.yaml")).unwrap();
        fs::write(
            repository.join(".git/hooks/pre-commit"),
            "exec make pre-commit\n",
        )
        .unwrap();
        fs::write(repository.join("Makefile"), "pre-commit:\n\tsmells check\n").unwrap();
        let mut checks = Vec::new();
        append_governance_checks(&backend, &backend.join("quality-policy.json"), &mut checks);
        assert_eq!(checks[4].detail, "Makefile runs smells");
        fs::write(backend.join("AGENTS.md"), "").unwrap();
        let mut checks = Vec::new();
        append_governance_checks(&backend, &backend.join("quality-policy.json"), &mut checks);
        assert_eq!(checks[0].detail, "AGENTS.md is empty");

        fs::write(repository.join("CODEOWNERS"), "/policies/ @owners\n").unwrap();
        let mut checks = Vec::new();
        let shared = repository.join("policies").join("backend.json");
        // The policy folder does not exist yet; CODEOWNERS still owns the path.
        append_governance_checks(&backend, &shared, &mut checks);
        assert_eq!(
            checks[2].detail,
            "CODEOWNERS assigns policies/backend.json to @owners"
        );
        let mut checks = Vec::new();
        let outside_policy = base_dir.join("policy.json");
        append_governance_checks(&backend, &outside_policy, &mut checks);
        assert_eq!(
            checks[2],
            check(
                "codeowners",
                Status::Warn,
                format!(
                    "{} is outside the repository, so CODEOWNERS cannot assign it an owner",
                    outside_policy.display()
                )
            )
        );

        let outside = base_dir.join("outside").join("inner");
        fs::create_dir_all(&outside).unwrap();
        fs::write(base_dir.join("outside").join("AGENTS.md"), "# Rules\n").unwrap();
        // Only the first folder is certain: the temporary folder may sit in a checkout.
        assert_eq!(
            repository_folders(&outside).first(),
            Some(&fs::canonicalize(&outside).unwrap())
        );
        assert_eq!(
            repository_folders(&base_dir.join("missing")),
            vec![base_dir.join("missing")]
        );
        let _ = fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn missing_policy_steps_name_subprojects_or_every_starter() {
        let base_dir =
            std::env::temp_dir().join(format!("smells-doctor-monorepo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base_dir);
        let empty = base_dir.join("empty");
        fs::create_dir_all(&empty).unwrap();
        let steps = missing_policy_steps(&empty);
        assert_eq!(steps.len(), 3);
        assert!(
            steps[0].starts_with("for Rust code: smells init --path ")
                && steps[0].ends_with("--rule-pack rust-v1"),
            "{steps:?}"
        );
        assert!(steps[1].ends_with("--rule-pack python-v1"), "{steps:?}");
        assert!(
            steps[2].starts_with("for TypeScript code: smells init --path ")
                && steps[2].ends_with("--rule-pack typescript-v1"),
            "{steps:?}"
        );
        fs::write(empty.join("smells-policy.json"), "{}").unwrap();
        assert!(missing_policy_steps(&empty).is_empty());

        let monorepo = base_dir.join("monorepo");
        for (folder, manifest) in [
            ("web", "package.json"),
            ("api", "Cargo.toml"),
            (".cache", "Cargo.toml"),
            ("docs", "README.md"),
        ] {
            fs::create_dir_all(monorepo.join(folder)).unwrap();
            fs::write(monorepo.join(folder).join(manifest), "").unwrap();
        }
        fs::write(monorepo.join("pyproject.toml.bak"), "").unwrap();
        assert_eq!(
            starter_subprojects(&monorepo),
            vec![
                ("api".to_string(), "rust-v1"),
                ("web".to_string(), "typescript-v1"),
            ]
        );
        assert_eq!(
            missing_policy_steps(&monorepo),
            vec![
                format!("smells doctor --path {}", monorepo.join("api").display()),
                format!("smells doctor --path {}", monorepo.join("web").display()),
            ]
        );
        assert_eq!(
            missing_policy_hint(&monorepo),
            format!(
                "no single starter policy fits this folder, but it holds api (rust-v1), web (typescript-v1); run `smells init --path {}` or `smells doctor --path {}` to set one up",
                monorepo.join("api").display(),
                monorepo.join("api").display()
            )
        );
        assert_eq!(subfolder(Path::new("."), "api"), PathBuf::from("api"));
        assert!(starter_subprojects(&base_dir.join("missing")).is_empty());
        assert_eq!(
            diagnose(&monorepo, None, None, None).next_steps,
            missing_policy_steps(&monorepo)
        );
        let _ = fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn starter_policy_hints_name_init_commands() {
        let base_dir =
            std::env::temp_dir().join(format!("smells-doctor-hints-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base_dir);
        for (manifest, pack) in [
            ("Cargo.toml", "rust-v1"),
            ("pyproject.toml", "python-v1"),
            ("package.json", "typescript-v1"),
        ] {
            let dir = base_dir.join(manifest);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(manifest), "").unwrap();
            let hint = missing_policy_hint(&dir);
            assert!(
                hint.contains(&format!("smells init --path {}", dir.display())),
                "{hint}"
            );
            assert!(hint.contains(pack), "{hint}");
        }
        let unknown = base_dir.join("unknown");
        fs::create_dir_all(&unknown).unwrap();
        assert_eq!(
            missing_policy_hint(&unknown),
            "run `smells init --rule-pack rust-v1|python-v1|typescript-v1`, pass --policy FILE, or run `smells doctor`"
        );
        let _ = fs::remove_dir_all(&base_dir);
    }

    fn empty_burndown(base_ref: &str, historical_checkpoint: bool) -> Burndown {
        Burndown {
            base_ref: base_ref.into(),
            base_commit: String::new(),
            commits_elapsed: 0,
            days_elapsed: 0,
            historical_checkpoint,
            base_score: 0,
            current_score: 0,
            score_delta: 0,
            base_blocking: 0,
            current_blocking: 0,
            blocking_delta: 0,
            base_review: 0,
            current_review: 0,
            review_delta: 0,
            base_ignored: 0,
            current_ignored: 0,
            ignored_delta: 0,
            base_files: 0,
            current_files: 0,
            smell_deltas: Vec::new(),
        }
    }

    #[test]
    fn next_steps_include_init_base_and_coverage_when_needed() {
        let built_in = ResolvedPolicy::BuiltIn {
            rule_pack: "python-v1",
            text: "",
        };
        let burndown = empty_burndown("origin/main", false);
        assert_eq!(
            next_steps(Path::new("."), &built_in, Some(&burndown), None, &[], 0),
            vec![
                "smells init".to_string(),
                "smells check --base origin/main".to_string(),
            ]
        );
        assert_eq!(
            next_steps(
                Path::new("."),
                &built_in,
                Some(&burndown),
                Some("lcov.info"),
                &[],
                0
            ),
            vec![
                "smells init".to_string(),
                "smells check --base origin/main --coverage lcov.info".to_string(),
            ]
        );
        let historical = empty_burndown("HEAD~5", true);
        let file = ResolvedPolicy::File(PathBuf::from("app/quality-policy.json"));
        assert_eq!(
            next_steps(
                Path::new("app"),
                &file,
                Some(&historical),
                Some("lcov.info"),
                &[],
                0
            ),
            vec!["smells check --path app".to_string()]
        );
        let scan_error = [check("scan", Status::Error, "1 scan error(s)")];
        let blocked = next_steps(
            Path::new("."),
            &built_in,
            Some(&historical),
            None,
            &scan_error,
            0,
        );
        assert_eq!(blocked.len(), 2);
        assert_eq!(blocked[0], "smells init");
        assert!(blocked[1].contains("exclude_directories"), "{blocked:?}");
        let base_error = [check("base_ref", Status::Error, "unknown revision")];
        assert_eq!(
            next_steps(Path::new("app"), &file, None, None, &base_error, 0),
            vec!["fix the errors above, then rerun smells doctor".to_string()]
        );
        let steps = next_steps(Path::new("app"), &file, None, None, &[], 0);
        assert_eq!(steps, vec!["smells check --path app".to_string()]);
        let gated = next_steps(Path::new("app"), &file, None, None, &[], 3);
        assert_eq!(gated[0], "smells check --path app");
        assert!(
            gated[1].starts_with("without --base, smells check exits 1 until the 3 blocking"),
            "{gated:?}"
        );
        assert_eq!(
            next_steps(Path::new("."), &built_in, Some(&burndown), None, &[], 3).len(),
            2,
            "a ratchet only fails on new findings, so no gate note"
        );
        let named = ResolvedPolicy::File(PathBuf::from("my app/smells-policy.json"));
        assert_eq!(
            next_steps(Path::new("my app"), &named, Some(&burndown), None, &[], 0),
            vec![
                "smells check --path 'my app' --policy 'my app/smells-policy.json' --base origin/main"
                    .to_string()
            ]
        );

        let report = DoctorReport {
            next_steps: steps,
            ..DoctorReport::default()
        };
        assert!(to_table(&report, false).ends_with("\nNext steps\n  1. smells check --path app\n"));
        assert_eq!(
            to_json(&report)["next_steps"],
            json!(["smells check --path app"])
        );
    }

    #[test]
    fn burn_rate_helpers_report_improving_steady_growing_and_runway() {
        let mut burndown = Burndown {
            base_ref: "HEAD~10".into(),
            base_commit: "1234567890".into(),
            commits_elapsed: 10,
            days_elapsed: 7,
            historical_checkpoint: true,
            base_score: 60,
            current_score: 80,
            score_delta: 20,
            base_blocking: 4,
            current_blocking: 1,
            blocking_delta: -3,
            base_review: 5,
            current_review: 3,
            review_delta: -2,
            base_ignored: 0,
            current_ignored: 0,
            ignored_delta: 0,
            base_files: 0,
            current_files: 0,
            smell_deltas: Vec::new(),
        };
        let plain = Palette { color: false };
        assert_eq!(burn_rate_trend(&burndown), "Improving");
        assert_eq!(
            format_burn_rate_line(&burndown, plain),
            "Trend: Improving · -3 blockers (-75%), -2 review (-40%) across 10 commits (7d) · ~0.3 blockers burned/commit (~3.0/week) · ~4 commits to 0 blockers at this pace"
        );
        assert!(
            format_burn_rate_line(&burndown, Palette { color: true })
                .contains("\x1b[32mImproving\x1b[0m")
        );

        burndown.blocking_delta = 2;
        burndown.review_delta = 1;
        burndown.days_elapsed = 0;
        burndown.commits_elapsed = 1;
        assert_eq!(burn_rate_trend(&burndown), "Growing debt");
        assert_eq!(
            format_burn_rate_line(&burndown, plain),
            "Trend: Growing debt · +2 blockers (+50%), +1 review (+20%) across 1 commit · ~2.0 blockers added/commit"
        );
        assert!(
            format_burn_rate_line(&burndown, Palette { color: true })
                .contains("\x1b[31mGrowing debt\x1b[0m")
        );

        // Zero remaining blockers omits the commits-to-zero runway; days=4 tests rounding half-up.
        burndown.blocking_delta = -1;
        burndown.current_blocking = 0;
        burndown.review_delta = 0;
        burndown.commits_elapsed = 2;
        burndown.days_elapsed = 4;
        assert_eq!(
            format_burn_rate_line(&burndown, plain),
            "Trend: Improving · -1 blockers (-25%), +0 review across 2 commits (4d) · ~0.5 blockers burned/commit (~1.8/week)"
        );

        burndown.blocking_delta = 0;
        burndown.review_delta = 0;
        burndown.commits_elapsed = 0;
        assert_eq!(burn_rate_trend(&burndown), "Holding steady");
        assert_eq!(
            format_burn_rate_line(&burndown, plain),
            "Trend: Holding steady · no net smell change in uncommitted changes"
        );

        burndown.review_delta = -1;
        burndown.current_review = 4;
        assert_eq!(burn_rate_trend(&burndown), "Improving");
        assert_eq!(
            format_burn_rate_line(&burndown, plain),
            "Trend: Improving · +0 blockers, -1 review (-20%) in uncommitted changes"
        );
        burndown.commits_elapsed = 2;
        burndown.days_elapsed = 0;
        assert_eq!(
            format_burn_rate_line(&burndown, plain),
            "Trend: Improving · +0 blockers, -1 review (-20%) across 2 commits · ~0.5 review burned/commit · ~8 commits to 0 review at this pace"
        );
        burndown.review_delta = 1;
        assert_eq!(burn_rate_trend(&burndown), "Growing debt");
        burndown.blocking_delta = 1;
        burndown.review_delta = 0;
        assert_eq!(burn_rate_trend(&burndown), "Growing debt");

        // A total that grew with the codebase also shows files and density.
        burndown.base_blocking = 9;
        burndown.current_blocking = 43;
        burndown.blocking_delta = 34;
        burndown.base_files = 300;
        burndown.current_files = 1_400;
        assert_eq!(
            format_burn_rate_line(&burndown, plain),
            "Trend: Growing debt · +34 blockers (+378%), +0 review across 2 commits · files 300 -> 1400, blockers per 100 files 3.0 -> 3.1 · ~17.0 blockers added/commit"
        );
        burndown.current_files = 300;
        assert!(!format_burn_rate_line(&burndown, plain).contains("files"));
    }

    #[test]
    fn missing_coverage_detail_and_maturation_table_render_cleanly() {
        let zero_hidden = missing_coverage_detail("python", 0);
        assert!(
            zero_hidden.starts_with(
                "no LCOV coverage found; CRAP scores (complex untested functions) assume 0% coverage."
            ),
            "{zero_hidden}"
        );
        assert!(!zero_hidden.contains("hid 0"), "{zero_hidden}");
        let some_hidden = missing_coverage_detail("rust", 3);
        assert!(
            some_hidden.contains("hid 3 non-blocking CRAP estimate(s)"),
            "{some_hidden}"
        );

        let mut maturation = empty_burndown("adoption", true);
        maturation.base_commit = "1234567890".into();
        let mat = DoctorReport {
            maturation: Some(maturation),
            ..DoctorReport::default()
        };
        assert!(
            to_table(&mat, false).contains("Maturation since adoption (1234567)\n"),
            "{}",
            to_table(&mat, false)
        );
        assert_eq!(to_json(&mat)["maturation"]["base_commit"], "1234567890");
    }

    #[test]
    fn hotspots_rank_production_files_before_tests_and_tag_test_files() {
        let make = |path: &'static str, blocking: bool| FindingSignal {
            smell: "Long Method",
            category: "bloaters",
            path,
            blocking,
            ignored: false,
        };
        let signals = vec![
            make("tests/integration.rs", true),
            make("tests/integration.rs", true),
            make("tests/integration.rs", true),
            make("src/orders.rs", false),
        ];
        let hotspots = summarize_hotspots(&signals);
        assert_eq!(hotspots[0].path, "src/orders.rs");
        assert!(!hotspots[0].is_test);
        assert_eq!(hotspots[1].path, "tests/integration.rs");
        assert!(hotspots[1].is_test);
        let mut rendered = String::new();
        append_hotspots_section(&mut rendered, &hotspots, Palette { color: false });
        assert!(rendered.contains("src/orders.rs"), "{rendered}");
        assert!(
            rendered.contains("tests/integration.rs (test)"),
            "{rendered}"
        );
    }

    #[test]
    fn category_scorecard_lists_clean_smells_and_handles_all_clean_repos() {
        let categories = vec![
            CategorySummary {
                category: "bloaters".into(),
                active_smells: 1,
                total_smells: 2,
                blocking: 1,
                review: 0,
                clean_smells: vec!["Large Class".into()],
            },
            CategorySummary {
                category: "object-orientation-abusers".into(),
                active_smells: 0,
                total_smells: 2,
                blocking: 0,
                review: 0,
                clean_smells: vec!["Switch Statements".into(), "Temporary Field".into()],
            },
            CategorySummary {
                category: "change-preventers".into(),
                active_smells: 1,
                total_smells: 1,
                blocking: 0,
                review: 1,
                clean_smells: Vec::new(),
            },
            CategorySummary {
                category: "couplers".into(),
                active_smells: 0,
                total_smells: 1,
                blocking: 0,
                review: 0,
                clean_smells: vec!["Feature Envy".into()],
            },
            CategorySummary {
                category: "custom_cat".into(),
                active_smells: 0,
                total_smells: 1,
                blocking: 0,
                review: 0,
                clean_smells: vec!["Custom".into()],
            },
        ];
        let mut table = String::new();
        append_categories_section(&mut table, &categories, false, Palette { color: false });
        assert!(table.contains("By Category (applicable smells)"), "{table}");
        assert!(
            table.contains("Bloaters           1/2 active   clean: Large Class"),
            "{table}"
        );
        assert!(
            table.contains("OO Abusers         0/2 active   all clean"),
            "{table}"
        );
        assert!(
            table.contains("Change Preventers  1/1 active   0 clean"),
            "{table}"
        );
        assert!(
            table.contains("Couplers           0/1 active   all clean"),
            "{table}"
        );
        assert!(
            table.contains("custom_cat         0/1 active   all clean"),
            "{table}"
        );
        assert!(!table.contains("All applicable smells are clean."));

        let mut clean_table = String::new();
        append_categories_section(
            &mut clean_table,
            &categories[1..2],
            true,
            Palette { color: false },
        );
        assert!(clean_table.contains("All applicable smells are clean."));
        assert_eq!(category_label("dispensables"), "Dispensables");
        let mut colored = String::new();
        append_categories_section(
            &mut colored,
            &categories[..2],
            false,
            Palette { color: true },
        );
        assert!(colored.contains("\x1b[33m1/2 active"), "{colored}");
        assert!(colored.contains("\x1b[32m0/2 active"), "{colored}");
        assert!(starter_policy_by_pack("rust-v1").is_some());
        assert!(starter_policy_by_pack("python-v1").is_some());
        assert!(starter_policy_by_pack("typescript-v1").is_some());
        assert!(starter_policy_by_pack("unknown").is_none());
    }

    #[test]
    fn build_category_summary_and_order_count_totals_and_append_unknown_categories() {
        let diag = SmellDiagnostic {
            smell: "Long Method".into(),
            category: "bloaters".into(),
            blocking: 2,
            ignored: 0,
            review: 3,
        };
        let active_by_smell = BTreeMap::from([("Long Method", &diag)]);
        let summary = build_category_summary(
            "bloaters",
            &["Long Method", "Large Class"],
            &active_by_smell,
        );
        assert_eq!(summary.active_smells, 1);
        assert_eq!(summary.total_smells, 2);
        assert_eq!(summary.blocking, 2);
        assert_eq!(summary.review, 3);
        assert_eq!(summary.clean_smells, vec!["Large Class"]);

        let grouped = BTreeMap::from([
            ("bloaters", vec!["Long Method"]),
            ("extra-cat", vec!["Custom Smell"]),
        ]);
        assert_eq!(
            ordered_category_keys(&grouped),
            vec!["bloaters", "extra-cat"]
        );
    }

    #[test]
    fn git_burndown_target_and_distance_helpers_handle_clean_dirty_and_history() {
        let dir =
            std::env::temp_dir().join(format!("smells-doctor-git-dist-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        let git = |args: &[&str], date: Option<&str>| {
            let mut cmd = Command::new("git");
            cmd.args(args).current_dir(&dir);
            if let Some(ts) = date {
                cmd.env("GIT_AUTHOR_DATE", ts).env("GIT_COMMITTER_DATE", ts);
            }
            let out = cmd.output().unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        git(&["init", "--quiet"], None);
        git(&["config", "user.email", "test@example.com"], None);
        git(&["config", "user.name", "Tester"], None);
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname=\"d\"\nversion=\"0.1.0\"\n",
        )
        .unwrap();
        fs::write(dir.join("src/lib.rs"), "fn dead_one() -> u8 { 1 }\n").unwrap();
        git(&["add", "-A"], None);
        git(
            &["commit", "-q", "-m", "first"],
            Some("2025-01-01T00:00:00Z"),
        );

        let sha1 = git_rev_parse(&dir, "HEAD").unwrap();
        assert_eq!(sha1.len(), 40);
        assert_eq!(git_rev_parse(&dir, "refs/heads/missing"), None);
        assert_eq!(detect_default_base(&dir), None);
        assert_eq!(detect_historical_checkpoint(&dir), None);
        assert!(!git_working_tree_dirty(&dir));
        assert_eq!(git_commit_distance(&dir, &sha1), (0, 0));
        assert!(git_commit_timestamp(&dir, &sha1).unwrap() > 1_700_000_000);

        // Dirty tree detected before second commit.
        fs::write(dir.join("src/lib.rs"), "pub fn ok() -> u8 { 1 }\n").unwrap();
        assert!(git_working_tree_dirty(&dir));
        git(&["add", "-A"], None);
        git(
            &["commit", "-q", "-m", "second"],
            Some("2025-01-06T12:00:00Z"),
        );
        let sha2 = git_rev_parse(&dir, "HEAD").unwrap();
        assert_eq!(
            detect_historical_checkpoint(&dir).as_deref(),
            Some("HEAD~1")
        );
        assert_eq!(git_commit_distance(&dir, &sha1), (1, 5));
        assert_eq!(git_commit_distance(&dir, &sha2), (0, 0));

        // Clean checkout at origin/main falls back to historical checkpoint HEAD~1.
        git(&["update-ref", "refs/remotes/origin/main", "HEAD"], None);
        assert_eq!(detect_default_base(&dir), Some("origin/main"));
        let clean_on_main = select_burndown_target(&dir, None).unwrap();
        assert_eq!(clean_on_main.base_ref, "HEAD~1");
        assert!(clean_on_main.historical_checkpoint);

        // Dirty checkout at origin/main compares against origin/main.
        fs::write(dir.join("src/lib.rs"), "pub fn ok() -> u8 { 2 }\n").unwrap();
        let dirty_on_main = select_burndown_target(&dir, None).unwrap();
        assert_eq!(dirty_on_main.base_ref, "origin/main");
        assert!(!dirty_on_main.historical_checkpoint);

        // Feature branch ahead of origin/main compares against origin/main.
        fs::write(dir.join("src/lib.rs"), "pub fn ok() -> u8 { 1 }\n").unwrap();
        git(&["update-ref", "refs/remotes/origin/main", &sha1], None);
        let on_branch = select_burndown_target(&dir, None).unwrap();
        assert_eq!(on_branch.base_ref, "origin/main");
        assert!(!on_branch.historical_checkpoint);

        // Full diagnose populates diagnostics (with 21 applicable Rust smells in categories),
        // burndown, and next_steps.
        let report = diagnose(&dir, None, None, None);
        let diagnostics = report.diagnostics.as_ref().unwrap();
        let total_applicable: usize = diagnostics
            .categories
            .iter()
            .map(|cat| cat.total_smells)
            .sum();
        assert_eq!(total_applicable, 21);
        let burndown = report.burndown.unwrap();
        assert_eq!(burndown.base_ref, "origin/main");
        assert_eq!(burndown.commits_elapsed, 1);
        assert_eq!(burndown.days_elapsed, 5);
        assert_eq!(burndown.blocking_delta, -1);
        assert!(!report.next_steps.is_empty());

        // Without Git history, diagnose_inputs stops before scanning.
        let no_git =
            std::env::temp_dir().join(format!("smells-doctor-nogit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&no_git);
        fs::create_dir_all(no_git.join("src")).unwrap();
        fs::write(
            no_git.join("Cargo.toml"),
            "[package]\nname=\"n\"\nversion=\"0.1.0\"\n",
        )
        .unwrap();
        fs::write(no_git.join("src/lib.rs"), "pub fn ok() -> u8 { 1 }\n").unwrap();
        let no_git_report = diagnose(&no_git, None, None, None);
        assert!(no_git_report.diagnostics.is_none());
        let _ = fs::remove_dir_all(&no_git);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn adoption_maturation_and_ledger_seeding_track_policy_origin() {
        let dir = std::env::temp_dir().join(format!("smells-doctor-adopt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        git(&["init", "--quiet"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "T"]);
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname=\"a\"\nversion=\"0.1.0\"\n",
        )
        .unwrap();
        fs::write(dir.join("quality-policy.json"), RUST_STARTER_POLICY).unwrap();
        let long_fn = "pub fn f1(a:u8,b:u8,c:u8,d:u8,e:u8,f:u8,g:u8,h:u8)->u8{a+b+c+d+e+f+g+h}\n";
        fs::write(
            dir.join("src/lib.rs"),
            format!("{long_fn}{}", long_fn.replace("f1", "f2")),
        )
        .unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "adopt"]);
        let sha1 = git_rev_parse(&dir, "HEAD").unwrap();

        let policy_file = ResolvedPolicy::File(dir.join("quality-policy.json"));
        let built_in = ResolvedPolicy::BuiltIn {
            rule_pack: "rust-v1",
            text: RUST_STARTER_POLICY,
        };
        assert_eq!(
            git_first_policy_commit(&dir, &dir.join("quality-policy.json")).as_deref(),
            Some(sha1.as_str())
        );
        assert_eq!(
            detect_adoption_commit(&dir, &policy_file, "rust-v1").as_deref(),
            Some(sha1.as_str())
        );
        // Without a committed policy or an adoption snapshot in the ledger, built-in starter
        // runs never fabricate a fake adoption baseline from the repo's ancient root commit.
        assert_eq!(detect_adoption_commit(&dir, &built_in, "rust-v1"), None);
        assert!(diagnose(&dir, None, None, None).maturation.is_none());
        // Once an adoption snapshot is in the ledger, built-in fallback honors it.
        assert_eq!(
            detect_adoption_commit(&dir, &built_in, "rust-v1").as_deref(),
            Some(sha1.as_str())
        );

        fs::write(dir.join("src/lib.rs"), long_fn).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "fix one"]);
        let sha2 = git_rev_parse(&dir, "HEAD").unwrap();
        fs::write(
            dir.join("src/lib.rs"),
            format!("{long_fn}pub fn ok()->u8{{1}}\n"),
        )
        .unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "neutral"]);
        let sha3 = git_rev_parse(&dir, "HEAD").unwrap();

        // When base == HEAD~1 (sha2 != sha1), doctor reports maturation since adoption (sha1)
        // and seeds the ledger with sha1 (is_adoption = true) and sha3 (is_adoption = false).
        let ledger_file = crate::burn_rate::ledger_path(&dir).unwrap();
        let _ = fs::remove_file(&ledger_file);
        let report = diagnose(&dir, None, None, Some("HEAD~1"));
        let mat = report.maturation.as_ref().unwrap();
        assert_eq!(mat.base_ref, "adoption");
        assert_eq!(mat.base_commit, sha1);
        assert_eq!(mat.blocking_delta, -1);
        let entries = crate::burn_rate::load_ledger(&ledger_file);
        assert!(
            entries
                .iter()
                .any(|e| e.commit == sha1 && e.is_adoption && e.rule_pack == "rust-v1")
        );
        assert!(
            entries
                .iter()
                .any(|e| e.commit == sha3 && !e.is_adoption && e.rule_pack == "rust-v1")
        );

        // When base == adoption (sha1), maturation is omitted to avoid duplicating burndown.
        assert!(diagnose(&dir, None, None, Some(&sha1)).maturation.is_none());

        // When diagnose fails (bad --base), ledger is NOT modified.
        let _ = fs::remove_file(&ledger_file);
        let errored = diagnose(&dir, None, None, Some("refs/heads/no-such-ref"));
        assert_eq!(exit_code(&errored.checks), 2);
        assert!(crate::burn_rate::load_ledger(&ledger_file).is_empty());

        let diag = report.diagnostics.as_ref().unwrap();
        assert_dirty_and_empty_ledger_seeding(&dir, &ledger_file, diag, &sha1, &sha2);
        let _ = fs::remove_dir_all(&dir);
    }

    fn assert_dirty_and_empty_ledger_seeding(
        dir: &Path,
        ledger_file: &Path,
        diag: &Diagnostics,
        sha1: &str,
        sha2: &str,
    ) {
        fs::write(dir.join("src/lib.rs"), "pub fn dirty()->u8{1}\n").unwrap();
        let mut burn = empty_burndown("HEAD~1", true);
        burn.base_commit = sha2.to_owned();
        burn.base_files = 7;
        seed_burn_rate_ledger(dir, "rust-v1", diag, Some(&burn), None, Some(sha1));
        let dirty_entries = crate::burn_rate::load_ledger(ledger_file);
        assert_eq!(dirty_entries.len(), 1);
        assert_eq!(dirty_entries[0].commit, sha2);
        assert_eq!(dirty_entries[0].rule_pack, "rust-v1");
        assert_eq!(dirty_entries[0].scanned_files, 7);
        assert!(!dirty_entries[0].is_adoption);

        let _ = fs::remove_file(ledger_file);
        let empty = empty_burndown("HEAD~1", true);
        seed_burn_rate_ledger(dir, "rust-v1", diag, Some(&empty), None, None);
        assert!(crate::burn_rate::load_ledger(ledger_file).is_empty());
    }

    #[test]
    fn pair_budget_scan_error_suggests_init_or_raising_limit() {
        let built_in = ResolvedPolicy::BuiltIn {
            rule_pack: "rust-v1",
            text: "",
        };
        let file = ResolvedPolicy::File(PathBuf::from("app/quality-policy.json"));
        let pair_error = [check(
            "scan",
            Status::Error,
            "1 scan error(s); first: rule rust.duplicate_functions: maximum_pairs budget exceeded",
        )];
        assert_eq!(
            next_steps(Path::new("."), &built_in, None, None, &pair_error, 0),
            vec![
                "smells init".to_string(),
                "rerun smells doctor after smells init raises limits.maximum_pairs for this repository".to_string(),
            ]
        );
        assert_eq!(
            next_steps(Path::new("app"), &file, None, None, &pair_error, 0),
            vec![
                "raise limits.maximum_pairs in the policy file, then rerun smells doctor"
                    .to_string(),
            ]
        );
    }

    #[test]
    fn capture_errors_report_corpus_failures_as_scan_and_policy_errors_as_policy() {
        let non_utf8 = capture_error_check(&input::CaptureError::NonUtf8Source(
            "tests/snapshots/sample.rs".into(),
        ));
        assert_eq!((non_utf8.id, non_utf8.status), ("scan", Status::Error));
        assert!(non_utf8.detail.contains("tests/snapshots/sample.rs"));

        let empty = capture_error_check(&input::CaptureError::NoSourceFiles {
            language: "rust".into(),
        });
        assert_eq!((empty.id, empty.status), ("scan", Status::Error));

        let other = capture_error_check(&input::CaptureError::Other("bad policy".into()));
        assert_eq!((other.id, other.status), ("policy", Status::Error));

        let dir =
            std::env::temp_dir().join(format!("smells-doctor-nonutf8-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname=\"demo\"\nversion=\"0.1.0\"\n",
        )
        .unwrap();
        fs::write(dir.join("src/bad.rs"), [0xff, 0xfe, b'\n']).unwrap();

        let built_in_report = diagnose(&dir, None, None, None);
        assert_eq!(exit_code(&built_in_report.checks), 2);
        assert!(
            built_in_report.checks.iter().any(|c| c.id == "scan"
                && c.status == Status::Error
                && c.detail.contains("src/bad.rs")),
            "{:?}",
            built_in_report.checks
        );
        assert!(
            !built_in_report
                .checks
                .iter()
                .any(|c| c.id == "policy" && c.status == Status::Error)
        );

        // Same check id when an explicit policy file is present.
        fs::write(dir.join("quality-policy.json"), RUST_STARTER_POLICY).unwrap();
        let file_report = diagnose(&dir, None, None, None);
        assert_eq!(exit_code(&file_report.checks), 2);
        assert!(
            file_report.checks.iter().any(|c| c.id == "scan"
                && c.status == Status::Error
                && c.detail.contains("src/bad.rs")),
            "{:?}",
            file_report.checks
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doctor_filters_categories_and_smells_without_seeding_burn_rate_ledger() {
        let dir = std::env::temp_dir().join(format!("smells-doctor-filter-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname=\"demo\"\nversion=\"0.1.0\"\n",
        )
        .unwrap();
        fs::write(dir.join("quality-policy.json"), RUST_STARTER_POLICY).unwrap();
        fs::write(
            dir.join("src/lib.rs"),
            "pub fn wide(a: u8, b: u8, c: u8, d: u8, e: u8, f: u8, g: u8, h: u8) -> u8 {\n    a + b + c + d + e + f + g + h\n}\n\
             fn dead_fn() -> u8 { 1 }\n",
        )
        .unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .args(["-C", &dir.to_string_lossy()])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "{args:?}");
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);

        let bloaters = SelectionOptions {
            only_groups: vec!["bloaters".into()],
            ..SelectionOptions::default()
        };
        let report = diagnose_with_selection(&dir, None, None, None, &bloaters);
        assert_eq!(report.filter.as_deref(), Some("bloaters"));
        let diag = report.diagnostics.as_ref().unwrap();
        assert_eq!(diag.total_smells, 5);
        assert_eq!(diag.not_applicable_smells, 0);
        assert_eq!(diag.categories.len(), 1);
        assert_eq!(diag.categories[0].category, "bloaters");
        assert!(
            diag.smells
                .iter()
                .any(|row| row.smell == "Long Parameter List")
        );
        assert!(!diag.smells.iter().any(|row| row.smell == "Dead Code"));
        assert!(
            report
                .next_steps
                .iter()
                .any(|step| step.contains("--bloaters")),
            "{:?}",
            report.next_steps
        );
        let table = to_table(&report, false);
        assert!(table.contains("Filter: bloaters\n"), "{table}");
        assert!(table.contains("(filter: bloaters)"), "{table}");
        assert!(table.contains("smells init --hook --bloaters"), "{table}");
        assert_eq!(to_json(&report)["filter"], "bloaters");
        // Filtered doctor runs must never seed `.git/smells/burn-rate.jsonl`.
        assert!(!dir.join(".git/smells/burn-rate.jsonl").exists());

        // OO Abusers includes the 1 Rust not-applicable smell (refused-bequest) and excludes others.
        let oo = SelectionOptions {
            only_groups: vec!["object-orientation-abusers".into()],
            ..SelectionOptions::default()
        };
        let oo_report = diagnose_with_selection(&dir, None, None, None, &oo);
        let oo_diag = oo_report.diagnostics.as_ref().unwrap();
        assert_eq!(oo_diag.total_smells, 4);
        assert_eq!(oo_diag.not_applicable_smells, 1);

        // Single smell filter scopes total_smells to 1.
        let single = SelectionOptions {
            only_smells: vec!["long-parameter-list".into()],
            ..SelectionOptions::default()
        };
        let single_report = diagnose_with_selection(&dir, None, None, None, &single);
        let single_diag = single_report.diagnostics.as_ref().unwrap();
        assert_eq!(single_diag.total_smells, 1);
        assert_eq!(single_diag.not_applicable_smells, 0);
        assert_eq!(single_diag.blocking_findings, 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doctor_table_wraps_governance_lines_and_renders_colored_burndown_bullets() {
        let wrapped = wrap_hanging(
            "first second third fourth fifth sixth seventh eighth ninth tenth",
            36,
            8,
        );
        assert_eq!(
            wrapped,
            "first second third fourth fifth\n        sixth seventh eighth ninth tenth"
        );
        assert_eq!(wrap_hanging("short text", 36, 8), "short text");
        let mut bd = empty_burndown("HEAD~1", true);
        bd.base_commit = "abcdef1234".into();
        bd.base_score = 60;
        bd.current_score = 80;
        bd.score_delta = 20;
        bd.base_blocking = 4;
        bd.current_blocking = 2;
        bd.blocking_delta = -2;
        bd.base_review = 5;
        bd.current_review = 3;
        bd.review_delta = -2;
        bd.base_ignored = 2;
        bd.current_ignored = 1;
        bd.ignored_delta = -1;
        bd.base_files = 10;
        bd.current_files = 12;
        bd.commits_elapsed = 2;
        let bd_report = DoctorReport {
            checks: vec![check(
                "coverage",
                Status::Warn,
                "a very long governance check description that definitely exceeds ninety-six columns in a terminal window",
            )],
            burndown: Some(bd),
            ..DoctorReport::default()
        };
        let colored = to_table(&bd_report, true);
        assert!(colored.contains("\n              columns"), "{colored}");
        assert!(colored.contains("•\x1b[0m Score"), "{colored}");
        assert!(colored.contains("•\x1b[0m Blockers 4 -> 2"), "{colored}");
        assert!(colored.contains("•\x1b[0m Ignored  2 -> 1"), "{colored}");
        assert!(colored.contains("•\x1b[0m Files    10 -> 12"), "{colored}");
        assert!(colored.contains("\x1b[32mImproving\x1b[0m"), "{colored}");

        // Ignored and Files bullets appear only when non-zero/changed, and all trend colors match.
        let mut minimal = empty_burndown("HEAD~1", true);
        minimal.base_commit = "abcdef1234".into();
        minimal.current_files = 5; // base_files == 0 must NOT show Files bullet.
        let steady = to_table(
            &DoctorReport {
                burndown: Some(minimal),
                ..DoctorReport::default()
            },
            true,
        );
        assert!(!steady.contains("Ignored"), "{steady}");
        assert!(!steady.contains("Files"), "{steady}");
        assert!(steady.contains("\x1b[2mHolding steady\x1b[0m"), "{steady}");

        let mut base_only_ignored = empty_burndown("HEAD~1", true);
        base_only_ignored.base_ignored = 1;
        base_only_ignored.blocking_delta = 1;
        let regressed = to_table(
            &DoctorReport {
                burndown: Some(base_only_ignored),
                ..DoctorReport::default()
            },
            true,
        );
        assert!(regressed.contains("Ignored  1 -> 0"), "{regressed}");
        assert!(
            regressed.contains("\x1b[31mGrowing debt\x1b[0m"),
            "{regressed}"
        );

        let mut curr_only_ignored = empty_burndown("HEAD~1", true);
        curr_only_ignored.current_ignored = 1;
        let curr_ign = to_table(
            &DoctorReport {
                burndown: Some(curr_only_ignored),
                ..DoctorReport::default()
            },
            true,
        );
        assert!(curr_ign.contains("Ignored  0 -> 1"), "{curr_ign}");
    }
}
