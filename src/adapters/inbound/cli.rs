use std::{
    fmt::{self, Write as _},
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

use super::coverage_prompt::Terminal;
use crate::{
    adapters::outbound::coverage_tool,
    burn_rate,
    core::{
        model::{ScanRequest, ScanTarget},
        ports::inbound::Scanner,
    },
    coverage, doctor, init, metrics, policy, policy_upgrade, report,
};

const HELP_OVERVIEW: &str = "\
smells — deterministic code-smell scanner for Rust, Python, and TypeScript

What is smells?
  smells is an offline, zero-LLM static analyzer implementing all 23 canonical
  Refactoring Guru code smells across 5 categories. It inspects source ASTs,
  Git history, and optional LCOV coverage against a versioned quality-policy.json.
  Humans get concise, structured terminal output; coding agents get a complete,
  lossless smells-findings.log with exact file:line:col locations and guidance.

Quick start:
  1. smells init --hook     Create quality-policy.json, update .gitignore, install pre-commit hook
  2. smells doctor          See codebase health score, all 23 smells, hotspots, and burn rate
  3. smells check           Run the gate and write the lossless Finding Log (smells-findings.log)

Commands:
  smells init               Set up quality-policy.json, .gitignore, and optional pre-commit hook
  smells doctor             Read-only health scorecard, governance preflight, and burn rate
  smells check              Enforce quality-policy.json on the repo or staged changes
  smells catalog            List all 5 categories, 23 canonical smells, and their rule IDs
  smells policy show        Print resolved rules, active modes, and when-to-ignore guidance
  smells policy upgrade     Update policy rule contracts to this scanner, keeping modes & values
  smells contracts validate Validate quality-policy.json against the bundled rule-pack contract
  smells rules              Print the full rule-pack registry JSON
  smells --version          Print the scanner version

smells doctor vs. smells check:
  smells doctor  Read-only diagnostic (exits 0 unless setup/scan errors occur). Shows your
                 0-100 health score, governance checks, category scorecard, top hotspot files,
                 and burndown / maturation trends — works even before creating a policy file.
  smells check   Enforcement gate (exits 1 on blocking smells). Writes smells-findings.log for
                 agents and prints a scannable verdict, lifetime burn rate, and top blockers.
                 Pass --base REF (or --staged --base HEAD) to ratchet only new/worsened smells.

The 5 smell categories and 23 canonical smells:
  Bloaters (--bloaters)
    long-method, large-class, primitive-obsession, long-parameter-list, data-clumps
  Object-Orientation Abusers (--oo-abusers | --object-orientation-abusers)
    alternative-classes-with-different-interfaces, refused-bequest, switch-statements,
    temporary-field
  Change Preventers (--change-preventers)
    divergent-change, parallel-inheritance-hierarchies, shotgun-surgery
  Dispensables (--dispensables)
    comments, duplicate-code, data-class, dead-code, lazy-class, speculative-generality
  Couplers (--couplers)
    feature-envy, inappropriate-intimacy, incomplete-library-class, message-chains, middle-man

Filtering by category or smell (works with doctor, check, policy show, and init --hook):
  --bloaters | --oo-abusers | --change-preventers | --dispensables | --couplers
  --category NAME           Filter to one or more categories (repeatable; --category=NAME works)
  --smell NAME              Filter to one or more canonical smell IDs (repeatable; --smell=NAME works)
  --no-color                Disable ANSI terminal color (also respects NO_COLOR)
  Examples:
    smells doctor --bloaters
    smells check --bloaters --couplers
    smells check --smell=long-method --smell=duplicate-code
    smells init --hook --bloaters

Anatomy of a finding & the Finding Log (smells-findings.log):
  F000001 | blocking | rust.function_lines | src/app.rs:42:1 — Long Method (`run`: function lines 142, matches > 100)
  - ID & severity: F000001 (blocking = mode required, review = mode report, ignored = suppressed), E000001 (error)
  - Rule & location: rule ID from quality-policy.json + exact path:line:column
  - Evidence: symbol name, measured metric value vs. policy threshold
  - Lifetime burn rate: debt trajectory (blockers, review, pace, ETA) since adoption/baseline
  - Finding Log: starts with an Issue Index pointing to full detail blocks (source excerpt,
    evidence payload, and when-to-ignore guidance) so agents never miss context

Pre-commit hook (smells init --hook):
  Installs .git/hooks/pre-commit running `smells check --staged [filters] --base HEAD`.
  Blocks only newly introduced or worsened smells (never legacy debt) and skips instantly
  when staged changes do not touch scanned source files, manifests, migrations, or the policy.

Exit codes:
  0  Clean or only non-blocking review signals
  1  Blocking smell findings or policy regressions
  2  Configuration, parse, coverage, or git-history error (incomplete scan)

Run `smells <command> --help` for options and examples.";

const HELP_INIT: &str = "\
smells init [--path DIR] [--rule-pack rust-v1|python-v1|typescript-v1] [--hook] [--force] [category/smell filters]

Offline one-command setup for a repository:
  - Writes quality-policy.json from the embedded starter policy for the detected language
  - Adds smells-findings.log, smells-report.json, and lcov.info to .gitignore
  - With --hook, installs a Git pre-commit hook running `smells check --staged [filters] --base HEAD`
    (blocks only newly introduced smells; never fails on legacy debt)

Options:
  --path DIR          Target project directory (default: .)
  --rule-pack PACK    Choose starter pack explicitly (rust-v1, python-v1, typescript-v1)
  --hook              Install or verify .git/hooks/pre-commit
  --force             Overwrite an existing quality-policy.json or append to an existing hook

Category & smell filters (require --hook; written into .git/hooks/pre-commit):
  --bloaters | --oo-abusers | --object-orientation-abusers | --change-preventers | --dispensables | --couplers
  --category NAME     Filter hook to a category (repeatable)
  --smell NAME        Filter hook to a canonical smell ID (repeatable)

Examples:
  smells init --hook
  smells init --hook --bloaters
  smells init --hook --smell long-method --smell long-parameter-list
  smells init --path services/api --rule-pack python-v1 --hook";

const HELP_DOCTOR: &str = "\
smells doctor [--path DIR] [--policy FILE] [--coverage LCOV] [--base REF] [--no-prompt] [--format table|json] [category/smell filters]

Read-only health check and governance preflight:
  - Checks policy, LCOV coverage, Git history, suppressions, AGENTS.md, CODEOWNERS, .gitignore, pre-commit hook
  - Scores codebase health (0-100) across all 5 smell categories (or only the filtered categories/smells)
  - Tracks smell burn rate against --base, origin/main, or a recent historical checkpoint

Options:
  --path DIR          Directory to inspect (default: .)
  --policy FILE       Explicit policy file (otherwise uses local policy or inferred starter)
  --coverage LCOV     LCOV file for exact CRAP scores (auto-discovers lcov.info / coverage/lcov.info / target/llvm-cov/lcov.info)
  --base REF          Git ref to measure burn rate and burndown against
  --no-prompt         Skip interactive coverage-generation offer (or set SMELLS_NO_PROMPT=1)
  --format table|json Output format (default: table)

Category & smell filters:
  --bloaters | --oo-abusers | --object-orientation-abusers | --change-preventers | --dispensables | --couplers
  --category NAME     Filter to a smell category (repeatable)
  --smell NAME        Filter to a canonical smell ID (repeatable)
  --group NAME | --only-group NAME | --all-groups | --no-default-groups | --no-group NAME

Examples:
  smells doctor
  smells doctor --bloaters
  smells doctor --smell long-method --smell feature-envy
  smells doctor --base origin/main
  smells doctor --coverage lcov.info --format json";

const HELP_CHECK: &str = "\
smells check [--path DIR | --staged] [--policy FILE] [--base REF] [--evidence FILE] [--coverage LCOV] [--no-prompt] [--format table|json] [--report FILE] [--log FILE] [category/smell filters]

Scan source code against quality-policy.json.
  - Defaults to --path . and quality-policy.json in that directory.
  - Without --format, writes the complete lossless Finding Log for agents to smells-findings.log
    and prints a structured verdict, lifetime burn rate, and top blocking findings to stdout.
  - With --base REF (or --staged --base HEAD), ratchets against the base commit so only new
    or worsened blocking smells fail the check while legacy debt stays non-blocking.
  - The hook form, --staged --base HEAD with the default output, skips the scan when no
    staged change touches a scanned source, manifest, migration file, link, or the policy.
  - Without --coverage (on --path without --base), auto-discovers lcov.info, coverage/lcov.info,
    or target/llvm-cov/lcov.info, and at a terminal offers to run the project's coverage tool.

Category & smell filters:
  --bloaters | --oo-abusers | --object-orientation-abusers | --change-preventers | --dispensables | --couplers
  --category NAME     Filter to a smell category (repeatable)
  --smell NAME        Filter to a canonical smell ID (repeatable)
  --group NAME | --only-group NAME | --all-groups | --no-default-groups | --no-group NAME

Exit codes:
  0  Passed (no blocking smells or regressions)
  1  Blocked (one or more blocking findings)
  2  Scan error (missing policy, syntax error, stale coverage, or invalid flags)

Examples:
  smells check
  smells check --bloaters
  smells check --smell long-method --smell duplicate-code
  smells check --staged --base HEAD
  smells check --base origin/main --coverage lcov.info
  smells check --format table";

const HELP_POLICY_SHOW: &str = "\
smells policy show [--policy FILE] [--format table|json] [category/smell filters]

Print the resolved policy rules, active groups, modes, and when-to-ignore guidance.

Category & smell filters:
  --bloaters | --oo-abusers | --object-orientation-abusers | --change-preventers | --dispensables | --couplers
  --category NAME     Filter to a smell category (repeatable)
  --smell NAME        Filter to a canonical smell ID (repeatable)
  --group NAME | --only-group NAME | --all-groups | --no-default-groups | --no-group NAME

Examples:
  smells policy show
  smells policy show --bloaters
  smells policy show --smell long-method --format json";

const HELP_POLICY_UPGRADE: &str = "\
smells policy upgrade [--path DIR] [--policy FILE] [--dry-run]

Move a policy to this scanner's rule contracts without starting over:
  - Updates scanner_version and every drifted rule's version
  - Keeps each rule's mode and the values of parameters that still exist
  - New parameters take the bundled default; removed parameters and rules are dropped
  - Rules the pack added are selected with the starter policy's mode
  - Rewrites only the changed values; the rest of the file keeps its order and layout
  - Writes nothing unless the result passes full policy validation

Options:
  --path DIR          Directory holding the policy (default: .)
  --policy FILE       Explicit policy file (otherwise the standard policy file in --path)
  --dry-run           Print the changes without writing; exits 1 when an upgrade is needed

Examples:
  smells policy upgrade
  smells policy upgrade --path services/api --dry-run";

const HELP_CONTRACTS_VALIDATE: &str = "\
smells contracts validate [--policy FILE]

Validate quality-policy.json (or --policy FILE) against the bundled rule-pack contract.

Examples:
  smells contracts validate
  smells contracts validate --policy custom-policy.json";

const HELP_RULES: &str = "\
smells rules [--rule-pack rust-v1|python-v1|typescript-v1]

Print the bundled rule-pack registry JSON (defaults to rust-v1).

Examples:
  smells rules
  smells rules --rule-pack python-v1";

const HELP_CATALOG: &str = "\
smells catalog [--rule-pack rust-v1|python-v1|typescript-v1] [--no-color]

Print all 5 smell categories, their CLI filter flags, all 23 canonical smell IDs,
and the bundled rule IDs for a rule pack (defaults to rust-v1).

Examples:
  smells catalog
  smells catalog --rule-pack python-v1
  smells catalog --rule-pack typescript-v1";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HelpTopic {
    Overview,
    Init,
    Doctor,
    Check,
    Catalog,
    PolicyShow,
    PolicyUpgrade,
    ContractsValidate,
    Rules,
}

