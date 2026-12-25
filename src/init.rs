//! `smells init`: offline one-command setup for a repository.
//!
//! Writes a starter `quality-policy.json` from the embedded rule-pack templates,
//! ensures generated scan artifacts are ignored by Git, and optionally installs
//! a pre-commit hook that gates only newly introduced smells.

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{doctor, input, policy};

mod preflight;

use preflight::Preflight;

const DEFAULT_POLICY_FILE: &str = "quality-policy.json";
const GITIGNORE_ARTIFACTS: [&str; 3] = ["smells-findings.log", "smells-report.json", "lcov.info"];

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct InitOptions {
    pub path: PathBuf,
    pub rule_pack: Option<String>,
    pub hook: bool,
    pub force: bool,
    pub selection: policy::SelectionOptions,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PolicyAction {
    Created,
    Overwritten,
    Kept,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HookAction {
    Created,
    Appended,
    AlreadyConfigured,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct HookOutcome {
    pub path: PathBuf,
    pub action: HookAction,
    pub command: String,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct InitOutcome {
    pub rule_pack: &'static str,
    pub policy_path: PathBuf,
    pub policy_action: PolicyAction,
    /// Why a kept policy cannot be scanned with (for example a stale version pin),
    /// so `init` never reports a setup the next command will reject.
    pub kept_policy_error: Option<String>,
    pub gitignore_path: PathBuf,
    pub gitignore_added: Vec<&'static str>,
    pub hook: Option<HookOutcome>,
    /// The measuring scan run on a policy `init` wrote; `None` for a kept policy.
    pub preflight: Option<Preflight>,
}

pub(crate) fn run(options: &InitOptions, color: bool) -> Result<u8, String> {
    let outcome = apply(options)?;
    print!("{}", format_outcome_styled(&outcome, options, color));
    Ok(
        if outcome.kept_policy_error.is_some() || preflight_error(&outcome).is_some() {
            2
        } else {
            0
        },
    )
}

pub(crate) fn apply(options: &InitOptions) -> Result<InitOutcome, String> {
    if !options.path.is_dir() {
        return Err(format!("{} is not a directory", options.path.display()));
    }
    let policy_name = policy_file_name(&options.path)?;
    let (rule_pack, policy_text) =
        resolve_starter(&options.path, policy_name, options.rule_pack.as_deref())?;
    let hook = maybe_install_hook(options, rule_pack, policy_name, policy_text)?;
    let policy_path = options.path.join(policy_name);
    let policy_action = write_policy(&policy_path, policy_text, options.force)?;
    let (kept_policy_error, preflight) = match policy_action {
        PolicyAction::Kept => (policy_error(&policy_path), None),
        PolicyAction::Created | PolicyAction::Overwritten => {
            (None, Some(preflight::run(&options.path, &policy_path)))
        }
    };
    let (gitignore_path, gitignore_added) = update_gitignore(&options.path)?;
    Ok(InitOutcome {
        rule_pack,
        policy_path,
        policy_action,
        kept_policy_error,
        gitignore_path,
        gitignore_added,
        hook,
        preflight,
    })
}

fn maybe_install_hook(
    options: &InitOptions,
    rule_pack: &str,
    policy_name: &str,
    policy_text: &str,
) -> Result<Option<HookOutcome>, String> {
    if !options.selection.is_default() {
        if !options.hook {
            return Err(
                "category and smell filters on `smells init` require --hook (filters are written into the pre-commit hook)".into(),
            );
        }
        validate_init_selection(rule_pack, policy_text, &options.selection)?;
    }
    if !options.hook {
        return Ok(None);
    }
    let filter_flags = selection_flags(&options.selection);
    install_pre_commit_hook(&options.path, policy_name, &filter_flags, options.force).map(Some)
}

fn preflight_error(outcome: &InitOutcome) -> Option<&str> {
    outcome
        .preflight
        .as_ref()
        .and_then(|preflight| preflight.error.as_deref())
}

/// The policy file `init` manages: the one standard policy file already in `root`,
/// or `quality-policy.json` when there is none. Several standard files are
/// ambiguous, so `init` refuses instead of guessing which one the gate reads.
fn policy_file_name(root: &Path) -> Result<&'static str, String> {
    match doctor::standard_policy_files(root).as_slice() {
        [] => Ok(DEFAULT_POLICY_FILE),
        [single] => Ok(single),
        found => Err(format!(
            "multiple policy files found in {} ({}); keep one of them, then rerun `smells init`",
            root.display(),
            found.join(", ")
        )),
    }
}

fn existing_policy_pack(root: &Path, policy_name: &str) -> Option<(&'static str, &'static str)> {
    let text = fs::read_to_string(root.join(policy_name)).ok()?;
    let registry = crate::policy::registry_for_policy(&text).ok()?;
    doctor::starter_policy_by_pack(&registry.rule_pack)
}

fn resolve_starter(
    root: &Path,
    policy_name: &str,
    explicit_pack: Option<&str>,
) -> Result<(&'static str, &'static str), String> {
    if let Some(pack) = explicit_pack {
        return doctor::starter_policy_by_pack(pack).ok_or_else(|| {
            format!("unknown rule pack `{pack}`; choose rust-v1, python-v1, or typescript-v1")
        });
    }
    if let Some(starter) = existing_policy_pack(root, policy_name) {
        return Ok(starter);
    }
    doctor::infer_starter_pack(root).map_err(|_| ambiguous_pack_error(root))
}

fn ambiguous_pack_error(root: &Path) -> String {
    let subprojects = doctor::starter_subprojects(root);
    if subprojects.is_empty() {
        return "could not infer a single language in this directory; rerun with --rule-pack rust-v1, --rule-pack python-v1, or --rule-pack typescript-v1".into();
    }
    let list = subprojects
        .iter()
        .map(|(name, pack)| format!("{name} ({pack})"))
        .collect::<Vec<_>>()
        .join(", ");
    let first = &subprojects[0].0;
    format!(
        "multiple subprojects found ({list}); run `smells init --path {}` or pass --rule-pack rust-v1|python-v1|typescript-v1",
        doctor::shell_path(&doctor::subfolder(root, first))
    )
}

fn write_policy(path: &Path, text: &str, force: bool) -> Result<PolicyAction, String> {
    if path.exists() && !force {
        return Ok(PolicyAction::Kept);
    }
    let action = if path.exists() {
        PolicyAction::Overwritten
    } else {
        PolicyAction::Created
    };
    fs::write(path, text).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(action)
}

/// The error `smells check` would raise for this policy file, if any.
fn policy_error(path: &Path) -> Option<String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => return Some(format!("cannot read policy: {error}")),
    };
    crate::policy::registry_for_policy(&text)
        .and_then(|registry| crate::policy::parse(&text, &registry))
        .err()
}

fn update_gitignore(root: &Path) -> Result<(PathBuf, Vec<&'static str>), String> {
    let target_dir = input::repository_root_of(root).unwrap_or_else(|_| root.to_path_buf());
    let gitignore_path = target_dir.join(".gitignore");
    let existing = match fs::read_to_string(&gitignore_path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(format!("cannot read {}: {error}", gitignore_path.display()));
        }
    };
    let git_ignored = git_ignored_entries(root);
    let missing: Vec<&'static str> = GITIGNORE_ARTIFACTS
        .into_iter()
        .filter(|entry| {
            !existing.lines().any(|line| line.trim() == *entry)
                && !git_ignored.iter().any(|ignored| ignored == entry)
        })
        .collect();
    if missing.is_empty() {
        return Ok((gitignore_path, Vec::new()));
    }
    let updated = append_gitignore_entries(&existing, &missing);
    fs::write(&gitignore_path, updated)
        .map_err(|error| format!("cannot write {}: {error}", gitignore_path.display()))?;
    Ok((gitignore_path, missing))
}

