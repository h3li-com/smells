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

use crate::{doctor, input};

const GITIGNORE_ARTIFACTS: [&str; 3] = ["smells-findings.log", "smells-report.json", "lcov.info"];

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct InitOptions {
    pub path: PathBuf,
    pub rule_pack: Option<String>,
    pub hook: bool,
    pub force: bool,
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
    pub gitignore_path: PathBuf,
    pub gitignore_added: Vec<&'static str>,
    pub hook: Option<HookOutcome>,
}

pub(crate) fn run(options: &InitOptions) -> Result<u8, String> {
    let outcome = apply(options)?;
    print!("{}", format_outcome(&outcome, options));
    Ok(0)
}

pub(crate) fn apply(options: &InitOptions) -> Result<InitOutcome, String> {
    if !options.path.is_dir() {
        return Err(format!("{} is not a directory", options.path.display()));
    }
    let (rule_pack, policy_text) = resolve_starter(&options.path, options.rule_pack.as_deref())?;
    let hook = if options.hook {
        Some(install_pre_commit_hook(&options.path, options.force)?)
    } else {
        None
    };
    let policy_path = options.path.join("quality-policy.json");
    let policy_action = write_policy(&policy_path, policy_text, options.force)?;
    let (gitignore_path, gitignore_added) = update_gitignore(&options.path)?;
    Ok(InitOutcome {
        rule_pack,
        policy_path,
        policy_action,
        gitignore_path,
        gitignore_added,
        hook,
    })
}

fn existing_policy_pack(root: &Path) -> Option<(&'static str, &'static str)> {
    let text = fs::read_to_string(root.join("quality-policy.json")).ok()?;
    let registry = crate::policy::registry_for_policy(&text).ok()?;
    doctor::starter_policy_by_pack(&registry.rule_pack)
}