fn help_topic(args: &[String]) -> HelpTopic {
    match args.first().map(String::as_str) {
        Some("init") => HelpTopic::Init,
        Some("doctor") => HelpTopic::Doctor,
        Some("check") => HelpTopic::Check,
        Some("catalog") => HelpTopic::Catalog,
        Some("policy") if args.get(1).is_some_and(|word| word == "upgrade") => {
            HelpTopic::PolicyUpgrade
        }
        Some("policy") => HelpTopic::PolicyShow,
        Some("contracts") => HelpTopic::ContractsValidate,
        Some("rules") => HelpTopic::Rules,
        _ => HelpTopic::Overview,
    }
}

fn help_text(topic: HelpTopic) -> &'static str {
    match topic {
        HelpTopic::Overview => HELP_OVERVIEW,
        HelpTopic::Init => HELP_INIT,
        HelpTopic::Doctor => HELP_DOCTOR,
        HelpTopic::Check => HELP_CHECK,
        HelpTopic::Catalog => HELP_CATALOG,
        HelpTopic::PolicyShow => HELP_POLICY_SHOW,
        HelpTopic::PolicyUpgrade => HELP_POLICY_UPGRADE,
        HelpTopic::ContractsValidate => HELP_CONTRACTS_VALIDATE,
        HelpTopic::Rules => HELP_RULES,
    }
}

fn style_help_line(index: usize, line: &str) -> String {
    if index == 0 {
        return paint(true, "1;36", line);
    }
    let heading =
        !line.is_empty() && !line.starts_with(' ') && (line.ends_with(':') || line.ends_with('?'));
    if heading {
        return paint(true, "1", line);
    }
    if line.starts_with("  --") {
        return paint(true, "36", line);
    }
    line.to_string()
}

fn format_help(topic: HelpTopic, color: bool) -> String {
    let text = help_text(topic);
    if !color {
        return text.to_string();
    }
    text.lines()
        .enumerate()
        .map(|(index, line)| style_help_line(index, line))
        .collect::<Vec<_>>()
        .join("\n")
}

enum Command {
    Help(HelpTopic),
    Version,
    Init(init::InitOptions),
    Catalog(String),
    Rules(String),
    Validate(PathBuf),
    Show(ShowOptions),
    Upgrade(UpgradeOptions),
    Check(CheckOptions),
    Doctor(DoctorOptions),
}

/// Why the arguments do not make a command. A missing default policy stays
/// separate so the hint about adding one is worked out when the command runs,
/// not while the arguments are read.
#[derive(Debug)]
enum CommandError {
    Invalid(String),
    /// No `--policy` was given and the scan root, held here, has no default policy.
    MissingPolicy(PathBuf),
}

impl From<String> for CommandError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::MissingPolicy(root) => write!(
                formatter,
                "no --policy given and {} not found",
                root.join(DEFAULT_POLICY).display()
            ),
        }
    }
}

impl CommandError {
    /// The message for the user, with how to add a policy when one is missing.
    fn into_message(self) -> String {
        match &self {
            Self::Invalid(_) => self.to_string(),
            Self::MissingPolicy(root) => {
                format!("{self}; {}", doctor::missing_policy_hint(root))
            }
        }
    }
}

struct DoctorOptions {
    source: PathBuf,
    policy_path: Option<PathBuf>,
    coverage_path: Option<PathBuf>,
    base_ref: Option<String>,
    format: Option<String>,
    no_prompt: bool,
    selection: policy::SelectionOptions,
}

struct CheckOptions {
    source: Option<PathBuf>,
    policy_path: PathBuf,
    evidence_path: Option<PathBuf>,
    coverage_path: Option<PathBuf>,
    base_ref: Option<String>,
    report_path: Option<PathBuf>,
    log_path: Option<PathBuf>,
    format: Option<String>,
    no_prompt: bool,
    selection: policy::SelectionOptions,
}

struct UpgradeOptions {
    policy_path: PathBuf,
    dry_run: bool,
}

struct ShowOptions {
    policy_path: PathBuf,
    format: Option<String>,
    selection: policy::SelectionOptions,
}

#[derive(Default)]
struct PendingOptions {
    source: Option<PathBuf>,
    policy_path: Option<PathBuf>,
    evidence_path: Option<PathBuf>,
    coverage_path: Option<PathBuf>,
    base_ref: Option<String>,
    report_path: Option<PathBuf>,
    log_path: Option<PathBuf>,
    format: Option<String>,
    staged: bool,
    no_prompt: bool,
    selection: policy::SelectionOptions,
}

const KNOWN_FLAGS: [&str; 29] = [
    "--path",
    "--policy",
    "--base",
    "--evidence",
    "--coverage",
    "--format",
    "--report",
    "--log",
    "--group",
    "--only-group",
    "--no-group",
    "--all-groups",
    "--no-default-groups",
    "--rule-pack",
    "--category",
    "--smell",
    "--bloaters",
    "--oo-abusers",
    "--object-orientation-abusers",
    "--change-preventers",
    "--dispensables",
    "--couplers",
    "--staged",
    "--no-prompt",
    "--no-color",
    "--hook",
    "--force",
    "--dry-run",
    "--help",
];

fn unknown_option(flag: &str) -> String {
    let suggestion = policy::closest_match(flag, KNOWN_FLAGS)
        .map(|hint| format!("; did you mean `{hint}`?"))
        .unwrap_or_default();
    format!("unknown, repeated or invalid option: {flag}{suggestion}")
}

fn rule_pack_command(args: &[String], usage: &str) -> Result<String, String> {
    match args {
        [_] => Ok("rust-v1".into()),
        [_, flag, value] if flag == "--rule-pack" => Ok(value.clone()),
        _ => Err(usage.into()),
    }
}

fn rules_command(args: &[String]) -> Result<Command, String> {
    rule_pack_command(args, "usage: smells rules [--rule-pack PACK]").map(Command::Rules)
}

fn catalog_command(args: &[String]) -> Result<Command, String> {
    rule_pack_command(args, "usage: smells catalog [--rule-pack PACK]").map(Command::Catalog)
}

fn set_option(
    flag: &str,
    value: &str,
    contracts: bool,
    options: &mut PendingOptions,
) -> Result<(), String> {
    if let Some(slot) = scan_path_slot(flag, options) {
        return set_once(slot, PathBuf::from(value), !contracts, flag);
    }
    match flag {
        "--policy" => set_once(&mut options.policy_path, PathBuf::from(value), true, flag),
        "--base" => set_base_ref(&mut options.base_ref, value, contracts, flag),
        "--format" => set_format(&mut options.format, value, contracts, flag),
        _ => Err(unknown_option(flag)),
    }
}

/// Path options that only a scan accepts.
fn scan_path_slot<'a>(
    flag: &str,
    options: &'a mut PendingOptions,
) -> Option<&'a mut Option<PathBuf>> {
    match flag {
        "--evidence" => Some(&mut options.evidence_path),
        "--coverage" => Some(&mut options.coverage_path),
        "--report" => Some(&mut options.report_path),
        "--log" => Some(&mut options.log_path),
        "--path" => Some(&mut options.source),
        _ => None,
    }
}

fn set_base_ref(
    slot: &mut Option<String>,
    value: &str,
    contracts: bool,
    flag: &str,
) -> Result<(), String> {
    let allowed = !contracts && !value.is_empty() && !value.starts_with('-');
    set_once(slot, value.to_string(), allowed, flag)
}

fn set_format(
    slot: &mut Option<String>,
    value: &str,
    contracts: bool,
    flag: &str,
) -> Result<(), String> {
    let allowed = !contracts && matches!(value, "table" | "json");
    set_once(slot, value.to_string(), allowed, flag)
}

fn set_once<T>(slot: &mut Option<T>, value: T, allowed: bool, flag: &str) -> Result<(), String> {
    if !allowed || slot.is_some() {
        return Err(format!("unknown, repeated or invalid option: {flag}"));
    }
    *slot = Some(value);
    Ok(())
}

fn operation_command(args: &[String], contracts: bool) -> Result<Command, CommandError> {
    let mut index = if contracts { 2 } else { 1 };
    let mut options = PendingOptions::default();
    for _ in 0..args.len() {
        if index >= args.len() {
            break;
        }
        consume_operation_option(args, &mut index, contracts, &mut options)?;
    }
    finish_operation(options, contracts)
}

fn consume_operation_option(
    args: &[String],
    index: &mut usize,
    contracts: bool,
    options: &mut PendingOptions,
) -> Result<(), String> {
    let flag = &args[*index];
    if set_switch(flag, contracts, options)? {
        *index += 1;
        return Ok(());
    }
    if !contracts && selection_flag(args, index, &mut options.selection)? {
        return Ok(());
    }
    let value = args.get(*index + 1).ok_or_else(|| {
        if VALUE_OPTIONS.contains(&flag.as_str()) {
            format!("missing value for {flag}")
        } else {
            unknown_option(flag)
        }
    })?;
    set_option(flag, value, contracts, options)?;
    *index += 2;
    Ok(())
}

/// Sets a flag that takes no value, such as `--staged`, and reports whether `flag` was one.
fn set_switch(flag: &str, contracts: bool, options: &mut PendingOptions) -> Result<bool, String> {
    let switch = match flag {
        "--staged" => &mut options.staged,
        "--no-prompt" => &mut options.no_prompt,
        _ => return Ok(false),
    };
    if contracts || *switch {
        return Err(format!("unknown, repeated or invalid option: {flag}"));
    }
    *switch = true;
    Ok(true)
}

const DEFAULT_POLICY: &str = "quality-policy.json";
/// Where a table-format scan writes its Finding Log when `--log` is not given, so the
/// terminal gets a short summary instead of every finding.
const DEFAULT_LOG: &str = "smells-findings.log";

/// How many errors and blocking findings the short summary names before the log.
const SUMMARY_ISSUES: usize = 3;

/// Uses `--policy` when given, otherwise the one standard policy file in `root`
/// (the same files `smells doctor` and `smells init` discover). A missing or
/// ambiguous default is an error so a scan never guesses its policy.
fn policy_or_default(explicit: Option<PathBuf>, root: &Path) -> Result<PathBuf, CommandError> {
    if let Some(path) = explicit {
        return Ok(path);
    }
    match crate::doctor::standard_policy_files(root).as_slice() {
        [single] => Ok(root.join(single)),
        [] => Err(CommandError::MissingPolicy(root.to_path_buf())),
        found => Err(CommandError::Invalid(format!(
            "multiple policy files found in {} ({}); pass --policy FILE",
            root.display(),
            found.join(", ")
        ))),
    }
}

/// Validates the source flags and returns the scan root, `.` unless `--path` or `--staged` is given.
fn check_source(options: &PendingOptions) -> Result<Option<PathBuf>, String> {
    if options.staged && options.source.is_some() {
        return Err("--staged and --path cannot be combined".into());
    }
    if options.base_ref.is_some() && options.evidence_path.is_some() {
        return Err("--evidence cannot be used with --base".into());
    }
    Ok(match &options.source {
        None if !options.staged => Some(PathBuf::from(".")),
        source => source.clone(),
    })
}

fn finish_operation(options: PendingOptions, contracts: bool) -> Result<Command, CommandError> {
    if contracts {
        return policy_or_default(options.policy_path, Path::new(".")).map(Command::Validate);
    }
    let source = check_source(&options)?;
    let root = source.as_deref().unwrap_or(Path::new("."));
    // A staged scan reads the policy from the index, so the default stays a bare
    // repository-relative path and its absence is reported by the staged reader.
    let policy_path = match options.policy_path {
        None if options.staged => PathBuf::from(DEFAULT_POLICY),
        explicit => policy_or_default(explicit, root)?,
    };
    let log_path = match (options.log_path, &options.format) {
        (None, None) => Some(PathBuf::from(DEFAULT_LOG)),
        (log_path, _) => log_path,
    };
    Ok(Command::Check(CheckOptions {
        source,
        policy_path,
        evidence_path: options.evidence_path,
        coverage_path: options.coverage_path,
        base_ref: options.base_ref,
        report_path: options.report_path,
        log_path,
        format: options.format,
        no_prompt: options.no_prompt,
        selection: options.selection,
    }))
}

fn selection_flag(
    args: &[String],
    index: &mut usize,
    selection: &mut policy::SelectionOptions,
) -> Result<bool, String> {
    if category_shorthand_flag(args, index, selection)
        || smell_or_category_value_flag(args, index, selection)?
        || group_selection_flag(args, index, selection)?
    {
        return Ok(true);
    }
    boolean_selection_flag(args, index, selection)
}