fn git_ignored_entries(root: &Path) -> Vec<String> {
    let Ok(output) = Command::new("git")
        .args(["-C", &root.to_string_lossy(), "check-ignore", "--"])
        .args(GITIGNORE_ARTIFACTS)
        .output()
    else {
        return Vec::new();
    };
    if !matches!(output.status.code(), Some(0)) {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

fn append_gitignore_entries(existing: &str, missing: &[&str]) -> String {
    let mut out = existing.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() && !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str("# smells generated artifacts\n");
    for entry in missing {
        out.push_str(entry);
        out.push('\n');
    }
    out
}

fn git_pre_commit_hook_path(root: &Path) -> Result<PathBuf, String> {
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
        .map_err(|error| format!("failed to run git: {error}"))?;
    if !output.status.success() {
        return Err("--hook requires a Git repository; run `git init` first".into());
    }
    Ok(PathBuf::from(
        String::from_utf8_lossy(&output.stdout).trim(),
    ))
}

/// The `--policy` value the hook must pass, or `None` when `smells check` already
/// finds the policy by default (`quality-policy.json` at the repository root).
fn repo_relative_policy(root: &Path, policy_name: &str) -> Option<String> {
    let repo_root = input::repository_root_of(root)
        .ok()
        .and_then(|path| fs::canonicalize(path).ok())?;
    let target = fs::canonicalize(root).ok()?;
    let rel = target.strip_prefix(&repo_root).ok()?;
    if rel.as_os_str().is_empty() && policy_name == DEFAULT_POLICY_FILE {
        return None;
    }
    Some(rel.join(policy_name).to_string_lossy().replace('\\', "/"))
}

fn validate_init_selection(
    rule_pack: &str,
    policy_text: &str,
    selection: &policy::SelectionOptions,
) -> Result<(), String> {
    let registry = policy::registry(rule_pack)?;
    policy::parse_with_selection(policy_text, &registry, selection).map(|_| ())
}

fn selection_flags(selection: &policy::SelectionOptions) -> String {
    let mut flags = String::new();
    for arg in selection.cli_args() {
        let _ = write!(flags, " {}", doctor::shell_word(&arg));
    }
    flags
}

fn policy_flag(policy_rel: Option<&str>) -> String {
    match policy_rel {
        Some(rel) => format!(" --policy {}", doctor::shell_word(rel)),
        None => String::new(),
    }
}

fn hook_command(policy_rel: Option<&str>, filter_flags: &str) -> String {
    format!(
        "smells check --staged{}{filter_flags} --base HEAD",
        policy_flag(policy_rel)
    )
}

fn hook_body(policy_rel: Option<&str>, filter_flags: &str) -> String {
    let flag = format!("{}{filter_flags}", policy_flag(policy_rel));
    format!(
        "if git rev-parse --verify HEAD >/dev/null 2>&1; then\n    smells check --staged{flag} --base HEAD\nelse\n    smells check --staged{flag}\nfi"
    )
}

fn hook_already_runs(existing: &str, policy_rel: Option<&str>, filter_flags: &str) -> bool {
    if !filter_flags.is_empty() {
        return existing.contains(&hook_command(policy_rel, filter_flags));
    }
    match policy_rel {
        Some(rel) => existing.contains(&format!("--policy {}", doctor::shell_word(rel))),
        None => existing.contains("smells"),
    }
}

fn install_pre_commit_hook(
    root: &Path,
    policy_name: &str,
    filter_flags: &str,
    force: bool,
) -> Result<HookOutcome, String> {
    let hook_path = git_pre_commit_hook_path(root)?;
    let policy_rel = repo_relative_policy(root, policy_name);
    let command = hook_command(policy_rel.as_deref(), filter_flags);
    if !hook_path.exists() {
        return create_new_hook(hook_path, policy_rel.as_deref(), filter_flags, command);
    }
    let existing = fs::read_to_string(&hook_path)
        .map_err(|error| format!("cannot read {}: {error}", hook_path.display()))?;
    if hook_already_runs(&existing, policy_rel.as_deref(), filter_flags) {
        return Ok(HookOutcome {
            path: hook_path,
            action: HookAction::AlreadyConfigured,
            command,
        });
    }
    if !force && (!existing.contains("smells") || policy_rel.is_none()) {
        let reason = if existing.contains("smells") {
            "already runs smells with a different command"
        } else {
            "already exists and does not mention smells"
        };
        return Err(format!(
            "{} {reason}; update it to `{command}` or rerun with --force to append",
            hook_path.display()
        ));
    }
    append_to_existing_hook(
        hook_path,
        existing,
        policy_rel.as_deref(),
        filter_flags,
        command,
    )
}

fn create_new_hook(
    hook_path: PathBuf,
    policy_rel: Option<&str>,
    filter_flags: &str,
    command: String,
) -> Result<HookOutcome, String> {
    if let Some(parent) = hook_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let script = format!(
        "#!/bin/sh\nset -eu\n{}\n",
        hook_body(policy_rel, filter_flags)
    );
    fs::write(&hook_path, script)
        .map_err(|error| format!("cannot write {}: {error}", hook_path.display()))?;
    make_executable(&hook_path)?;
    Ok(HookOutcome {
        path: hook_path,
        action: HookAction::Created,
        command,
    })
}

fn append_to_existing_hook(
    hook_path: PathBuf,
    mut updated: String,
    policy_rel: Option<&str>,
    filter_flags: &str,
    command: String,
) -> Result<HookOutcome, String> {
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    let body = hook_body(policy_rel, filter_flags);
    let _ = writeln!(updated, "\n# smells pre-commit gate\n{body}");
    fs::write(&hook_path, updated)
        .map_err(|error| format!("cannot write {}: {error}", hook_path.display()))?;
    make_executable(&hook_path)?;
    Ok(HookOutcome {
        path: hook_path,
        action: HookAction::Appended,
        command,
    })
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = fs::metadata(path)
        .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
    let mut perms = metadata.permissions();
    perms.set_mode(perms.mode() | 0o111);
    fs::set_permissions(path, perms)
        .map_err(|error| format!("cannot chmod {}: {error}", path.display()))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn paint_init(color: bool, code: &str, text: &str) -> String {
    if color {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

/// Renders `path` relative to `base` (canonicalizing both when possible) so
/// `smells init` shows `.gitignore` / `.git/hooks/pre-commit` instead of long absolute paths.
fn display_path(path: &Path, base: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(base)
        && !rel.as_os_str().is_empty()
    {
        return rel.display().to_string();
    }
    if let (Ok(canon_path), Ok(canon_base)) = (fs::canonicalize(path), fs::canonicalize(base))
        && let Ok(rel) = canon_path.strip_prefix(&canon_base)
        && !rel.as_os_str().is_empty()
    {
        return rel.display().to_string();
    }
    path.display().to_string()
}

fn init_row(color: bool, badge: &str, badge_code: &str, label: &str, detail: &str) -> String {
    format!(
        "  {} {:<10} {detail}",
        paint_init(color, badge_code, badge),
        label,
    )
}

fn policy_summary_line(outcome: &InitOutcome, base: &Path) -> String {
    let shown = display_path(&outcome.policy_path, base);
    match outcome.policy_action {
        PolicyAction::Created => format!("wrote {shown}"),
        PolicyAction::Overwritten => format!("overwrote {shown} (--force)"),
        PolicyAction::Kept => format!("kept existing {shown} (pass --force to overwrite)"),
    }
}

fn gitignore_summary_line(outcome: &InitOutcome, base: &Path) -> String {
    let shown = display_path(&outcome.gitignore_path, base);
    if outcome.gitignore_added.is_empty() {
        format!("{shown} already ignores smells artifacts")
    } else {
        format!("added {} to {shown}", outcome.gitignore_added.join(", "))
    }
}

fn hook_summary_line(hook: &HookOutcome, base: &Path) -> String {
    let shown = display_path(&hook.path, base);
    match hook.action {
        HookAction::Created => format!("installed {shown} ({})", hook.command),
        HookAction::Appended => format!("appended `{}` to {shown}", hook.command),
        HookAction::AlreadyConfigured => format!("{shown} already runs smells"),
    }
}

fn write_incomplete_rule_lines(out: &mut String, preflight: &Preflight, color: bool) {
    let detail = format!(
        "{} source file(s) scan with this policy, but {} rule(s) cannot run yet; `smells check` reports them as incomplete until this is fixed:",
        preflight.files,
        preflight.incomplete_rules.len()
    );
    let _ = writeln!(out, "{}", init_row(color, "!", "33", "scan", &detail));
    for incomplete in &preflight.incomplete_rules {
        let _ = writeln!(
            out,
            "                 {}: {}",
            incomplete.rule, incomplete.reason
        );
    }
}

fn write_preflight_lines(out: &mut String, preflight: &Preflight, color: bool) {
    for exclusion in &preflight.excluded {
        let detail = format!(
            "added `{}` to exclude_directories: {} {}, so that fixture folder is not scanned",
            exclusion.directory, exclusion.file, exclusion.reason
        );
        let _ = writeln!(out, "{}", init_row(color, "✓", "32", "exclude", &detail));
    }
    if let Some(pairs) = &preflight.pairs {
        let detail = format!(
            "raised limits.maximum_pairs {} -> {}: this repository's largest similarity join needs {} exact comparisons (2x headroom for growth; rules and thresholds are unchanged)",
            pairs.starter, pairs.limit, pairs.needed
        );
        let _ = writeln!(out, "{}", init_row(color, "✓", "32", "limits", &detail));
    }
    match &preflight.error {
        None if preflight.files == 0 => {
            let _ = writeln!(
                out,
                "{}",
                init_row(
                    color,
                    "✓",
                    "32",
                    "scan",
                    "no source files yet; the scan starts once there are some"
                )
            );
        }
        None if preflight.incomplete_rules.is_empty() => {
            let detail = format!(
                "{} source file(s) scan cleanly with this policy",
                preflight.files
            );
            let _ = writeln!(out, "{}", init_row(color, "✓", "32", "scan", &detail));
        }
        None => write_incomplete_rule_lines(out, preflight, color),
        Some(error) => {
            let detail = format!("smells cannot scan this repository with this policy: {error}");
            let _ = writeln!(out, "{}", init_row(color, "✗", "31", "scan", &detail));
        }
    }
}

fn write_aligned_steps(out: &mut String, steps: &[(String, &str)], color: bool) {
    let width = steps.iter().map(|(cmd, _)| cmd.len()).max().unwrap_or(0);
    for (index, (cmd, comment)) in steps.iter().enumerate() {
        let padding = " ".repeat(width.saturating_sub(cmd.len()) + 2);
        let _ = writeln!(
            out,
            "  {}. {cmd}{padding}{}",
            index + 1,
            paint_init(color, "2", &format!("# {comment}")),
        );
    }
}

#[cfg(test)]
pub(crate) fn format_outcome(outcome: &InitOutcome, options: &InitOptions) -> String {
    format_outcome_styled(outcome, options, false)
}

pub(crate) fn format_outcome_styled(
    outcome: &InitOutcome,
    options: &InitOptions,
    color: bool,
) -> String {
    let base = input::repository_root_of(&options.path).unwrap_or_else(|_| options.path.clone());
    let mut out = format!(
        "{}\n",
        paint_init(
            color,
            "1;36",
            &format!("smells init ({})", outcome.rule_pack)
        )
    );
    match &outcome.kept_policy_error {
        None => {
            let detail = policy_summary_line(outcome, &base);
            let _ = writeln!(out, "{}", init_row(color, "✓", "32", "policy", &detail));
        }
        Some(error) => {
            let detail = format!(
                "kept existing {}, but smells cannot use it: {error}",
                display_path(&outcome.policy_path, &base)
            );
            let _ = writeln!(out, "{}", init_row(color, "✗", "31", "policy", &detail));
        }
    }
    if let Some(preflight) = &outcome.preflight {
        write_preflight_lines(&mut out, preflight, color);
    }
    let gitignore_detail = gitignore_summary_line(outcome, &base);
    let _ = writeln!(
        out,
        "{}",
        init_row(color, "✓", "32", "gitignore", &gitignore_detail)
    );
    if let Some(hook) = &outcome.hook {
        let hook_detail = hook_summary_line(hook, &base);
        let _ = writeln!(out, "{}", init_row(color, "✓", "32", "hook", &hook_detail));
    }
    append_init_next_steps(&mut out, outcome, options, color);
    out
}

fn append_init_next_steps(
    out: &mut String,
    outcome: &InitOutcome,
    options: &InitOptions,
    color: bool,
) {
    let path_arg = if options.path == Path::new(".") {
        String::new()
    } else {
        format!(" --path {}", doctor::shell_path(&options.path))
    };
    let _ = writeln!(out, "\n{}", paint_init(color, "1", "Next steps"));
    if outcome.kept_policy_error.is_some() {
        let _ = writeln!(
            out,
            "  1. smells policy upgrade{path_arg}   {}\n  2. if the error remains, fix it above or rerun `smells init{path_arg} --force` to replace it with the starter policy",
            paint_init(
                color,
                "2",
                "# move it to this scanner's rule contracts, keeping your modes and values"
            )
        );
        return;
    }
    if preflight_error(outcome).is_some() {
        let _ = writeln!(
            out,
            "  1. fix the ✗ scan error above; `smells check` fails the same way until it is fixed\n  2. smells doctor{path_arg}          {}",
            paint_init(
                color,
                "2",
                "# confirm the repository scans, then check its health"
            )
        );
        return;
    }
    let filter_args = selection_flags(&options.selection);
    let mut steps = vec![
        (
            format!("smells doctor{path_arg}{filter_args}"),
            "check codebase health and smell burn rate",
        ),
        (
            format!("smells check{path_arg}{filter_args}"),
            "run the full scan and write smells-findings.log",
        ),
    ];
    if outcome.hook.is_none() {
        steps.push((
            format!("smells init{path_arg} --hook"),
            "install a pre-commit hook that blocks only new smells",
        ));
    }
    write_aligned_steps(out, &steps, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_lines_name_every_change_and_never_claim_a_clean_scan_that_is_not() {
        use preflight::{Exclusion, IncompleteRule, PairSizing};
        let render = |preflight: Preflight| {
            let mut out = String::new();
            write_preflight_lines(&mut out, &preflight, false);
            out
        };
        let changed = render(Preflight {
            files: 3,
            excluded: vec![Exclusion {
                directory: "snapshots".into(),
                file: "tests/snapshots/a.rs".into(),
                reason: "is not UTF-8 text",
            }],
            pairs: Some(PairSizing {
                starter: 100_000,
                needed: 205_295,
                limit: 450_000,
            }),
            ..Preflight::default()
        });
        assert!(changed.contains("✓ exclude    added `snapshots` to exclude_directories: tests/snapshots/a.rs is not UTF-8 text"));
        assert!(changed.contains("raised limits.maximum_pairs 100000 -> 450000"));
        assert!(changed.contains("205295 exact comparisons"));
        assert!(changed.contains("✓ scan       3 source file(s) scan cleanly"));

        assert!(render(Preflight::default()).contains("no source files yet"));
        let incomplete = render(Preflight {
            files: 1,
            incomplete_rules: vec![IncompleteRule {
                rule: "rust.divergent_change".into(),
                reason: "Git history is unavailable for built-in collector".into(),
            }],
            ..Preflight::default()
        });
        assert!(incomplete.contains(
            "! scan       1 source file(s) scan with this policy, but 1 rule(s) cannot run yet"
        ));
        assert!(incomplete.contains("rust.divergent_change: Git history is unavailable"));
        assert!(!incomplete.contains("cleanly"));
        let failed = render(Preflight {
            files: 1,
            error: Some("src/lib.rs does not parse".into()),
            ..Preflight::default()
        });
        assert!(failed.contains("✗ scan       smells cannot scan this repository with this policy: src/lib.rs does not parse"));
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("smells-init-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn init_git(dir: &Path) {
        let status = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn init_infers_language_writes_policy_and_updates_gitignore_idempotently() {
        let dir = temp_dir("infer");
        fs::write(dir.join("pyproject.toml"), "[project]\nname = \"demo\"\n").unwrap();
        let options = InitOptions {
            path: dir.clone(),
            ..InitOptions::default()
        };
        let first = apply(&options).unwrap();
        assert_eq!(first.rule_pack, "python-v1");
        assert_eq!(first.policy_action, PolicyAction::Created);
        assert_eq!(
            first.gitignore_added,
            vec!["smells-findings.log", "smells-report.json", "lcov.info"]
        );
        assert!(dir.join("quality-policy.json").is_file());
        let first_text = format_outcome(&first, &options);
        assert!(first_text.contains("wrote "), "{first_text}");
        assert!(first_text.contains("smells init --path"), "{first_text}");
        assert!(first_text.contains("--hook"), "{first_text}");

        // Second run without --force keeps policy and adds nothing to .gitignore.
        fs::write(dir.join("quality-policy.json"), "{\"custom\": true}\n").unwrap();
        let second = apply(&options).unwrap();
        assert_eq!(second.policy_action, PolicyAction::Kept);
        assert!(second.gitignore_added.is_empty());
        assert_eq!(
            fs::read_to_string(dir.join("quality-policy.json")).unwrap(),
            "{\"custom\": true}\n"
        );
        let second_text = format_outcome(&second, &options);
        assert!(second_text.contains("kept existing"), "{second_text}");
        assert!(second_text.contains("already ignores"), "{second_text}");

        // With --force, overwrites policy.
        let forced = apply(&InitOptions {
            force: true,
            ..options
        })
        .unwrap();
        assert_eq!(forced.policy_action, PolicyAction::Overwritten);
        assert!(
            fs::read_to_string(dir.join("quality-policy.json"))
                .unwrap()
                .contains("python-v1")
        );
        let forced_text = format_outcome(
            &forced,
            &InitOptions {
                path: PathBuf::from("."),
                force: true,
                ..InitOptions::default()
            },
        );
        assert!(forced_text.contains("overwrote "), "{forced_text}");
        assert!(forced_text.contains("1. smells doctor  "), "{forced_text}");
        let _ = fs::remove_dir_all(&dir);
    }

    fn hook_opts(path: &Path, rule_pack: Option<&str>, force: bool) -> InitOptions {
        InitOptions {
            path: path.to_path_buf(),
            rule_pack: rule_pack.map(str::to_owned),
            hook: true,
            force,
            selection: policy::SelectionOptions::default(),
        }
    }

    #[test]
    fn init_hook_installs_respects_existing_and_requires_git() {
        let dir = temp_dir("hook");
        fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        let no_git = apply(&hook_opts(&dir, None, false)).unwrap_err();
        assert!(no_git.contains("requires a Git repository"), "{no_git}");
        // Failing closed on --hook must not leave a half-written policy behind.
        assert!(!dir.join("quality-policy.json").exists());

        init_git(&dir);
        let opts = hook_opts(&dir, Some("rust-v1"), false);
        let installed = apply(&opts).unwrap();
        let hook = installed.hook.as_ref().unwrap();
        assert_eq!(hook.action, HookAction::Created);
        assert_eq!(hook.command, "smells check --staged --base HEAD");
        let hook_text = fs::read_to_string(&hook.path).unwrap();
        assert_eq!(
            hook_text,
            "#!/bin/sh\nset -eu\nif git rev-parse --verify HEAD >/dev/null 2>&1; then\n    smells check --staged --base HEAD\nelse\n    smells check --staged\nfi\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                fs::metadata(&hook.path).unwrap().permissions().mode() & 0o111,
                0
            );
        }
        let formatted = format_outcome(&installed, &opts);
        assert!(formatted.contains("installed "), "{formatted}");
        assert!(!formatted.contains("--hook"), "{formatted}");

        // Rerunning reports already configured.
        let rerun_opts = hook_opts(&dir, None, false);
        let again = apply(&rerun_opts).unwrap();
        assert_eq!(
            again.hook.as_ref().unwrap().action,
            HookAction::AlreadyConfigured
        );
        assert!(format_outcome(&again, &rerun_opts).contains("already runs smells"));

        // Existing foreign hook fails closed without --force and appends with --force.
        fs::write(&hook.path, "#!/bin/sh\necho custom").unwrap();
        let conflict = apply(&rerun_opts).unwrap_err();
        assert!(conflict.contains("does not mention smells"), "{conflict}");

        let force_opts = hook_opts(&dir, None, true);
        let appended = apply(&force_opts).unwrap();
        assert_eq!(appended.hook.as_ref().unwrap().action, HookAction::Appended);
        let after = fs::read_to_string(&hook.path).unwrap();
        assert!(after.starts_with("#!/bin/sh\necho custom\n\n# smells pre-commit gate\n"));
        assert!(after.contains("smells check --staged --base HEAD"));
        assert!(format_outcome(&appended, &force_opts).contains("appended "));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_validates_directory_rule_pack_subprojects_and_gitignore_spacing() {
        let dir = temp_dir("errors");
        let missing_err = apply(&InitOptions {
            path: dir.join("missing"),
            ..InitOptions::default()
        })
        .unwrap_err();
        assert!(missing_err.contains("is not a directory"), "{missing_err}");

        let bad_pack = apply(&InitOptions {
            path: dir.clone(),
            rule_pack: Some("go-v1".into()),
            ..InitOptions::default()
        })
        .unwrap_err();
        assert!(bad_pack.contains("unknown rule pack"), "{bad_pack}");

        let unknown_dir = apply(&InitOptions {
            path: dir.clone(),
            ..InitOptions::default()
        })
        .unwrap_err();
        assert!(
            unknown_dir.contains("could not infer a single language"),
            "{unknown_dir}"
        );

        // Monorepo subprojects produce a helpful hint.
        fs::create_dir_all(dir.join("api")).unwrap();
        fs::write(dir.join("api/Cargo.toml"), "").unwrap();
        fs::create_dir_all(dir.join("web")).unwrap();
        fs::write(dir.join("web/package.json"), "{}").unwrap();
        let mono_err = apply(&InitOptions {
            path: dir.clone(),
            ..InitOptions::default()
        })
        .unwrap_err();
        assert!(
            mono_err.contains("api (rust-v1), web (typescript-v1)"),
            "{mono_err}"
        );

        // Explicit --rule-pack works even in an empty/monorepo dir and preserves .gitignore content.
        fs::write(dir.join(".gitignore"), "target/\nsmells-findings.log").unwrap();
        let explicit = apply(&InitOptions {
            path: dir.clone(),
            rule_pack: Some("typescript-v1".into()),
            ..InitOptions::default()
        })
        .unwrap();
        assert_eq!(explicit.rule_pack, "typescript-v1");
        assert_eq!(
            explicit.gitignore_added,
            vec!["smells-report.json", "lcov.info"]
        );
        let gitignore = fs::read_to_string(dir.join(".gitignore")).unwrap();
        assert_eq!(
            gitignore,
            "target/\nsmells-findings.log\n\n# smells generated artifacts\nsmells-report.json\nlcov.info\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_gitignore_entries_handles_empty_and_trailing_blank_lines() {
        assert_eq!(
            append_gitignore_entries("", &["lcov.info"]),
            "# smells generated artifacts\nlcov.info\n"
        );
        assert_eq!(
            append_gitignore_entries("dist/\n\n", &["lcov.info"]),
            "dist/\n\n# smells generated artifacts\nlcov.info\n"
        );
    }

    #[test]
    fn init_respects_git_wildcard_ignores_non_notfound_errors_and_hook_edge_cases() {
        let dir = temp_dir("edge");
        init_git(&dir);
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname=\"e\"\nversion=\"0.1.0\"\n",
        )
        .unwrap();
        // Wildcard `*.log` ignores smells-findings.log via git check-ignore even though
        // the exact line is absent from .gitignore.
        fs::write(dir.join(".gitignore"), "*.log\n").unwrap();
        let outcome = apply(&InitOptions {
            path: dir.clone(),
            ..InitOptions::default()
        })
        .unwrap();
        assert_eq!(
            outcome.gitignore_added,
            vec!["smells-report.json", "lcov.info"]
        );

        // Calling run directly returns Ok(0).
        assert_eq!(
            run(
                &InitOptions {
                    path: dir.clone(),
                    ..InitOptions::default()
                },
                false,
            ),
            Ok(0)
        );

        // Appending to an empty existing hook adds no stray leading blank line, and
        // make_executable on an already-executable file keeps its exec bits.
        let hook_path = dir.join(".git/hooks/pre-commit");
        fs::write(&hook_path, "").unwrap();
        let appended = apply(&InitOptions {
            path: dir.clone(),
            hook: true,
            force: true,
            ..InitOptions::default()
        })
        .unwrap();
        assert_eq!(appended.hook.as_ref().unwrap().action, HookAction::Appended);
        let text = fs::read_to_string(&hook_path).unwrap();
        assert!(text.starts_with("\n# smells pre-commit gate\n"), "{text:?}");
        make_executable(&hook_path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                fs::metadata(&hook_path).unwrap().permissions().mode() & 0o111,
                0
            );
        }

        // Reading a directory as .gitignore fails closed instead of pretending it's NotFound.
        let broken = temp_dir("broken-gitignore");
        fs::create_dir_all(broken.join(".gitignore")).unwrap();
        let err = update_gitignore(&broken).unwrap_err();
        assert!(err.contains("cannot read"), "{err}");
        let _ = fs::remove_dir_all(&broken);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_monorepo_subprojects_pass_policy_and_append_cleanly() {
        let dir = temp_dir("monorepo");
        init_git(&dir);
        fs::create_dir_all(dir.join("api")).unwrap();
        fs::write(dir.join("api/Cargo.toml"), "[package]\nname = \"api\"\n").unwrap();
        fs::create_dir_all(dir.join("web")).unwrap();
        fs::write(dir.join("web/package.json"), "{}").unwrap();
        fs::create_dir_all(dir.join("my svc")).unwrap();
        fs::write(
            dir.join("my svc/pyproject.toml"),
            "[project]\nname = \"svc\"\n",
        )
        .unwrap();

        let api = apply(&hook_opts(&dir.join("api"), None, false)).unwrap();
        let api_hook = api.hook.as_ref().unwrap();
        assert_eq!(api_hook.action, HookAction::Created);
        assert_eq!(
            api_hook.command,
            "smells check --staged --policy api/quality-policy.json --base HEAD"
        );
        let script = fs::read_to_string(&api_hook.path).unwrap();
        assert!(
            script.contains("smells check --staged --policy api/quality-policy.json --base HEAD")
        );
        assert!(script.contains("smells check --staged --policy api/quality-policy.json\n"));

        // Second subproject appends to the existing smells hook without requiring --force.
        let web_opts = hook_opts(&dir.join("web"), None, false);
        let web = apply(&web_opts).unwrap();
        let web_hook = web.hook.as_ref().unwrap();
        assert_eq!(web_hook.action, HookAction::Appended);
        assert_eq!(
            web_hook.command,
            "smells check --staged --policy web/quality-policy.json --base HEAD"
        );
        let formatted_web = format_outcome(&web, &web_opts);
        assert!(
            formatted_web.contains(
                "appended `smells check --staged --policy web/quality-policy.json --base HEAD`"
            ),
            "{formatted_web}"
        );

        // Rerunning an already-wired subproject is idempotent.
        let api_again = apply(&hook_opts(&dir.join("api"), None, false)).unwrap();
        assert_eq!(
            api_again.hook.as_ref().unwrap().action,
            HookAction::AlreadyConfigured
        );

        // Subproject paths with spaces are shell-quoted cleanly.
        let svc = apply(&hook_opts(&dir.join("my svc"), None, false)).unwrap();
        assert_eq!(svc.hook.as_ref().unwrap().action, HookAction::Appended);
        let full_script = fs::read_to_string(&api_hook.path).unwrap();
        assert!(
            full_script.contains(
                "smells check --staged --policy 'my svc/quality-policy.json' --base HEAD"
            ),
            "{full_script}"
        );

        // Unrelated foreign hook still fails closed and names the exact subproject command.
        fs::write(&api_hook.path, "#!/bin/sh\necho custom\n").unwrap();
        let err = apply(&hook_opts(&dir.join("api"), None, false)).unwrap_err();
        assert!(
            err.contains("smells check --staged --policy api/quality-policy.json --base HEAD"),
            "{err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_reads_existing_policy_pack_in_multi_manifest_repo() {
        let dir = temp_dir("multi-manifest-existing-policy");
        init_git(&dir);
        fs::write(dir.join("Cargo.toml"), "[package]\nname = \"pkg\"\n").unwrap();
        fs::write(dir.join("pyproject.toml"), "[project]\nname = \"pkg\"\n").unwrap();
        fs::write(dir.join("package.json"), "{}").unwrap();
        fs::write(
            dir.join("quality-policy.json"),
            include_str!("../examples/quality-policy.json"),
        )
        .unwrap();

        let outcome = apply(&hook_opts(&dir, None, false)).unwrap();
        assert_eq!(outcome.rule_pack, "rust-v1");
        assert_eq!(outcome.policy_action, PolicyAction::Kept);
        assert_eq!(outcome.hook.as_ref().unwrap().action, HookAction::Created);

        // Corrupt existing policy falls back to normal ambiguity error instead of panicking.
        fs::write(dir.join("quality-policy.json"), "not json").unwrap();
        assert!(apply(&hook_opts(&dir, None, false)).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_reuses_an_existing_standard_policy_file_instead_of_adding_a_second() {
        let dir = temp_dir("existing-smells-policy");
        init_git(&dir);
        fs::create_dir_all(dir.join("backend")).unwrap();
        fs::write(
            dir.join("backend/pyproject.toml"),
            "[project]\nname = \"api\"\n",
        )
        .unwrap();
        let custom = include_str!("../examples/python-quality-policy.json");
        fs::write(dir.join("backend/smells-policy.json"), custom).unwrap();

        let outcome = apply(&hook_opts(&dir.join("backend"), None, false)).unwrap();
        assert_eq!(outcome.policy_path, dir.join("backend/smells-policy.json"));
        assert_eq!(outcome.policy_action, PolicyAction::Kept);
        assert_eq!(outcome.rule_pack, "python-v1");
        assert_eq!(outcome.kept_policy_error, None);
        assert!(!dir.join("backend/quality-policy.json").exists());
        assert_eq!(
            outcome.hook.as_ref().unwrap().command,
            "smells check --staged --policy backend/smells-policy.json --base HEAD"
        );
        assert_eq!(
            doctor::standard_policy_files(&dir.join("backend")),
            vec!["smells-policy.json"]
        );

        // At the repository root a non-default name still needs an explicit --policy,
        // because `smells check` only finds quality-policy.json by itself.
        fs::write(dir.join("pyproject.toml"), "[project]\nname = \"root\"\n").unwrap();
        fs::write(dir.join("python-quality-policy.json"), custom).unwrap();
        let root = apply(&hook_opts(&dir, None, true)).unwrap();
        assert_eq!(root.policy_path, dir.join("python-quality-policy.json"));
        assert_eq!(root.policy_action, PolicyAction::Overwritten);
        assert_eq!(
            root.hook.as_ref().unwrap().command,
            "smells check --staged --policy python-quality-policy.json --base HEAD"
        );

        // A kept policy the scanner would reject is reported, not shown as a green tick.
        let stale = custom.replace(
            &format!("\"scanner_version\": \"{}\"", env!("CARGO_PKG_VERSION")),
            "\"scanner_version\": \"0.0.1\"",
        );
        assert_ne!(stale, custom);
        fs::write(dir.join("backend/smells-policy.json"), &stale).unwrap();
        let options = hook_opts(&dir.join("backend"), None, false);
        let kept = apply(&options).unwrap();
        let error = kept.kept_policy_error.as_deref().unwrap();
        assert!(error.contains("policy pins 0.0.1"), "{error}");
        let text = format_outcome(&kept, &options);
        assert!(text.contains("  ✗ policy     kept existing"), "{text}");
        assert!(
            text.contains("rerun `smells init --path ") && text.contains(" --force` to replace it"),
            "{text}"
        );
        assert!(!text.contains("smells doctor"), "{text}");

        // Two standard files are ambiguous: refuse instead of guessing which one gates.
        fs::write(dir.join("backend/quality-policy.json"), custom).unwrap();
        let err = apply(&hook_opts(&dir.join("backend"), None, false)).unwrap_err();
        assert!(
            err.contains("multiple policy files found")
                && err.contains("quality-policy.json, smells-policy.json"),
            "{err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_hook_supports_category_and_smell_filters_and_fails_closed() {
        let dir = temp_dir("hook-filters");
        init_git(&dir);
        fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();

        let bloaters = policy::SelectionOptions {
            only_groups: vec!["bloaters".into()],
            ..policy::SelectionOptions::default()
        };
        // Without --hook, filters fail closed.
        let no_hook = apply(&InitOptions {
            path: dir.clone(),
            hook: false,
            selection: bloaters.clone(),
            ..InitOptions::default()
        })
        .unwrap_err();
        assert!(no_hook.contains("require --hook"), "{no_hook}");
        assert!(!dir.join("quality-policy.json").exists());

        // Unknown smell fails closed before writing hook or policy.
        let bad_smell = apply(&InitOptions {
            path: dir.clone(),
            hook: true,
            selection: policy::SelectionOptions {
                only_smells: vec!["not-a-smell".into()],
                ..policy::SelectionOptions::default()
            },
            ..InitOptions::default()
        })
        .unwrap_err();
        assert!(bad_smell.contains("unknown smell"), "{bad_smell}");
        assert!(!dir.join(".git/hooks/pre-commit").exists());

        // With --hook --bloaters, writes the filtered pre-commit hook and matching next steps.
        let opts = InitOptions {
            path: dir.clone(),
            hook: true,
            selection: bloaters,
            ..InitOptions::default()
        };
        let created = apply(&opts).unwrap();
        let hook = created.hook.as_ref().unwrap();
        assert_eq!(hook.action, HookAction::Created);
        assert_eq!(hook.command, "smells check --staged --bloaters --base HEAD");
        let script = fs::read_to_string(&hook.path).unwrap();
        assert!(script.contains("smells check --staged --bloaters --base HEAD"));
        assert!(script.contains("smells check --staged --bloaters\n"));
        let summary = format_outcome(&created, &opts);
        assert!(summary.contains("smells doctor --path "), "{summary}");
        assert!(
            summary.contains("--bloaters  # check codebase health"),
            "{summary}"
        );
        assert!(
            summary.contains("--bloaters   # run the full scan"),
            "{summary}"
        );
        let colored = format_outcome_styled(&created, &opts, true);
        assert!(
            colored.contains("\x1b[1;36msmells init (rust-v1)\x1b[0m"),
            "{colored}"
        );
        assert!(colored.contains("\x1b[32m✓\x1b[0m"), "{colored}");
        assert!(colored.contains("wrote quality-policy.json"), "{colored}");
        assert!(
            colored.contains("installed .git/hooks/pre-commit"),
            "{colored}"
        );
        assert_eq!(
            display_path(Path::new("/outside/file.json"), Path::new("/repo")),
            "/outside/file.json"
        );
        assert_eq!(
            display_path(Path::new("/repo"), Path::new("/repo")),
            "/repo"
        );

        // Rerunning with the same filter is idempotent.
        let again = apply(&opts).unwrap();
        assert_eq!(
            again.hook.as_ref().unwrap().action,
            HookAction::AlreadyConfigured
        );

        // Switching to a different root filter without --force fails closed.
        let other = apply(&InitOptions {
            path: dir.clone(),
            hook: true,
            selection: policy::SelectionOptions {
                only_groups: vec!["couplers".into()],
                ..policy::SelectionOptions::default()
            },
            ..InitOptions::default()
        })
        .unwrap_err();
        assert!(
            other.contains("already runs smells with a different command"),
            "{other}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