fn resolve_starter(
    root: &Path,
    explicit_pack: Option<&str>,
) -> Result<(&'static str, &'static str), String> {
    if let Some(pack) = explicit_pack {
        return doctor::starter_policy_by_pack(pack).ok_or_else(|| {
            format!("unknown rule pack `{pack}`; choose rust-v1, python-v1, or typescript-v1")
        });
    }
    if let Some(starter) = existing_policy_pack(root) {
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

fn repo_relative_policy(root: &Path) -> Option<String> {
    let repo_root = input::repository_root_of(root)
        .ok()
        .and_then(|path| fs::canonicalize(path).ok())?;
    let target = fs::canonicalize(root).ok()?;
    let rel = target.strip_prefix(&repo_root).ok()?;
    if rel.as_os_str().is_empty() {
        return None;
    }
    Some(
        rel.join("quality-policy.json")
            .to_string_lossy()
            .replace('\\', "/"),
    )
}

fn policy_flag(policy_rel: Option<&str>) -> String {
    match policy_rel {
        Some(rel) => format!(" --policy {}", doctor::shell_word(rel)),
        None => String::new(),
    }
}

fn hook_command(policy_rel: Option<&str>) -> String {
    format!(
        "smells check --staged{} --base HEAD",
        policy_flag(policy_rel)
    )
}

fn hook_body(policy_rel: Option<&str>) -> String {
    let flag = policy_flag(policy_rel);
    format!(
        "if git rev-parse --verify HEAD >/dev/null 2>&1; then\n    smells check --staged{flag} --base HEAD\nelse\n    smells check --staged{flag}\nfi"
    )
}

fn hook_already_runs(existing: &str, policy_rel: Option<&str>) -> bool {
    match policy_rel {
        Some(rel) => existing.contains(&format!("--policy {}", doctor::shell_word(rel))),
        None => existing.contains("smells"),
    }
}

fn install_pre_commit_hook(root: &Path, force: bool) -> Result<HookOutcome, String> {
    let hook_path = git_pre_commit_hook_path(root)?;
    let policy_rel = repo_relative_policy(root);
    let command = hook_command(policy_rel.as_deref());
    if !hook_path.exists() {
        return create_new_hook(hook_path, policy_rel.as_deref(), command);
    }
    let existing = fs::read_to_string(&hook_path)
        .map_err(|error| format!("cannot read {}: {error}", hook_path.display()))?;
    if hook_already_runs(&existing, policy_rel.as_deref()) {
        return Ok(HookOutcome {
            path: hook_path,
            action: HookAction::AlreadyConfigured,
            command,
        });
    }
    if !force && !existing.contains("smells") {
        return Err(format!(
            "{} already exists and does not mention smells; add `{command}` to it or rerun with --force to append",
            hook_path.display()
        ));
    }
    append_to_existing_hook(hook_path, existing, policy_rel.as_deref(), command)
}

fn create_new_hook(
    hook_path: PathBuf,
    policy_rel: Option<&str>,
    command: String,
) -> Result<HookOutcome, String> {
    if let Some(parent) = hook_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let script = format!("#!/bin/sh\nset -eu\n{}\n", hook_body(policy_rel));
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
    command: String,
) -> Result<HookOutcome, String> {
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    let body = hook_body(policy_rel);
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

fn policy_summary_line(outcome: &InitOutcome) -> String {
    match outcome.policy_action {
        PolicyAction::Created => format!("wrote {}", outcome.policy_path.display()),
        PolicyAction::Overwritten => {
            format!("overwrote {} (--force)", outcome.policy_path.display())
        }
        PolicyAction::Kept => format!(
            "kept existing {} (pass --force to overwrite)",
            outcome.policy_path.display()
        ),
    }
}

fn gitignore_summary_line(outcome: &InitOutcome) -> String {
    if outcome.gitignore_added.is_empty() {
        format!(
            "{} already ignores smells artifacts",
            outcome.gitignore_path.display()
        )
    } else {
        format!(
            "added {} to {}",
            outcome.gitignore_added.join(", "),
            outcome.gitignore_path.display()
        )
    }
}

fn hook_summary_line(hook: &HookOutcome) -> String {
    match hook.action {
        HookAction::Created => format!("installed {} ({})", hook.path.display(), hook.command),
        HookAction::Appended => format!("appended `{}` to {}", hook.command, hook.path.display()),
        HookAction::AlreadyConfigured => format!("{} already runs smells", hook.path.display()),
    }
}

pub(crate) fn format_outcome(outcome: &InitOutcome, options: &InitOptions) -> String {
    let mut out = format!("smells init ({})\n", outcome.rule_pack);
    let _ = writeln!(out, "  ✓ policy     {}", policy_summary_line(outcome));
    let _ = writeln!(out, "  ✓ gitignore  {}", gitignore_summary_line(outcome));
    if let Some(hook) = &outcome.hook {
        let _ = writeln!(out, "  ✓ hook       {}", hook_summary_line(hook));
    }
    let path_arg = if options.path == Path::new(".") {
        String::new()
    } else {
        format!(" --path {}", doctor::shell_path(&options.path))
    };
    out.push_str("\nNext steps\n");
    let _ = writeln!(
        out,
        "  1. smells doctor{path_arg}          # check codebase health and smell burn rate"
    );
    let _ = writeln!(
        out,
        "  2. smells check{path_arg}           # run the full scan and write smells-findings.log"
    );
    if outcome.hook.is_none() {
        let _ = writeln!(
            out,
            "  3. smells init{path_arg} --hook     # install a pre-commit hook that blocks only new smells"
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
            rule_pack: None,
            hook: false,
            force: false,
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
                rule_pack: None,
                hook: false,
                force: true,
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
            rule_pack: None,
            hook: false,
            force: false,
        })
        .unwrap_err();
        assert!(missing_err.contains("is not a directory"), "{missing_err}");

        let bad_pack = apply(&InitOptions {
            path: dir.clone(),
            rule_pack: Some("go-v1".into()),
            hook: false,
            force: false,
        })
        .unwrap_err();
        assert!(bad_pack.contains("unknown rule pack"), "{bad_pack}");

        let unknown_dir = apply(&InitOptions {
            path: dir.clone(),
            rule_pack: None,
            hook: false,
            force: false,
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
            rule_pack: None,
            hook: false,
            force: false,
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
            hook: false,
            force: false,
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
            rule_pack: None,
            hook: false,
            force: false,
        })
        .unwrap();
        assert_eq!(
            outcome.gitignore_added,
            vec!["smells-report.json", "lcov.info"]
        );

        // Calling run directly returns Ok(0).
        assert_eq!(
            run(&InitOptions {
                path: dir.clone(),
                rule_pack: None,
                hook: false,
                force: false,
            }),
            Ok(0)
        );

        // Appending to an empty existing hook adds no stray leading blank line, and
        // make_executable on an already-executable file keeps its exec bits.
        let hook_path = dir.join(".git/hooks/pre-commit");
        fs::write(&hook_path, "").unwrap();
        let appended = apply(&InitOptions {
            path: dir.clone(),
            rule_pack: None,
            hook: true,
            force: true,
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

        let api = apply(&InitOptions {
            path: dir.join("api"),
            rule_pack: None,
            hook: true,
            force: false,
        })
        .unwrap();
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
        let web = apply(&InitOptions {
            path: dir.join("web"),
            rule_pack: None,
            hook: true,
            force: false,
        })
        .unwrap();
        let web_hook = web.hook.as_ref().unwrap();
        assert_eq!(web_hook.action, HookAction::Appended);
        assert_eq!(
            web_hook.command,
            "smells check --staged --policy web/quality-policy.json --base HEAD"
        );
        let formatted_web = format_outcome(
            &web,
            &InitOptions {
                path: dir.join("web"),
                rule_pack: None,
                hook: true,
                force: false,
            },
        );
        assert!(
            formatted_web.contains(
                "appended `smells check --staged --policy web/quality-policy.json --base HEAD`"
            ),
            "{formatted_web}"
        );

        // Rerunning an already-wired subproject is idempotent.
        let api_again = apply(&InitOptions {
            path: dir.join("api"),
            rule_pack: None,
            hook: true,
            force: false,
        })
        .unwrap();
        assert_eq!(
            api_again.hook.as_ref().unwrap().action,
            HookAction::AlreadyConfigured
        );

        // Subproject paths with spaces are shell-quoted cleanly.
        let svc = apply(&InitOptions {
            path: dir.join("my svc"),
            rule_pack: None,
            hook: true,
            force: false,
        })
        .unwrap();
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
        let err = apply(&InitOptions {
            path: dir.join("api"),
            rule_pack: None,
            hook: true,
            force: false,
        })
        .unwrap_err();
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
}