fn category_shorthand_flag(
    args: &[String],
    index: &mut usize,
    selection: &mut policy::SelectionOptions,
) -> bool {
    let category = match args[*index].as_str() {
        "--bloaters" => "bloaters",
        "--oo-abusers" | "--object-orientation-abusers" => "object-orientation-abusers",
        "--change-preventers" => "change-preventers",
        "--dispensables" => "dispensables",
        "--couplers" => "couplers",
        _ => return false,
    };
    selection.only_groups.push(category.into());
    *index += 1;
    true
}

fn smell_or_category_value_flag(
    args: &[String],
    index: &mut usize,
    selection: &mut policy::SelectionOptions,
) -> Result<bool, String> {
    let flag = args[*index].as_str();
    if !matches!(flag, "--category" | "--smell") {
        return Ok(false);
    }
    let value = args
        .get(*index + 1)
        .ok_or_else(|| format!("missing value for {flag}"))?;
    if value.starts_with('-') || value.is_empty() {
        return Err(format!("invalid value for {flag}"));
    }
    if flag == "--category" {
        selection
            .only_groups
            .push(policy::canonical_category(value)?.into());
    } else {
        selection
            .only_smells
            .push(policy::canonical_smell_id(value));
    }
    *index += 2;
    Ok(true)
}

fn group_selection_flag(
    args: &[String],
    index: &mut usize,
    selection: &mut policy::SelectionOptions,
) -> Result<bool, String> {
    let flag = &args[*index];
    let target = match flag.as_str() {
        "--group" => Some(&mut selection.included_groups),
        "--only-group" => Some(&mut selection.only_groups),
        "--no-group" => Some(&mut selection.excluded_groups),
        _ => None,
    };
    if let Some(target) = target {
        let value = args
            .get(*index + 1)
            .ok_or_else(|| format!("missing value for {flag}"))?;
        if value.starts_with('-') || value.is_empty() {
            return Err(format!("invalid value for {flag}"));
        }
        target.push(value.clone());
        *index += 2;
        return Ok(true);
    }
    Ok(false)
}

fn boolean_selection_flag(
    args: &[String],
    index: &mut usize,
    selection: &mut policy::SelectionOptions,
) -> Result<bool, String> {
    let flag = &args[*index];
    let boolean = match flag.as_str() {
        "--all-groups" => Some(&mut selection.all_groups),
        "--no-default-groups" => Some(&mut selection.no_default_groups),
        _ => None,
    };
    if let Some(target) = boolean {
        if *target {
            return Err(format!("repeated option: {flag}"));
        }
        *target = true;
        *index += 1;
        return Ok(true);
    }
    Ok(false)
}

fn show_command(args: &[String]) -> Result<Command, CommandError> {
    let mut index = 2;
    let mut policy_path = None;
    let mut format = None;
    let mut selection = policy::SelectionOptions::default();
    for _ in 0..args.len() {
        if index >= args.len() {
            break;
        }
        consume_show_option(
            args,
            &mut index,
            &mut policy_path,
            &mut format,
            &mut selection,
        )?;
    }
    Ok(Command::Show(ShowOptions {
        policy_path: policy_or_default(policy_path, Path::new("."))?,
        format,
        selection,
    }))
}

fn consume_show_option(
    args: &[String],
    index: &mut usize,
    policy_path: &mut Option<PathBuf>,
    format: &mut Option<String>,
    selection: &mut policy::SelectionOptions,
) -> Result<(), String> {
    if selection_flag(args, index, selection)? {
        return Ok(());
    }
    let flag = &args[*index];
    let value = args.get(*index + 1).ok_or_else(|| {
        if VALUE_OPTIONS.contains(&flag.as_str()) {
            format!("missing value for {flag}")
        } else {
            unknown_option(flag)
        }
    })?;
    match flag.as_str() {
        "--policy" => set_once(policy_path, PathBuf::from(value), true, flag)?,
        "--format" => set_format(format, value, false, flag)?,
        _ => return Err(unknown_option(flag)),
    }
    *index += 2;
    Ok(())
}

/// Options that take the next argument as their value.
const VALUE_OPTIONS: [&str; 14] = [
    "--path",
    "--policy",
    "--base",
    "--evidence",
    "--coverage",
    "--format",
    "--report",
    "--log",
    "--group",
    "--only-group",
    "--no-group",
    "--rule-pack",
    "--category",
    "--smell",
];

/// Splits `--flag=value` tokens for known value flags and strips global `--no-color`,
/// never modifying tokens that appear as the value of a preceding value option.
fn normalize_args(args: &[String]) -> (Vec<String>, bool) {
    let mut out = Vec::with_capacity(args.len());
    let mut no_color = false;
    let mut expect_value = false;
    for arg in args {
        if expect_value {
            out.push(arg.clone());
            expect_value = false;
            continue;
        }
        if arg == "--no-color" {
            no_color = true;
            continue;
        }
        if let Some((flag, value)) = arg.split_once('=')
            && VALUE_OPTIONS.contains(&flag)
        {
            out.push(flag.to_string());
            out.push(value.to_string());
            continue;
        }
        expect_value = VALUE_OPTIONS.contains(&arg.as_str());
        out.push(arg.clone());
    }
    (out, no_color)
}

/// Whether `--help` or `-h` is given as an option, not as an option's value: in
/// `smells check --path -h`, `-h` is the path to scan.
fn wants_help(args: &[String]) -> bool {
    args.iter().enumerate().any(|(index, arg)| {
        matches!(arg.as_str(), "--help" | "-h")
            && !index
                .checked_sub(1)
                .is_some_and(|before| VALUE_OPTIONS.contains(&args[before].as_str()))
    })
}

#[cfg(test)]
fn command(args: &[String]) -> Result<Command, CommandError> {
    let (normalized, _) = normalize_args(args);
    parse_normalized_command(&normalized)
}

fn parse_normalized_command(args: &[String]) -> Result<Command, CommandError> {
    if args.is_empty() || wants_help(args) {
        return Ok(Command::Help(help_topic(args)));
    }
    if args == ["--version"] {
        return Ok(Command::Version);
    }
    subcommand(args)
}

fn subcommand(args: &[String]) -> Result<Command, CommandError> {
    match args[0].as_str() {
        "init" => init_command(args).map_err(CommandError::from),
        "catalog" => catalog_command(args).map_err(CommandError::from),
        "rules" => rules_command(args).map_err(CommandError::from),
        "doctor" => doctor_command(args).map_err(CommandError::from),
        "check" => operation_command(args, false),
        _ => two_word_subcommand(args),
    }
}

fn two_word_subcommand(args: &[String]) -> Result<Command, CommandError> {
    match (args[0].as_str(), args.get(1).map(String::as_str)) {
        ("policy", Some("show")) => show_command(args),
        ("policy", Some("upgrade")) => upgrade_command(args),
        ("contracts", Some("validate")) => operation_command(args, true),
        _ => Err(CommandError::Invalid("unknown command; use --help".into())),
    }
}

fn upgrade_command(args: &[String]) -> Result<Command, CommandError> {
    let mut pending = PendingUpgrade::default();
    let mut rest = &args[2..];
    while let Some((flag, after)) = rest.split_first() {
        rest = pending.consume(flag, after)?;
    }
    let root = pending.root.unwrap_or_else(|| PathBuf::from("."));
    Ok(Command::Upgrade(UpgradeOptions {
        policy_path: policy_or_default(pending.policy_path, &root)?,
        dry_run: pending.dry_run,
    }))
}

#[derive(Default)]
struct PendingUpgrade {
    root: Option<PathBuf>,
    policy_path: Option<PathBuf>,
    dry_run: bool,
}

impl PendingUpgrade {
    /// Applies one flag and returns the arguments after it.
    fn consume<'a>(&mut self, flag: &str, after: &'a [String]) -> Result<&'a [String], String> {
        if flag == "--dry-run" && !self.dry_run {
            self.dry_run = true;
            return Ok(after);
        }
        let slot = match flag {
            "--path" => &mut self.root,
            "--policy" => &mut self.policy_path,
            _ => return Err(unknown_option(flag)),
        };
        let (value, after) = after
            .split_first()
            .ok_or_else(|| format!("missing value for {flag}"))?;
        set_once(slot, PathBuf::from(value), true, flag)?;
        Ok(after)
    }
}

#[derive(Default)]
struct PendingInitOptions {
    path: Option<PathBuf>,
    rule_pack: Option<String>,
    hook: bool,
    force: bool,
    selection: policy::SelectionOptions,
}

fn init_switch(flag: &str, pending: &mut PendingInitOptions) -> Result<bool, String> {
    let slot = match flag {
        "--hook" => &mut pending.hook,
        "--force" => &mut pending.force,
        _ => return Ok(false),
    };
    if *slot {
        return Err(format!("unknown, repeated or invalid option: {flag}"));
    }
    *slot = true;
    Ok(true)
}

fn init_value_option(
    flag: &str,
    value: &str,
    pending: &mut PendingInitOptions,
) -> Result<(), String> {
    match flag {
        "--path" => set_once(&mut pending.path, PathBuf::from(value), true, flag),
        "--rule-pack" => set_once(&mut pending.rule_pack, value.to_string(), true, flag),
        _ => Err(unknown_option(flag)),
    }
}

fn init_command(args: &[String]) -> Result<Command, String> {
    let mut pending = PendingInitOptions::default();
    let mut index = 1;
    for _ in 0..args.len() {
        if index >= args.len() {
            break;
        }
        let flag = &args[index];
        if init_switch(flag, &mut pending)? {
            index += 1;
            continue;
        }
        if selection_flag(args, &mut index, &mut pending.selection)? {
            continue;
        }
        let value = args.get(index + 1).ok_or_else(|| {
            if VALUE_OPTIONS.contains(&flag.as_str()) {
                format!("missing value for {flag}")
            } else {
                unknown_option(flag)
            }
        })?;
        init_value_option(flag, value, &mut pending)?;
        index += 2;
    }
    Ok(Command::Init(init::InitOptions {
        path: pending.path.unwrap_or_else(|| PathBuf::from(".")),
        rule_pack: pending.rule_pack,
        hook: pending.hook,
        force: pending.force,
        selection: pending.selection,
    }))
}

#[derive(Default)]
struct PendingDoctorOptions {
    source: Option<PathBuf>,
    policy_path: Option<PathBuf>,
    coverage_path: Option<PathBuf>,
    base_ref: Option<String>,
    format: Option<String>,
    no_prompt: bool,
    selection: policy::SelectionOptions,
}

fn set_doctor_option(
    flag: &str,
    value: &str,
    pending: &mut PendingDoctorOptions,
) -> Result<(), String> {
    match flag {
        "--path" => set_once(&mut pending.source, PathBuf::from(value), true, flag),
        "--policy" => set_once(&mut pending.policy_path, PathBuf::from(value), true, flag),
        "--coverage" => set_once(&mut pending.coverage_path, PathBuf::from(value), true, flag),
        "--base" => set_base_ref(&mut pending.base_ref, value, false, flag),
        "--format" => set_format(&mut pending.format, value, false, flag),
        _ => Err(unknown_option(flag)),
    }
}

fn doctor_command(args: &[String]) -> Result<Command, String> {
    let mut pending = PendingDoctorOptions::default();
    let mut index = 1;
    for _ in 0..args.len() {
        if index >= args.len() {
            break;
        }
        let flag = &args[index];
        if flag == "--no-prompt" {
            if pending.no_prompt {
                return Err(format!("unknown, repeated or invalid option: {flag}"));
            }
            pending.no_prompt = true;
            index += 1;
            continue;
        }
        if selection_flag(args, &mut index, &mut pending.selection)? {
            continue;
        }
        let value = args.get(index + 1).ok_or_else(|| {
            if VALUE_OPTIONS.contains(&flag.as_str()) {
                format!("missing value for {flag}")
            } else {
                unknown_option(flag)
            }
        })?;
        set_doctor_option(flag, value, &mut pending)?;
        index += 2;
    }
    Ok(Command::Doctor(DoctorOptions {
        source: pending.source.unwrap_or_else(|| PathBuf::from(".")),
        policy_path: pending.policy_path,
        coverage_path: pending.coverage_path,
        base_ref: pending.base_ref,
        format: pending.format,
        no_prompt: pending.no_prompt,
        selection: pending.selection,
    }))
}

fn stdout_uses_color() -> bool {
    color_enabled(
        io::stdout().is_terminal(),
        std::env::var_os("NO_COLOR").is_some(),
        std::env::var("CLICOLOR_FORCE").ok().as_deref(),
    )
}

fn color_enabled(is_tty: bool, no_color: bool, force: Option<&str>) -> bool {
    if no_color {
        return false;
    }
    if force.is_some_and(|value| !value.is_empty() && value != "0") {
        return true;
    }
    is_tty
}

fn run_doctor(options: &DoctorOptions, color: bool) -> Result<u8, String> {
    let coverage = Terminal::detect(options.format.as_deref(), options.no_prompt).coverage(
        options.coverage_path.as_deref(),
        &options.source,
        |root| {
            let language = doctor::policy_language(root, options.policy_path.as_deref());
            coverage_tool::plan(root, language.as_deref())
        },
    );
    let report = doctor::diagnose_with_selection(
        &options.source,
        options.policy_path.as_deref(),
        coverage.as_deref(),
        options.base_ref.as_deref(),
        &options.selection,
    );
    if options.format.as_deref() == Some("json") {
        let json = serde_json::to_string_pretty(&doctor::to_json(&report))
            .map_err(|error| error.to_string())?;
        println!("{json}");
    } else {
        print!("{}", doctor::to_table(&report, color));
    }
    Ok(doctor::exit_code(&report.checks))
}

fn validate_contracts(policy_path: &PathBuf) -> Result<u8, String> {
    let text = fs::read_to_string(policy_path).map_err(|e| format!("cannot read policy: {e}"))?;
    let registry = policy::registry_for_policy(&text)?;
    let policy = policy::parse(&text, &registry)?;
    let implemented = registry
        .rules
        .iter()
        .filter(|rule| rule.implementation == "implemented")
        .count();
    println!(
        "{{\"status\":\"valid_contracts\",\"smells\":{},\"rules\":{},\"implemented_rules\":{implemented},\"active_rules\":{}}}",
        registry.smells.len(),
        registry.rules.len(),
        policy.resolved.active_rule_ids.len()
    );
    Ok(0)
}

fn resolved_policy_rules(
    registry: &policy::Registry,
    policy: &policy::Policy,
) -> Vec<serde_json::Value> {
    registry
        .rules
        .iter()
        .map(|rule| {
            let when_to_ignore = registry
                .guidance_catalog
                .iter()
                .find(|guidance| guidance.smell_id == rule.smell)
                .expect("validated guidance catalog must cover every rule smell");
            serde_json::json!({
                "rule_id": rule.id,
                "smell_id": rule.smell,
                "guidance_ref": when_to_ignore.guidance_ref,
                "when_to_ignore": when_to_ignore,
                "kind": rule.kind,
                "mode": policy.rules[&rule.id].mode,
                "selected": policy.selected(&rule.id),
                "active": policy.enabled(&rule.id),
                "groups": policy.resolved.rule_groups[&rule.id],
                "required_inputs": rule.inputs,
                "parameters": policy.rules[&rule.id].parameters,
            })
        })
        .collect()
}

fn print_policy_json(
    options: &ShowOptions,
    registry: &policy::Registry,
    policy: &policy::Policy,
    rules: &[serde_json::Value],
) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "status": "resolved_policy",
            "policy_path": options.policy_path,
            "policy_schema_version": policy.schema_version,
            "rule_pack": registry.rule_pack,
            "language": registry.language,
            "scanner_version": policy.scanner_version,
            "selection": policy.resolved,
            "guidance_catalog": registry.guidance_catalog,
            "rules": rules,
        }))
        .map_err(|error| error.to_string())?
    );
    Ok(())
}

fn print_policy_table(
    options: &ShowOptions,
    registry: &policy::Registry,
    policy: &policy::Policy,
    rules: &[serde_json::Value],
) {
    println!(
        "Resolved policy: {} ({} / {})",
        options.policy_path.display(),
        registry.rule_pack,
        registry.language
    );
    println!(
        "Active rules: {}/{} | defaults: {}",
        policy.resolved.active_rule_ids.len(),
        registry.rules.len(),
        policy.resolved.default_groups.join(",")
    );
    println!("Rule | Mode | Selected | Groups");
    for rule in rules {
        println!(
            "{} | {} | {} | {}",
            rule["rule_id"]
                .as_str()
                .expect("policy rows are built by resolved_policy_rules"),
            rule["mode"]
                .as_str()
                .expect("policy rows are built by resolved_policy_rules"),
            rule["selected"]
                .as_bool()
                .expect("policy rows are built by resolved_policy_rules"),
            rule["groups"]
                .as_array()
                .expect("policy rows are built by resolved_policy_rules")
                .iter()
                .map(|group| group
                    .as_str()
                    .expect("policy rows are built by resolved_policy_rules"))
                .collect::<Vec<_>>()
                .join(",")
        );
        println!(
            "  Guidance: {}",
            rule["guidance_ref"]
                .as_str()
                .expect("policy rows are built by resolved_policy_rules")
        );
        println!(
            "  Source: {} ({}, checked {})",
            rule["when_to_ignore"]["source_url"]
                .as_str()
                .expect("policy rows are built by resolved_policy_rules"),
            rule["when_to_ignore"]["provenance"]
                .as_str()
                .expect("policy rows are built by resolved_policy_rules"),
            rule["when_to_ignore"]["checked_on"]
                .as_str()
                .expect("policy rows are built by resolved_policy_rules")
        );
        println!("  When to ignore:");
        for (index, item) in rule["when_to_ignore"]["items"]
            .as_array()
            .expect("policy rows are built by resolved_policy_rules")
            .iter()
            .enumerate()
        {
            println!(
                "    {}. {}",
                index + 1,
                item.as_str()
                    .expect("policy rows are built by resolved_policy_rules")
            );
        }
    }
}

fn show_policy(options: &ShowOptions) -> Result<u8, String> {
    let text = fs::read_to_string(&options.policy_path)
        .map_err(|error| format!("cannot read policy: {error}"))?;
    let registry = policy::registry_for_policy(&text)?;
    let policy = policy::parse_with_selection(&text, &registry, &options.selection)?;
    let rules = resolved_policy_rules(&registry, &policy);
    if options.format.as_deref() == Some("json") {
        print_policy_json(options, &registry, &policy, &rules)?;
    } else {
        print_policy_table(options, &registry, &policy, &rules);
    }
    Ok(0)
}

fn emit_report(
    report: &mut report::Report,
    options: &CheckOptions,
    color: bool,
) -> Result<usize, String> {
    let saved_json_bytes = options
        .report_path
        .as_deref()
        .map(|path| write_json_report(report, path))
        .transpose()?;
    // JSON keeps paths relative to the scanned folder, as its `scope` states.
    let json_stdout = options.format.as_deref() == Some("json");
    let mut stdout_bytes = if json_stdout {
        print_report(report, options.format.as_deref())?
    } else {
        0
    };
    let Some(log_path) = options.log_path.as_deref() else {
        if !json_stdout {
            stdout_bytes = print_report(report, options.format.as_deref())?;
        }
        return Ok(saved_json_bytes.unwrap_or(stdout_bytes));
    };
    // People and agents read the hook summary and the log from the repository root.
    if options.source.is_none() {
        report::relocate_for_display(report, &staged_display_prefix(&options.policy_path));
    }
    write_finding_log(report, log_path)?;
    if !json_stdout {
        print_hook_summary(
            report,
            log_path,
            options.report_path.as_deref(),
            options.selection.filter_label().as_deref(),
            color,
        );
    }
    Ok(saved_json_bytes.unwrap_or(stdout_bytes))
}

/// `api/` for a staged scan of `api/quality-policy.json`; empty at the root.
fn staged_display_prefix(policy_path: &Path) -> String {
    match policy_path.parent().and_then(Path::to_str) {
        Some("") | None => String::new(),
        Some(scope) => format!("{}/", scope.trim_end_matches('/')),
    }
}

fn should_track_burn_rate(error_count: usize, has_evidence: bool, default_selection: bool) -> bool {
    error_count == 0 && !has_evidence && default_selection
}

fn attach_burn_rate(options: &CheckOptions, report: &mut report::Report) {
    if !should_track_burn_rate(
        report.summary.error_count,
        options.evidence_path.is_some(),
        options.selection.is_default(),
    ) {
        return;
    }
    let staged = options.source.is_none();
    // A staged scan of a subproject policy reads that subproject's folder, so its
    // trajectory is keyed to the same folder `doctor --path <folder>` uses.
    let staged_root = staged
        .then(|| crate::input::staged_root(&options.policy_path).ok())
        .flatten();
    let root = options
        .source
        .as_deref()
        .or(staged_root.as_deref())
        .unwrap_or(Path::new("."));
    report.burn_rate = burn_rate::track_check(root, report, staged);
}

fn check(options: &CheckOptions, scanner: &dyn Scanner, color: bool) -> Result<u8, String> {
    metrics::reset();
    if skip_hook_scan(options, color)? {
        return Ok(0);
    }
    let target = match options.source.as_deref() {
        Some(source) => ScanTarget::WorkingTree(source),
        None => ScanTarget::Staged,
    };
    let coverage_path = check_coverage(options);
    let request = ScanRequest {
        target,
        policy_path: &options.policy_path,
        evidence_path: options.evidence_path.as_deref(),
        coverage_path: coverage_path.as_deref(),
        base_ref: options.base_ref.as_deref(),
        selection: &options.selection,
    };
    let mut report = scanner.check(&request)?;
    attach_burn_rate(options, &mut report);
    metrics::write(emit_report(&mut report, options, color)?)?;
    Ok(report.exit())
}

/// Reports and records a skipped hook scan; `true` when the scan was skipped.
fn skip_hook_scan(options: &CheckOptions, color: bool) -> Result<bool, String> {
    let Some(changes) = skippable_hook_commit(options)? else {
        return Ok(false);
    };
    let mut scope = options.policy_path.parent().unwrap_or(Path::new(""));
    // An empty commit says so plainly, even in a subproject hook.
    if changes == 0 && !crate::input::anything_staged(&options.policy_path)? {
        scope = Path::new("");
    }
    let line = hook_skip_line(changes, scope);
    // Replace the previous Finding Log so it never shows an older scan as this one.
    if let Some(path) = options.log_path.as_deref() {
        fs::write(path, format!("{line}\n"))
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    }
    println!("{}", style_skip_line(&line, color));
    Ok(true)
}

/// The number of staged changes when the pre-commit gate can skip the scan.
///
/// Only the hook's own form, `check --staged --base HEAD` with the default output and
/// no coverage, evidence or report file, may skip; anything else always scans.
/// It skips only when no staged change touches a file the scan reads, so the
/// `HEAD` ratchet has nothing new to compare (see `input::staged_changes_outside_scan`).
fn skippable_hook_commit(options: &CheckOptions) -> Result<Option<usize>, String> {
    let hook_form = options.source.is_none()
        && options.base_ref.as_deref() == Some("HEAD")
        && options.coverage_path.is_none()
        && options.evidence_path.is_none()
        && options.report_path.is_none()
        && options.format.is_none();
    if !hook_form {
        return Ok(None);
    }
    crate::input::staged_changes_outside_scan(&options.policy_path, &options.selection)
}

/// The skip notice. `changes` counts only staged changes under `scope`, the policy's
/// folder, so a subproject hook names that folder instead of implying the commit is empty.
fn hook_skip_line(changes: usize, scope: &Path) -> String {
    const UNCHANGED: &str = "so nothing new can be found against HEAD";
    let under = if scope.as_os_str().is_empty() {
        String::new()
    } else {
        format!(" under {}/", scope.display())
    };
    match (changes, under.is_empty()) {
        (0, true) => format!("✓ smells: scan skipped: nothing is staged, {UNCHANGED}"),
        (0, false) => format!(
            "✓ smells: scan skipped: nothing is staged{under}, the folder this policy scans, {UNCHANGED}"
        ),
        _ => format!(
            "✓ smells: scan skipped: none of the {changes} staged change(s){under} touch a scanned \
             source, manifest, migration file, link or the policy, {UNCHANGED}"
        ),
    }
}

/// Uses `--coverage`, else finds or offers coverage for a plain working-tree scan. Staged
/// and `--base` scans skip it because the ratchet reference has no coverage to match.
fn check_coverage(options: &CheckOptions) -> Option<PathBuf> {
    if options.coverage_path.is_some() {
        return options.coverage_path.clone();
    }
    let source = options.source.as_deref()?;
    if options.base_ref.is_some() {
        return None;
    }
    if let Some(found) = coverage::discover(source) {
        eprintln!(
            "smells: reading coverage from {} (found automatically; pass --coverage FILE to choose another)",
            found.display()
        );
        return Some(found);
    }
    Terminal::detect(options.format.as_deref(), options.no_prompt).offer(source, |root| {
        let language = doctor::policy_language(root, Some(&options.policy_path));
        coverage_tool::plan(root, language.as_deref())
    })
}

#[derive(Clone, Copy)]
struct VerdictCounts {
    errors: usize,
    blocking: usize,
    review: usize,
    /// Non-blocking CRAP estimates inside `review`. Split out so the verdict uses
    /// the same review count as the burn-rate line printed under it.
    crap_estimates: usize,
    ignored: usize,
}

/// `review` as the burn rate counts it, plus any CRAP estimates kept apart.
fn review_phrase(counts: VerdictCounts, noun: &str) -> String {
    let comparable = counts.review.saturating_sub(counts.crap_estimates);
    if counts.crap_estimates == 0 {
        return format!("{comparable} {noun}");
    }
    format!(
        "{comparable} {noun} + {} CRAP estimate(s)",
        counts.crap_estimates
    )
}

fn verdict_explanation(
    counts: VerdictCounts,
    ratchet: Option<&crate::core::ratchet::RatchetSummary>,
) -> String {
    if counts.errors > 0 {
        return format!(
            "Scan incomplete: {} error(s) prevented full analysis. Fix the error(s) below and rerun.",
            counts.errors
        );
    }
    if let Some(ratchet) = ratchet {
        return ratchet_verdict_explanation(counts, ratchet);
    }
    if counts.blocking > 0 {
        return format!(
            "Blocked: {} blocking smell(s) found ({}, {} ignored).",
            counts.blocking,
            review_phrase(counts, "review"),
            counts.ignored
        );
    }
    if counts.review > 0 {
        return format!(
            "Passed: 0 blocking smells ({}, {} ignored).",
            review_phrase(counts, "non-blocking review signal(s)"),
            counts.ignored
        );
    }
    format!(
        "Clean: 0 blocking smells and 0 review signals ({} ignored).",
        counts.ignored
    )
}

fn ratchet_verdict_explanation(
    counts: VerdictCounts,
    ratchet: &crate::core::ratchet::RatchetSummary,
) -> String {
    // Totals after the change, in the burn-rate line's terms, so the two lines agree.
    let totals = format!(
        "{}, {} ignored",
        review_phrase(counts, "review"),
        counts.ignored
    );
    let reference = &ratchet.reference_ref;
    let legacy = ratchet.legacy_within_envelope;
    if counts.blocking > 0 {
        return format!(
            "Blocked: {} new or worsened blocking smell(s) since {reference} \
             ({legacy} legacy blocking smell(s) unchanged; {totals}).",
            counts.blocking
        );
    }
    if ratchet.burndown_delta < 0 {
        return format!(
            "Passed: 0 new blocking smells and paid down {} legacy blocker(s) since {reference} \
             ({legacy} legacy left; {totals}).",
            ratchet.burndown_delta.unsigned_abs()
        );
    }
    format!(
        "Passed: 0 new blocking smells since {reference} \
         ({legacy} legacy blocking smell(s) unchanged; {totals})."
    )
}

fn paint(color: bool, code: &str, text: &str) -> String {
    if color {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

fn style_skip_line(line: &str, color: bool) -> String {
    if !color {
        return line.to_string();
    }
    if let Some(rest) = line.strip_prefix("✓ ") {
        format!("{} {}", paint(true, "1;32", "✓"), paint(true, "2", rest))
    } else {
        line.to_string()
    }
}

/// The hook verdict counts this commit; the burn rate counts the whole repository
/// since its origin, so label it as the lifetime trend it is. A ratchet scan that
/// blocks never lands, so its trajectory is only what the commit would do.
fn hook_burn_rate_block(
    trajectory: &burn_rate::BurnRateTrajectory,
    counts: VerdictCounts,
    ratchet: bool,
    color: bool,
) -> String {
    let label = if ratchet && (counts.blocking > 0 || counts.errors > 0) {
        "Lifetime burn rate if this commit landed"
    } else {
        "Lifetime burn rate"
    };
    burn_rate::format_terminal_block(trajectory, label, color)
}

fn verdict_banner(
    counts: VerdictCounts,
    ratchet: Option<&crate::core::ratchet::RatchetSummary>,
    color: bool,
) -> String {
    let explanation = verdict_explanation(counts, ratchet);
    if counts.errors > 0 || counts.blocking > 0 {
        paint(color, "1;31", &format!("✗ {explanation}"))
    } else {
        paint(color, "1;32", &format!("✓ {explanation}"))
    }
}

fn issues_heading(counts: VerdictCounts, shown: usize, color: bool) -> String {
    let total = counts.blocking + counts.errors;
    let label = if counts.errors > 0 && counts.blocking > 0 {
        "Blocking findings and errors"
    } else if counts.errors > 0 {
        "Scanner errors"
    } else {
        "Blocking findings"
    };
    paint(color, "1", &format!("{label} (showing {shown} of {total})"))
}

/// Splits a finding detail like `Long Parameter List ('checkout': metric 8, matches > 7)`
/// into a concise title and a metric note.
fn split_issue_detail(detail: &str) -> (String, Option<&str>) {
    let Some((smell, rest)) = detail.split_once(" (`") else {
        return (detail.to_string(), None);
    };
    let Some((symbol, metric)) = rest.split_once("`: ") else {
        return (detail.to_string(), None);
    };
    let metric = metric.strip_suffix(')').unwrap_or(metric);
    (format!("{smell} (`{symbol}`)"), Some(metric))
}

fn style_issue_line(issue: &str, color: bool) -> String {
    if !color {
        return format!("  {issue}");
    }
    let Some((head, detail)) = issue.split_once(" — ") else {
        return format!("  {}", paint(true, "1;31", issue));
    };
    let parts: Vec<&str> = head.split(" | ").collect();
    if parts.len() == 4 {
        let (title, metric) = split_issue_detail(detail);
        let second = match metric {
            Some(metric) => format!(
                "{} · {} · {metric}",
                paint(true, "31", parts[1]),
                paint(true, "33", parts[2])
            ),
            None => format!(
                "{} · {}",
                paint(true, "31", parts[1]),
                paint(true, "33", parts[2])
            ),
        };
        return format!(
            "  {}  {}  {}\n           {}",
            paint(true, "1;31", parts[0]),
            paint(true, "36", parts[3]),
            paint(true, "1", &title),
            second,
        );
    }
    format!("  {} — {detail}", paint(true, "1;31", head))
}

fn format_tty_summary_line(report: &report::Report) -> String {
    let mut line = format!(
        "Summary: {} blocking · {} review · {} ignored · {} errors",
        report.summary.blocking_findings,
        report.summary.review_signals,
        report.summary.ignored_findings,
        report.summary.error_count,
    );
    if let Some(ratchet) = &report.ratchet {
        let _ = write!(
            line,
            " · base {} ({} legacy unchanged, delta {:+})",
            ratchet.reference_ref, ratchet.legacy_within_envelope, ratchet.burndown_delta
        );
    }
    line
}

fn blocked_next_step_hint(report: &report::Report) -> Option<&'static str> {
    if report.summary.blocking_findings == 0 {
        return None;
    }
    if report.ratchet.is_some() {
        Some("Next: fix and re-stage, or check valid ignore rules with `smells policy show`.")
    } else {
        Some("Next: fix the blockers above, or check valid ignore rules with `smells policy show`.")
    }
}

fn append_hook_footer(
    out: &mut String,
    report: &report::Report,
    log_path: &std::path::Path,
    report_path: Option<&std::path::Path>,
    color: bool,
) {
    if color {
        let _ = writeln!(
            out,
            "\n{}",
            paint(true, "2", &format_tty_summary_line(report))
        );
        if let Some(hint) = blocked_next_step_hint(report) {
            let _ = writeln!(out, "{}", paint(true, "33", hint));
        }
    } else {
        let summary_line = format!(
            "Scan summary | verdict: {} | findings: {} | blocking: {} | ignored: {} | review: {} | errors: {}{}",
            report.summary.verdict,
            report.summary.matched_findings,
            report.summary.blocking_findings,
            report.summary.ignored_findings,
            report.summary.review_signals,
            report.summary.error_count,
            report::ratchet_summary_note(report),
        );
        let _ = writeln!(out, "\n{summary_line}");
    }
    let _ = writeln!(
        out,
        "{} {}",
        paint(color, "1", "Finding Log:"),
        paint(color, "36", &log_path.display().to_string())
    );
    let _ = writeln!(
        out,
        "{}",
        paint(
            color,
            "2",
            "Start at the Issue Index, then read every referenced detail."
        )
    );
    if let Some(path) = report_path {
        let _ = writeln!(
            out,
            "{} {}",
            paint(color, "1", "JSON Evidence Report:"),
            paint(color, "36", &path.display().to_string())
        );
    }
}

fn format_hook_summary(
    report: &report::Report,
    log_path: &std::path::Path,
    report_path: Option<&std::path::Path>,
    filter: Option<&str>,
    color: bool,
) -> String {
    let counts = VerdictCounts {
        errors: report.summary.error_count,
        blocking: report.summary.blocking_findings,
        review: report.summary.review_signals,
        crap_estimates: report
            .summary
            .review_signals
            .saturating_sub(burn_rate::comparable_review_count(report)),
        ignored: report.summary.ignored_findings,
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}",
        verdict_banner(counts, report.ratchet.as_ref(), color)
    );
    if let Some(filter) = filter {
        let _ = writeln!(out, "{}", paint(color, "36", &format!("Filter: {filter}")));
    }
    if let Some(trajectory) = &report.burn_rate {
        let _ = writeln!(
            out,
            "\n{}",
            hook_burn_rate_block(trajectory, counts, report.ratchet.is_some(), color)
        );
    }
    let issues = report::top_issues(report, SUMMARY_ISSUES);
    if !issues.is_empty() {
        let _ = writeln!(out, "\n{}", issues_heading(counts, issues.len(), color));
        for issue in &issues {
            let _ = writeln!(out, "{}", style_issue_line(issue, color));
        }
        let hidden = (counts.blocking + counts.errors).saturating_sub(issues.len());
        if hidden > 0 {
            let _ = writeln!(
                out,
                "{}",
                paint(color, "2", &format!("  +{hidden} more in the Finding Log"))
            );
        }
    }
    append_hook_footer(&mut out, report, log_path, report_path, color);
    out
}

fn print_hook_summary(
    report: &report::Report,
    log_path: &std::path::Path,
    report_path: Option<&std::path::Path>,
    filter: Option<&str>,
    color: bool,
) {
    print!(
        "{}",
        format_hook_summary(report, log_path, report_path, filter, color)
    );
}

struct CountingWriter<W> {
    inner: W,
    bytes: usize,
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buffer)?;
        self.bytes += written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn print_report(report: &report::Report, format: Option<&str>) -> Result<usize, String> {
    if format == Some("json") {
        let stdout = io::stdout();
        let mut output = CountingWriter {
            inner: stdout.lock(),
            bytes: 0,
        };
        serde_json::to_writer(&mut output, report).map_err(|error| error.to_string())?;
        writeln!(output).map_err(|error| error.to_string())?;
        Ok(output.bytes)
    } else {
        report.print_table();
        Ok(0)
    }
}

fn write_json_report(report: &report::Report, path: &std::path::Path) -> Result<usize, String> {
    let file = fs::File::create(path)
        .map_err(|error| format!("cannot create report {}: {error}", path.display()))?;
    let mut output = CountingWriter {
        inner: io::BufWriter::new(file),
        bytes: 0,
    };
    serde_json::to_writer(&mut output, report)
        .map_err(|error| format!("cannot write report {}: {error}", path.display()))?;
    writeln!(output)
        .map_err(|error| format!("cannot finish report {}: {error}", path.display()))?;
    output
        .flush()
        .map_err(|error| format!("cannot flush report {}: {error}", path.display()))?;
    Ok(output.bytes)
}

fn write_finding_log(report: &report::Report, path: &std::path::Path) -> Result<(), String> {
    let file = fs::File::create(path)
        .map_err(|error| format!("cannot create finding log {}: {error}", path.display()))?;
    let mut output = io::BufWriter::new(file);
    report::write_finding_log(report, &mut output)
        .and_then(|()| output.flush())
        .map_err(|error| format!("cannot write finding log {}: {error}", path.display()))
}

fn append_catalog_smell(
    out: &mut String,
    smell: &policy::Smell,
    language: &str,
    id_width: usize,
    color: bool,
) {
    let rules_text = if smell.rules.is_empty() {
        format!("not applicable in {language}")
    } else {
        smell.rules.join(", ")
    };
    let rules_styled = paint(color, "2", &rules_text);
    if smell.id.len() <= id_width && smell.rules.len() <= 1 {
        let _ = writeln!(
            out,
            "  {}  {}  {rules_styled}",
            paint(color, "33", &format!("{:<id_width$}", smell.id)),
            smell.name
        );
    } else if smell.id.len() <= id_width {
        let _ = writeln!(
            out,
            "  {}  {}\n    {rules_styled}",
            paint(color, "33", &format!("{:<id_width$}", smell.id)),
            smell.name
        );
    } else {
        let _ = writeln!(
            out,
            "  {}  {}\n    {rules_styled}",
            paint(color, "33", &smell.id),
            smell.name
        );
    }
}

fn format_catalog(rule_pack: &str, color: bool) -> Result<String, String> {
    let registry = policy::registry(rule_pack)?;
    let categories: [(&str, &str, &str); 5] = [
        ("bloaters", "Bloaters", "--bloaters"),
        (
            "object-orientation-abusers",
            "Object-Orientation Abusers",
            "--oo-abusers",
        ),
        (
            "change-preventers",
            "Change Preventers",
            "--change-preventers",
        ),
        ("dispensables", "Dispensables", "--dispensables"),
        ("couplers", "Couplers", "--couplers"),
    ];
    let mut out = format!(
        "{}\n{}\n",
        paint(
            color,
            "1;36",
            &format!(
                "smells catalog ({} · {} · {} smells)",
                registry.rule_pack,
                registry.language,
                registry.smells.len()
            )
        ),
        paint(
            color,
            "2",
            "Filter any command with category flags or --smell <id>."
        )
    );
    for (category_id, title, flag) in categories {
        let items: Vec<&policy::Smell> = registry
            .smells
            .iter()
            .filter(|smell| smell.category == category_id)
            .collect();
        let id_width = items
            .iter()
            .map(|smell| smell.id.len())
            .filter(|&len| len <= 32)
            .max()
            .unwrap_or(20);
        let _ = writeln!(
            out,
            "\n{} {}",
            paint(color, "1", title),
            paint(color, "36", &format!("({flag})"))
        );
        for smell in items {
            append_catalog_smell(&mut out, smell, &registry.language, id_width, color);
        }
    }
    Ok(out)
}

fn run_catalog(rule_pack: &str, color: bool) -> Result<u8, String> {
    print!("{}", format_catalog(rule_pack, color)?);
    Ok(0)
}

fn run_rules(rule_pack: &str) -> Result<u8, String> {
    let _registry = policy::registry(rule_pack)?;
    println!("{}", policy::registry_json(rule_pack)?.trim());
    Ok(0)
}

pub(crate) fn run(args: &[String], scanner: &dyn Scanner) -> Result<u8, String> {
    let (normalized, no_color) = normalize_args(args);
    let color = !no_color && stdout_uses_color();
    let parsed = parse_normalized_command(&normalized).map_err(CommandError::into_message)?;
    execute(parsed, scanner, color)
}

fn execute(parsed: Command, scanner: &dyn Scanner, color: bool) -> Result<u8, String> {
    match parsed {
        Command::Help(topic) => {
            println!("{}", format_help(topic, color));
            Ok(0)
        }
        Command::Version => {
            println!("smells {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Command::Init(options) => init::run(&options, color),
        Command::Catalog(rule_pack) => run_catalog(&rule_pack, color),
        Command::Rules(rule_pack) => run_rules(&rule_pack),
        other => execute_policy_or_scan(other, scanner, color),
    }
}

fn execute_policy_or_scan(
    parsed: Command,
    scanner: &dyn Scanner,
    color: bool,
) -> Result<u8, String> {
    match parsed {
        Command::Validate(policy_path) => validate_contracts(&policy_path),
        Command::Show(options) => show_policy(&options),
        Command::Upgrade(options) => policy_upgrade::run(&options.policy_path, options.dry_run),
        Command::Check(options) => check(&options, scanner, color),
        Command::Doctor(options) => run_doctor(&options, color),
        _ => unreachable!("handled in execute"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_is_the_one_standard_policy_file_doctor_and_init_find() {
        let root =
            std::env::temp_dir().join(format!("smells-default-policy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        assert!(matches!(
            policy_or_default(None, &root),
            Err(CommandError::MissingPolicy(_))
        ));
        fs::write(root.join("smells-policy.json"), "{}").unwrap();
        assert_eq!(
            policy_or_default(None, &root).unwrap(),
            root.join("smells-policy.json")
        );
        fs::write(root.join("quality-policy.json"), "{}").unwrap();
        let Err(CommandError::Invalid(message)) = policy_or_default(None, &root) else {
            panic!("two standard policy files must be ambiguous");
        };
        assert!(
            message.contains("(quality-policy.json, smells-policy.json); pass --policy FILE"),
            "{message}"
        );
        assert_eq!(
            policy_or_default(Some(PathBuf::from("x.json")), &root).unwrap(),
            PathBuf::from("x.json")
        );
        let _ = fs::remove_dir_all(&root);
    }

    fn arguments(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).into()).collect()
    }

    struct FlushFails;

    impl Write for FlushFails {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("flush failed"))
        }
    }

    #[test]
    fn color_policy_respects_no_color_force_and_tty() {
        assert!(!color_enabled(true, true, Some("1")));
        assert!(color_enabled(false, false, Some("1")));
        assert!(!color_enabled(false, false, Some("0")));
        assert!(!color_enabled(false, false, Some("")));
        assert!(color_enabled(true, false, None));
        assert!(!color_enabled(false, false, None));
    }

    #[test]
    fn counting_writer_counts_delegated_writes_and_propagates_flush_failures() {
        let mut writer = CountingWriter {
            inner: FlushFails,
            bytes: 0,
        };

        writer.write_all(b"report").unwrap();

        assert_eq!(writer.bytes, 6);
        assert_eq!(writer.flush().unwrap_err().to_string(), "flush failed");
    }

    #[test]
    fn staged_display_prefix_names_the_policy_folder_from_the_repository_root() {
        assert_eq!(staged_display_prefix(Path::new("quality-policy.json")), "");
        assert_eq!(
            staged_display_prefix(Path::new("api/quality-policy.json")),
            "api/"
        );
        assert_eq!(
            staged_display_prefix(Path::new("apps/web/quality-policy.json")),
            "apps/web/"
        );
    }

    #[test]
    fn staged_is_rejected_in_contracts_mode_and_when_repeated() {
        let Err(contracts) = command(&arguments(&[
            "contracts",
            "validate",
            "--staged",
            "--policy",
            "quality-policy.json",
        ])) else {
            panic!("contracts mode accepted --staged");
        };
        assert_eq!(
            contracts.to_string(),
            "unknown, repeated or invalid option: --staged"
        );

        let Err(repeated) = command(&arguments(&[
            "check",
            "--staged",
            "--staged",
            "--policy",
            "quality-policy.json",
        ])) else {
            panic!("check mode accepted repeated --staged");
        };
        assert_eq!(
            repeated.to_string(),
            "unknown, repeated or invalid option: --staged"
        );
    }

    #[test]
    fn check_accepts_no_prompt_once() {
        let Ok(Command::Check(parsed)) = command(&arguments(&[
            "check",
            "--no-prompt",
            "--policy",
            "quality-policy.json",
        ])) else {
            panic!("check mode rejected --no-prompt");
        };
        assert!(parsed.no_prompt);

        let Err(repeated) = command(&arguments(&["check", "--no-prompt", "--no-prompt"])) else {
            panic!("check mode accepted repeated --no-prompt");
        };
        assert_eq!(
            repeated.to_string(),
            "unknown, repeated or invalid option: --no-prompt"
        );
    }

    #[test]
    fn base_ref_is_validated_and_mutually_exclusive_with_evidence() {
        let Ok(Command::Check(parsed)) = command(&arguments(&[
            "check",
            "--staged",
            "--base",
            "HEAD",
            "--policy",
            "quality-policy.json",
        ])) else {
            panic!("check mode rejected valid --base");
        };
        assert_eq!(parsed.base_ref.as_deref(), Some("HEAD"));

        let Err(conflict) = command(&arguments(&[
            "check",
            "--staged",
            "--base",
            "HEAD",
            "--evidence",
            "provider.json",
            "--policy",
            "quality-policy.json",
        ])) else {
            panic!("check mode accepted --base with --evidence");
        };
        assert_eq!(
            conflict.to_string(),
            "--evidence cannot be used with --base"
        );

        for invalid in [
            vec![
                "contracts",
                "validate",
                "--base",
                "HEAD",
                "--policy",
                "quality-policy.json",
            ],
            vec![
                "check",
                "--staged",
                "--base",
                "-bad",
                "--policy",
                "quality-policy.json",
            ],
        ] {
            assert!(command(&arguments(&invalid)).is_err());
        }
    }

    #[test]
    fn check_defaults_to_the_current_directory_and_a_finding_log() {
        let Ok(Command::Check(parsed)) =
            command(&arguments(&["check", "--policy", "quality-policy.json"]))
        else {
            panic!("bare check was rejected");
        };
        assert_eq!(parsed.source, Some(PathBuf::from(".")));
        assert_eq!(parsed.log_path, Some(PathBuf::from(DEFAULT_LOG)));

        for (format, log) in [("table", None), ("json", None)] {
            let Ok(Command::Check(parsed)) = command(&arguments(&[
                "check",
                "--policy",
                "quality-policy.json",
                "--format",
                format,
            ])) else {
                panic!("check rejected --format {format}");
            };
            assert_eq!(parsed.log_path, log);
        }

        let Ok(Command::Check(staged)) = command(&arguments(&[
            "check",
            "--staged",
            "--policy",
            "quality-policy.json",
            "--log",
            "custom.log",
        ])) else {
            panic!("staged check was rejected");
        };
        assert_eq!(staged.source, None);
        assert_eq!(staged.log_path, Some(PathBuf::from("custom.log")));

        let Err(both) = command(&arguments(&[
            "check",
            "--staged",
            "--path",
            ".",
            "--policy",
            "quality-policy.json",
        ])) else {
            panic!("check accepted --staged with --path");
        };
        assert_eq!(both.to_string(), "--staged and --path cannot be combined");
    }

    #[test]
    fn help_is_printed_for_any_command() {
        for (args, expected_topic, expected_snippet) in [
            (vec!["--help"], HelpTopic::Overview, "Quick start:"),
            (vec!["-h"], HelpTopic::Overview, "Exit codes:"),
            (vec!["init", "--help"], HelpTopic::Init, "smells init"),
            (vec!["check", "--help"], HelpTopic::Check, "smells check"),
            (vec!["doctor", "-h"], HelpTopic::Doctor, "smells doctor"),
            (
                vec!["policy", "show", "--help"],
                HelpTopic::PolicyShow,
                "smells policy show",
            ),
            (
                vec!["policy", "upgrade", "--help"],
                HelpTopic::PolicyUpgrade,
                "smells policy upgrade",
            ),
            (
                vec!["catalog", "--help"],
                HelpTopic::Catalog,
                "smells catalog",
            ),
            (
                vec!["contracts", "validate", "--help"],
                HelpTopic::ContractsValidate,
                "smells contracts validate",
            ),
            (vec!["rules", "-h"], HelpTopic::Rules, "smells rules"),
            (
                vec!["check", "--path", "src", "-h"],
                HelpTopic::Check,
                "smells-findings.log",
            ),
        ] {
            let Ok(Command::Help(topic)) = command(&arguments(&args)) else {
                panic!("expected help for {args:?}");
            };
            assert_eq!(topic, expected_topic, "{args:?}");
            assert!(
                help_text(topic).contains(expected_snippet),
                "{topic:?} missing {expected_snippet}"
            );
        }
    }

    #[test]
    fn init_command_parses_options_and_rejects_invalid_or_repeated_flags() {
        let Ok(Command::Init(parsed)) = command(&arguments(&[
            "init",
            "--path",
            "services/api",
            "--rule-pack",
            "python-v1",
            "--hook",
            "--force",
        ])) else {
            panic!("init rejected valid flags");
        };
        assert_eq!(parsed.path, PathBuf::from("services/api"));
        assert_eq!(parsed.rule_pack.as_deref(), Some("python-v1"));
        assert!(parsed.hook);
        assert!(parsed.force);

        let Ok(Command::Init(defaults)) = command(&arguments(&["init"])) else {
            panic!("bare init was rejected");
        };
        assert_eq!(defaults.path, PathBuf::from("."));
        assert_eq!(defaults.rule_pack, None);
        assert!(!defaults.hook);
        assert!(!defaults.force);

        for invalid in [
            vec!["init", "--hook", "--hook"],
            vec!["init", "--force", "--force"],
            vec!["init", "--path"],
            vec!["init", "--unknown", "x"],
        ] {
            assert!(command(&arguments(&invalid)).is_err(), "{invalid:?}");
        }

        assert!(matches!(
            command(&arguments(&["doctor"])),
            Ok(Command::Doctor(_))
        ));
        assert!(matches!(
            command(&arguments(&["rules"])),
            Ok(Command::Rules(_))
        ));
        assert!(matches!(
            command(&arguments(&["policy", "show", "--policy", "p.json"])),
            Ok(Command::Show(_))
        ));
        assert!(should_track_burn_rate(0, false, true));
        assert!(!should_track_burn_rate(1, false, true));
        assert!(!should_track_burn_rate(0, true, true));
        assert!(!should_track_burn_rate(0, false, false));
    }

    #[test]
    fn blocked_ratchet_burn_rate_is_labeled_as_a_projection() {
        let snap = |commit: &str, blocking| crate::burn_rate::BurnRateSnapshot {
            commit: commit.into(),
            commit_timestamp: 0,
            rule_pack: "python-v1".into(),
            scope: String::new(),
            score: 50,
            scanned_files: 10,
            blocking,
            review: 5,
            ignored: 0,
            is_adoption: false,
        };
        let trajectory = burn_rate::trajectory_between(
            "baseline",
            &snap("abcdef1", 99),
            &snap("1234567", 100),
            3,
            0,
        );
        let counts = VerdictCounts {
            errors: 0,
            blocking: 1,
            review: 0,
            crap_estimates: 0,
            ignored: 0,
        };
        let projected = hook_burn_rate_block(&trajectory, counts, true, false);
        assert!(
            projected.starts_with(
                "Lifetime burn rate if this commit landed (since baseline abcdef1, across 3 commits)\n  • Blockers 99 -> 100"
            ),
            "{projected}"
        );
        assert!(
            hook_burn_rate_block(&trajectory, counts, false, false)
                .starts_with("Lifetime burn rate (since baseline")
        );
        let passed = VerdictCounts {
            blocking: 0,
            ..counts
        };
        assert!(
            hook_burn_rate_block(&trajectory, passed, true, false)
                .starts_with("Lifetime burn rate (since baseline")
        );
        let errored = VerdictCounts {
            errors: 1,
            ..passed
        };
        assert!(
            hook_burn_rate_block(&trajectory, errored, true, false)
                .starts_with("Lifetime burn rate if this commit landed"),
            "an erroring hook scan blocks the commit too"
        );
    }

    #[test]
    fn verdict_explanation_covers_clean_review_blocked_error_and_ratchet_states() {
        let base = VerdictCounts {
            errors: 0,
            blocking: 0,
            review: 0,
            crap_estimates: 0,
            ignored: 0,
        };
        assert_eq!(
            verdict_explanation(base, None),
            "Clean: 0 blocking smells and 0 review signals (0 ignored)."
        );
        assert_eq!(
            verdict_explanation(
                VerdictCounts {
                    review: 3,
                    ignored: 1,
                    ..base
                },
                None
            ),
            "Passed: 0 blocking smells (3 non-blocking review signal(s), 1 ignored)."
        );
        assert_eq!(
            verdict_explanation(
                VerdictCounts {
                    review: 10,
                    crap_estimates: 7,
                    ..base
                },
                None
            ),
            "Passed: 0 blocking smells (3 non-blocking review signal(s) + 7 CRAP estimate(s), 0 ignored)."
        );
        assert_eq!(
            verdict_explanation(
                VerdictCounts {
                    blocking: 2,
                    review: 1,
                    ..base
                },
                None
            ),
            "Blocked: 2 blocking smell(s) found (1 review, 0 ignored)."
        );
        assert!(
            verdict_explanation(VerdictCounts { errors: 1, ..base }, None)
                .starts_with("Scan incomplete: 1 error(s)")
        );
        let mut ratchet = crate::core::ratchet::RatchetSummary {
            reference_ref: "HEAD".into(),
            reference_commit: "abc1234".into(),
            reference_blockers: 5,
            candidate_blockers: 5,
            regressed_blockers: 0,
            legacy_within_envelope: 5,
            reference_review: 2,
            reference_comparable_review: 2,
            legacy_review: 2,
            legacy_review_keys: std::collections::BTreeSet::new(),
            burndown_delta: 0,
            reference_suppressions: 0,
            candidate_suppressions: 0,
            new_suppressions: 0,
            suppression_guardrail_triggered: false,
            policy_changed: false,
            policy_weakened_rules: Vec::new(),
        };
        assert_eq!(
            verdict_explanation(base, Some(&ratchet)),
            "Passed: 0 new blocking smells since HEAD (5 legacy blocking smell(s) unchanged; 0 review, 0 ignored)."
        );
        // The verdict's review total matches the burn-rate line: CRAP estimates apart.
        assert_eq!(
            verdict_explanation(
                VerdictCounts {
                    review: 1824,
                    crap_estimates: 1179,
                    ..base
                },
                Some(&ratchet)
            ),
            "Passed: 0 new blocking smells since HEAD (5 legacy blocking smell(s) unchanged; 645 review + 1179 CRAP estimate(s), 0 ignored)."
        );
        ratchet.burndown_delta = -2;
        ratchet.legacy_within_envelope = 3;
        assert_eq!(
            verdict_explanation(base, Some(&ratchet)),
            "Passed: 0 new blocking smells and paid down 2 legacy blocker(s) since HEAD (3 legacy left; 0 review, 0 ignored)."
        );
        assert_eq!(
            verdict_explanation(
                VerdictCounts {
                    blocking: 1,
                    ..base
                },
                Some(&ratchet)
            ),
            "Blocked: 1 new or worsened blocking smell(s) since HEAD (3 legacy blocking smell(s) unchanged; 0 review, 0 ignored)."
        );
    }

    #[test]
    fn hook_skip_line_names_the_policy_folder_and_an_empty_commit() {
        assert_eq!(
            hook_skip_line(0, Path::new("")),
            "✓ smells: scan skipped: nothing is staged, so nothing new can be found against HEAD"
        );
        assert_eq!(
            hook_skip_line(0, Path::new("backend")),
            "✓ smells: scan skipped: nothing is staged under backend/, the folder this policy scans, so nothing new can be found against HEAD"
        );
        assert_eq!(
            hook_skip_line(2, Path::new("")),
            "✓ smells: scan skipped: none of the 2 staged change(s) touch a scanned source, manifest, migration file, link or the policy, so nothing new can be found against HEAD"
        );
        assert_eq!(
            hook_skip_line(1, Path::new("backend")),
            "✓ smells: scan skipped: none of the 1 staged change(s) under backend/ touch a scanned source, manifest, migration file, link or the policy, so nothing new can be found against HEAD"
        );
    }

    #[test]
    fn help_given_as_an_option_value_is_not_help() {
        for args in [
            vec!["check", "--path", "-h", "--policy", "quality-policy.json"],
            vec![
                "check",
                "--base",
                "--help",
                "--policy",
                "quality-policy.json",
            ],
            vec!["doctor", "--policy", "-h"],
            vec!["rules", "--rule-pack", "--help"],
            vec!["init", "--path", "-h"],
            vec!["doctor", "--category", "-h"],
            vec![
                "check",
                "--smell",
                "--help",
                "--policy",
                "quality-policy.json",
            ],
        ] {
            assert!(
                !matches!(command(&arguments(&args)), Ok(Command::Help(_))),
                "{args:?}"
            );
        }
    }

    #[test]
    fn category_and_smell_flags_parse_across_check_doctor_init_and_policy_show() {
        let Ok(Command::Doctor(doc)) = command(&arguments(&[
            "doctor",
            "--no-prompt",
            "--path",
            "app",
            "--base",
            "HEAD",
            "--bloaters",
            "--oo-abusers",
            "--smell",
            "Feature_Envy",
            "--format",
            "json",
        ])) else {
            panic!("doctor rejected category/smell flags");
        };
        assert!(doc.no_prompt);
        assert_eq!(doc.source, PathBuf::from("app"));
        assert_eq!(doc.base_ref.as_deref(), Some("HEAD"));
        assert_eq!(doc.format.as_deref(), Some("json"));
        assert_eq!(
            doc.selection.only_groups,
            vec!["bloaters", "object-orientation-abusers"]
        );
        assert_eq!(doc.selection.only_smells, vec!["feature-envy"]);

        let Ok(Command::Init(init_opts)) = command(&arguments(&[
            "init",
            "--hook",
            "--change-preventers",
            "--dispensables",
            "--couplers",
            "--category",
            "bloaters",
        ])) else {
            panic!("init rejected category flags");
        };
        assert!(init_opts.hook);
        assert_eq!(
            init_opts.selection.only_groups,
            vec!["change-preventers", "dispensables", "couplers", "bloaters"]
        );

        let Ok(Command::Check(chk)) = command(&arguments(&[
            "check",
            "--policy",
            "quality-policy.json",
            "--smell",
            "long-method",
            "--object-orientation-abusers",
            "--base",
            "HEAD",
        ])) else {
            panic!("check rejected category/smell flags");
        };
        assert_eq!(chk.base_ref.as_deref(), Some("HEAD"));
        assert_eq!(
            chk.selection.only_groups,
            vec!["object-orientation-abusers"]
        );
        assert_eq!(chk.selection.only_smells, vec!["long-method"]);

        let Ok(Command::Show(show)) = command(&arguments(&[
            "policy",
            "show",
            "--policy",
            "quality-policy.json",
            "--category",
            "oo-abusers",
        ])) else {
            panic!("policy show rejected --category");
        };
        assert_eq!(
            show.selection.only_groups,
            vec!["object-orientation-abusers"]
        );

        for bad in [
            vec!["doctor", "--category", "unknown"],
            vec!["doctor", "--category"],
            vec!["doctor", "--category", "-bad"],
            vec!["doctor", "--smell"],
            vec!["doctor", "--smell", "-bad"],
        ] {
            assert!(command(&arguments(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn help_overview_documents_all_23_smells_categories_and_workflows() {
        let registry = policy::registry("rust-v1").unwrap();
        assert!(HELP_OVERVIEW.contains("What is smells?"));
        assert!(HELP_OVERVIEW.contains("smells doctor vs. smells check:"));
        assert!(HELP_OVERVIEW.contains("Anatomy of a finding & the Finding Log"));
        assert!(HELP_OVERVIEW.contains("Pre-commit hook"));
        for smell in &registry.smells {
            assert!(
                HELP_OVERVIEW.contains(&smell.id),
                "HELP_OVERVIEW missing canonical smell {}",
                smell.id
            );
        }
        assert!(HELP_INIT.contains("--bloaters"));
        assert!(HELP_DOCTOR.contains("--bloaters"));
        assert!(HELP_CHECK.contains("--smell"));
        assert!(HELP_POLICY_SHOW.contains("--category"));
    }

    #[test]
    fn format_hook_summary_and_skip_line_render_spaced_plain_and_colored_views() {
        let policy_text = include_str!("../../../examples/quality-policy.json");
        let registry = policy::registry_for_policy(policy_text).unwrap();
        let policy = policy::parse(policy_text, &registry).unwrap();
        let mut report = report::Report::new(
            &registry,
            &policy,
            "working_tree",
            &[],
            &crate::core::model::History::default(),
        );
        report.summary.verdict = "passed_clean".into();
        let clean = format_hook_summary(
            &report,
            Path::new("smells-findings.log"),
            Some(Path::new("smells-report.json")),
            Some("bloaters"),
            false,
        );
        assert!(clean.contains("✓ Clean:"), "{clean}");
        assert!(clean.contains("Filter: bloaters\n"), "{clean}");
        assert!(
            clean.contains("\nScan summary | verdict: passed_clean"),
            "{clean}"
        );
        assert!(
            clean.contains("Finding Log: smells-findings.log\n"),
            "{clean}"
        );
        assert!(
            clean.contains("JSON Evidence Report: smells-report.json\n"),
            "{clean}"
        );
        assert!(!clean.contains("\x1b["), "{clean}");

        let colored_clean = format_hook_summary(
            &report,
            Path::new("smells-findings.log"),
            None,
            Some("bloaters"),
            true,
        );
        assert!(
            colored_clean.contains("\x1b[1;32m✓ Clean:"),
            "{colored_clean}"
        );
        assert!(
            colored_clean.contains("\x1b[36mFilter: bloaters\x1b[0m"),
            "{colored_clean}"
        );
    }

    #[test]
    fn hook_summary_headings_banners_errors_and_skip_line_style_every_state() {
        let policy_text = include_str!("../../../examples/quality-policy.json");
        let registry = policy::registry_for_policy(policy_text).unwrap();
        let policy = policy::parse(policy_text, &registry).unwrap();
        let mut report = report::Report::new(
            &registry,
            &policy,
            "working_tree",
            &[],
            &crate::core::model::History::default(),
        );
        let counts_err = VerdictCounts {
            errors: 2,
            blocking: 0,
            review: 0,
            crap_estimates: 0,
            ignored: 0,
        };
        assert!(verdict_banner(counts_err, None, false).starts_with("✗ Scan incomplete:"));
        assert!(verdict_banner(counts_err, None, true).starts_with("\x1b[1;31m✗ Scan incomplete:"));
        let counts_block = VerdictCounts {
            errors: 0,
            blocking: 2,
            ..counts_err
        };
        assert!(verdict_banner(counts_block, None, false).starts_with("✗ Blocked:"));
        assert_eq!(
            issues_heading(counts_block, 2, false),
            "Blocking findings (showing 2 of 2)"
        );
        assert_eq!(
            issues_heading(counts_err, 2, false),
            "Scanner errors (showing 2 of 2)"
        );
        let counts_both = VerdictCounts {
            errors: 1,
            blocking: 2,
            ..counts_err
        };
        assert_eq!(
            issues_heading(counts_both, 3, false),
            "Blocking findings and errors (showing 3 of 3)"
        );

        // One error shows its section with no "+N more" footer; four errors show "+2 more".
        report.error("first error");
        report.summary.error_count = 1;
        report.summary.verdict = "incomplete_error".into();
        let one_err =
            format_hook_summary(&report, Path::new("smells-findings.log"), None, None, false);
        assert!(
            one_err.contains("Scanner errors (showing 1 of 1)\n  E000001"),
            "{one_err}"
        );
        assert!(!one_err.contains("more in the Finding Log"), "{one_err}");
        for msg in ["second error", "third error", "fourth error"] {
            report.error(msg);
        }
        report.summary.error_count = 4;
        report.summary.blocking_findings = 1;
        let many_err =
            format_hook_summary(&report, Path::new("smells-findings.log"), None, None, false);
        assert!(
            many_err.contains("Blocking findings and errors (showing 3 of 5)\n"),
            "{many_err}"
        );
        assert!(
            many_err.contains("  +2 more in the Finding Log\n"),
            "{many_err}"
        );
    }

    #[test]
    fn style_issue_and_skip_lines_handle_two_line_tty_cards_and_fallbacks() {
        let styled_issue = style_issue_line(
            "F000001 | blocking | rust.function_lines | src/lib.rs:10:1 — Long Method (`f`: function lines 120, matches > 100)",
            true,
        );
        assert!(
            styled_issue.contains("\x1b[1;31mF000001\x1b[0m"),
            "{styled_issue}"
        );
        assert!(
            styled_issue.contains("\x1b[36msrc/lib.rs:10:1\x1b[0m"),
            "{styled_issue}"
        );
        assert!(styled_issue.contains("Long Method (`f`)"), "{styled_issue}");
        assert!(styled_issue.contains("\n           "), "{styled_issue}");
        assert!(
            styled_issue.contains("function lines 120, matches > 100"),
            "{styled_issue}"
        );
        let err_issue = style_issue_line(
            "E000001 | scanner_error | scanner | src/lib.rs:1:1 — syntax error",
            true,
        );
        assert!(err_issue.contains("syntax error"), "{err_issue}");
        assert_eq!(style_issue_line("raw", true), "  \x1b[1;31mraw\x1b[0m");
        assert_eq!(
            style_issue_line("head — tail", true),
            "  \x1b[1;31mhead\x1b[0m — tail"
        );
        assert_eq!(
            style_skip_line("✓ smells: scan skipped: ok", false),
            "✓ smells: scan skipped: ok"
        );
        assert_eq!(
            style_skip_line("✓ smells: scan skipped: ok", true),
            "\x1b[1;32m✓\x1b[0m \x1b[2msmells: scan skipped: ok\x1b[0m"
        );
        assert_eq!(style_skip_line("plain", true), "plain");
    }

    #[test]
    fn tty_footer_summarizes_blockers_and_ratchet_next_step_hints() {
        let policy_text = include_str!("../../../examples/quality-policy.json");
        let registry = policy::registry_for_policy(policy_text).unwrap();
        let policy = policy::parse(policy_text, &registry).unwrap();
        let mut report = report::Report::new(
            &registry,
            &policy,
            "working_tree",
            &[],
            &crate::core::model::History::default(),
        );
        report.summary.blocking_findings = 2;
        report.summary.error_count = 0;
        let tty_blocked =
            format_hook_summary(&report, Path::new("smells-findings.log"), None, None, true);
        assert!(tty_blocked.contains("Summary: 2 blocking"), "{tty_blocked}");
        assert!(
            tty_blocked.contains("Next: fix the blockers above"),
            "{tty_blocked}"
        );
        report.ratchet = Some(crate::core::ratchet::RatchetSummary {
            reference_ref: "HEAD".into(),
            reference_commit: "abcdef1".into(),
            reference_blockers: 3,
            candidate_blockers: 5,
            regressed_blockers: 2,
            legacy_within_envelope: 3,
            reference_review: 1,
            reference_comparable_review: 1,
            legacy_review: 1,
            legacy_review_keys: std::collections::BTreeSet::new(),
            burndown_delta: 2,
            reference_suppressions: 0,
            candidate_suppressions: 0,
            new_suppressions: 0,
            suppression_guardrail_triggered: false,
            policy_changed: false,
            policy_weakened_rules: Vec::new(),
        });
        let tty_ratchet =
            format_hook_summary(&report, Path::new("smells-findings.log"), None, None, true);
        assert!(
            tty_ratchet.contains("base HEAD (3 legacy unchanged, delta +2)"),
            "{tty_ratchet}"
        );
        assert!(
            tty_ratchet.contains("Next: fix and re-stage"),
            "{tty_ratchet}"
        );
    }

    #[test]
    fn normalize_args_catalog_color_help_and_typo_hints_work_end_to_end() {
        let (norm, no_color) = normalize_args(&arguments(&[
            "check",
            "--no-color",
            "--smell=long-method",
            "--policy=custom=v2.json",
            "--path",
            "--smell=literal",
        ]));
        assert!(no_color);
        assert_eq!(
            norm,
            arguments(&[
                "check",
                "--smell",
                "long-method",
                "--policy",
                "custom=v2.json",
                "--path",
                "--smell=literal",
            ])
        );
        let Ok(Command::Check(parsed)) = command(&arguments(&[
            "check",
            "--policy=quality-policy.json",
            "--smell=long-method",
            "--category=bloaters",
        ])) else {
            panic!("--flag=value failed");
        };
        assert_eq!(parsed.selection.only_smells, vec!["long-method"]);
        assert_eq!(parsed.selection.only_groups, vec!["bloaters"]);
        assert!(!matches!(
            command(&arguments(&[
                "check",
                "--path=-h",
                "--policy=quality-policy.json"
            ])),
            Ok(Command::Help(_))
        ));

        let Err(typo) = command(&arguments(&["doctor", "--bloater"])) else {
            panic!("doctor accepted --bloater");
        };
        assert!(
            typo.to_string().contains("did you mean `--bloaters`?"),
            "{typo}"
        );
        let no_hint = unknown_option("--totally-unrelated-xyz");
        assert!(!no_hint.contains("did you mean"), "{no_hint}");

        assert!(matches!(
            command(&arguments(&["catalog"])),
            Ok(Command::Catalog(ref pack)) if pack == "rust-v1"
        ));
        assert!(matches!(
            command(&arguments(&["catalog", "--rule-pack=python-v1"])),
            Ok(Command::Catalog(ref pack)) if pack == "python-v1"
        ));
        assert!(matches!(
            command(&arguments(&["catalog", "--help"])),
            Ok(Command::Help(HelpTopic::Catalog))
        ));
    }

    #[test]
    fn catalog_and_help_formatting_align_categories_and_style_every_line_kind() {
        let cat_plain = format_catalog("rust-v1", false).unwrap();
        assert!(cat_plain.contains("smells catalog (rust-v1"), "{cat_plain}");
        assert!(
            cat_plain.contains(
                "  long-method          Long Method\n    rust.function_lines, rust.function_crap\n"
            ),
            "{cat_plain}"
        );
        assert!(
            cat_plain
                .contains("  long-parameter-list  Long Parameter List  rust.function_arguments\n"),
            "{cat_plain}"
        );
        assert!(
            cat_plain.contains("  refused-bequest    Refused Bequest  not applicable in rust\n"),
            "{cat_plain}"
        );
        assert!(
            cat_plain.contains("  alternative-classes-with-different-interfaces  Alternative Classes with Different Interfaces\n    rust.alternative_interfaces, rust.port_conformance\n"),
            "{cat_plain}"
        );
        let bloaters_section = cat_plain
            .split("Object-Orientation Abusers")
            .next()
            .unwrap();
        assert!(
            !bloaters_section.contains("feature-envy"),
            "{bloaters_section}"
        );
        let cat_color = format_catalog("python-v1", true).unwrap();
        assert!(
            cat_color.contains("\x1b[1;36msmells catalog (python-v1"),
            "{cat_color}"
        );
        assert_eq!(style_help_line(0, "title"), "\x1b[1;36mtitle\x1b[0m");
        assert_eq!(style_help_line(1, ""), "");
        assert_eq!(
            style_help_line(1, "What is smells?"),
            "\x1b[1mWhat is smells?\x1b[0m"
        );
        assert_eq!(style_help_line(1, "Commands:"), "\x1b[1mCommands:\x1b[0m");
        assert_eq!(style_help_line(1, "  Indented:"), "  Indented:");
        assert_eq!(
            style_help_line(1, "  --bloaters"),
            "\x1b[36m  --bloaters\x1b[0m"
        );
        assert_eq!(style_help_line(1, "plain text"), "plain text");
        assert!(format_help(HelpTopic::Overview, true).contains("\x1b[1;36msmells"));
        assert_eq!(format_help(HelpTopic::Catalog, false), HELP_CATALOG);
    }
}
