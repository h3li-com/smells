//! Local repo-maturation burn-rate telemetry ledger and formatting helpers.
//!
//! Stores compact commit-indexed snapshots in `.git/smells/burn-rate.jsonl` so
//! pre-commit hooks, `smells check`, `smells-findings.log`, and `smells doctor`
//! can surface lifetime smell burn rate (e.g. `700 -> 300`, `-57%`) in under a
//! millisecond without adding any committed baseline file or affecting gating.

use std::{
    cmp::Ordering,
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::{Deserialize, Serialize};

const LEDGER_GIT_PATH: &str = "smells/burn-rate.jsonl";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct BurnRateSnapshot {
    pub commit: String,
    pub commit_timestamp: u64,
    #[serde(default)]
    pub rule_pack: String,
    /// Scanned folder relative to the Git work-tree root (`""` for the root), so
    /// two subprojects that share a rule pack keep separate trajectories.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scope: String,
    pub score: u8,
    pub scanned_files: usize,
    pub blocking: usize,
    pub review: usize,
    pub ignored: usize,
    #[serde(default)]
    pub is_adoption: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct BurnRateTrajectory {
    pub origin_label: String,
    pub origin_commit: String,
    pub origin_score: u8,
    pub current_score: u8,
    pub score_delta: isize,
    pub origin_blocking: usize,
    pub current_blocking: usize,
    pub blocking_delta: isize,
    pub blocking_percent_change: Option<isize>,
    pub origin_review: usize,
    pub current_review: usize,
    pub review_delta: isize,
    pub review_percent_change: Option<isize>,
    pub origin_ignored: usize,
    pub current_ignored: usize,
    pub ignored_delta: isize,
    pub commits_elapsed: usize,
    pub days_elapsed: usize,
    pub trend: &'static str,
}

pub(crate) fn ledger_path(root: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .args([
            "-C",
            &root.to_string_lossy(),
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            LEDGER_GIT_PATH,
        ])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let trimmed = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

pub(crate) fn load_ledger(path: &Path) -> Vec<BurnRateSnapshot> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<BurnRateSnapshot>(line).ok())
        .collect()
}

/// Returns the scanned folder relative to the Git work-tree root, without a
/// trailing slash (`""` for the root or outside Git).
pub(crate) fn ledger_scope(root: &Path) -> String {
    Command::new("git")
        .args(["-C", &root.to_string_lossy(), "rev-parse", "--show-prefix"])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .trim()
                .trim_end_matches('/')
                .to_owned()
        })
        .unwrap_or_default()
}

/// Entries belong to one trajectory per `(rule_pack, scope)`. Legacy lines that
/// predate `rule_pack` belong only to the repository-root trajectory, so they
/// never leak into a subproject's baseline.
fn matches_key(entry: &BurnRateSnapshot, rule_pack: &str, scope: &str) -> bool {
    entry.scope == scope && (entry.rule_pack == rule_pack || entry.rule_pack.is_empty())
}

/// Returns the policy-adoption snapshot for `(rule_pack, scope)` when present,
/// or else the earliest recorded baseline for that key (or a legacy entry).
pub(crate) fn origin_for_pack<'a>(
    entries: &'a [BurnRateSnapshot],
    rule_pack: &str,
    scope: &str,
) -> Option<&'a BurnRateSnapshot> {
    entries
        .iter()
        .find(|entry| matches_key(entry, rule_pack, scope) && entry.is_adoption)
        .or_else(|| {
            entries
                .iter()
                .find(|entry| matches_key(entry, rule_pack, scope))
        })
}

/// Counts review signals excluding non-blocking `*.function_crap` estimates so
/// `smells check` and `smells doctor` record apples-to-apples review counts in
/// `.git/smells/burn-rate.jsonl` regardless of whether LCOV coverage was passed.
pub(crate) fn comparable_review_count(report: &crate::report::Report) -> usize {
    let non_blocking_crap = report
        .evidence
        .findings
        .iter()
        .filter(|finding| {
            !finding.blocking
                && finding.rule_id.ends_with(".function_crap")
                && matches!(finding.status.as_str(), "indicator" | "reported_by_role")
        })
        .count();
    report
        .summary
        .review_signals
        .saturating_sub(non_blocking_crap)
}

/// Inserts or updates a `(commit, rule_pack, scope)` snapshot, keeping entries ordered
/// by commit timestamp so `origin_for_pack` always returns the earliest baseline
/// for that rule pack.
pub(crate) fn upsert_snapshot(
    entries: &mut Vec<BurnRateSnapshot>,
    snapshot: BurnRateSnapshot,
    overwrite_existing: bool,
) {
    if let Some(existing) = entries.iter_mut().find(|entry| {
        entry.commit == snapshot.commit && matches_key(entry, &snapshot.rule_pack, &snapshot.scope)
    }) {
        if overwrite_existing {
            *existing = snapshot;
        }
        return;
    }
    entries.push(snapshot);
    entries.sort_by_key(|entry| entry.commit_timestamp);
}

pub(crate) fn save_ledger(path: &Path, entries: &[BurnRateSnapshot]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut out = String::new();
    for entry in entries {
        if let Ok(line) = serde_json::to_string(entry) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    fs::write(path, out)
}

pub(crate) fn record_snapshot(
    root: &Path,
    snapshot: BurnRateSnapshot,
    overwrite_existing: bool,
) -> Option<Vec<BurnRateSnapshot>> {
    let path = ledger_path(root)?;
    let mut entries = load_ledger(&path);
    upsert_snapshot(&mut entries, snapshot, overwrite_existing);
    let _ = save_ledger(&path, &entries);
    Some(entries)
}

pub(crate) fn origin_label(origin: &BurnRateSnapshot) -> &'static str {
    if origin.is_adoption {
        "adoption"
    } else {
        "baseline"
    }
}

/// Updates the local `.git/smells/burn-rate.jsonl` ledger from a completed `smells check`
/// and returns the lifetime maturation trajectory from the earliest recorded commit.
pub(crate) fn track_check(
    root: &Path,
    report: &crate::report::Report,
    staged: bool,
) -> Option<BurnRateTrajectory> {
    if let Some(ratchet) = &report.ratchet {
        return track_ratchet_check(root, report, ratchet, staged);
    }
    track_working_tree_check(root, report)
}

fn track_ratchet_check(
    root: &Path,
    report: &crate::report::Report,
    ratchet: &crate::core::ratchet::RatchetSummary,
    staged: bool,
) -> Option<BurnRateTrajectory> {
    let path = ledger_path(root)?;
    let mut entries = load_ledger(&path);
    let files = report.scanned_files.len();
    let rule_pack = crate::report::rule_pack(report);
    let scope = ledger_scope(root);
    let candidate_review = comparable_review_count(report);
    if !ratchet.reference_commit.is_empty() {
        let ref_snapshot = BurnRateSnapshot {
            commit: ratchet.reference_commit.clone(),
            commit_timestamp: crate::doctor::git_commit_timestamp(root, &ratchet.reference_commit)
                .unwrap_or(0),
            rule_pack: rule_pack.to_owned(),
            scope: scope.clone(),
            score: crate::doctor::health_score(
                files,
                ratchet.reference_blockers,
                ratchet.reference_comparable_review,
            ),
            scanned_files: files,
            blocking: ratchet.reference_blockers,
            review: ratchet.reference_comparable_review,
            ignored: ratchet.reference_suppressions,
            is_adoption: false,
        };
        upsert_snapshot(&mut entries, ref_snapshot, false);
        let _ = save_ledger(&path, &entries);
    }
    let origin = origin_for_pack(&entries, rule_pack, &scope)?;
    let current = BurnRateSnapshot {
        commit: if staged {
            "staged".into()
        } else {
            crate::doctor::git_rev_parse(root, "HEAD").unwrap_or_default()
        },
        commit_timestamp: crate::doctor::git_commit_timestamp(root, "HEAD").unwrap_or(0),
        rule_pack: rule_pack.to_owned(),
        scope,
        score: crate::doctor::health_score(files, ratchet.candidate_blockers, candidate_review),
        scanned_files: files,
        blocking: ratchet.candidate_blockers,
        review: candidate_review,
        ignored: ratchet.candidate_suppressions,
        is_adoption: false,
    };
    let (commits_between, days_elapsed) = crate::doctor::git_commit_distance(root, &origin.commit);
    let commits_elapsed = commits_between + usize::from(staged);
    Some(trajectory_between(
        origin_label(origin),
        origin,
        &current,
        commits_elapsed,
        days_elapsed,
    ))
}

fn track_working_tree_check(
    root: &Path,
    report: &crate::report::Report,
) -> Option<BurnRateTrajectory> {
    let head = crate::doctor::git_rev_parse(root, "HEAD")?;
    let head_ts = crate::doctor::git_commit_timestamp(root, "HEAD").unwrap_or(0);
    let files = report.scanned_files.len();
    let rule_pack = crate::report::rule_pack(report);
    let scope = ledger_scope(root);
    let review = comparable_review_count(report);
    let current = BurnRateSnapshot {
        commit: head.clone(),
        commit_timestamp: head_ts,
        rule_pack: rule_pack.to_owned(),
        scope: scope.clone(),
        score: crate::doctor::health_score(files, report.summary.blocking_findings, review),
        scanned_files: files,
        blocking: report.summary.blocking_findings,
        review,
        ignored: report.summary.ignored_findings,
        is_adoption: false,
    };
    let path = ledger_path(root)?;
    let mut entries = load_ledger(&path);
    if !crate::doctor::git_working_tree_dirty(root) {
        upsert_snapshot(&mut entries, current.clone(), true);
        let _ = save_ledger(&path, &entries);
    }
    let origin = origin_for_pack(&entries, rule_pack, &scope)?;
    let changed = origin.commit != head
        || origin.blocking != current.blocking
        || origin.review != current.review;
    if !changed {
        return None;
    }
    let (commits_elapsed, days_elapsed) = crate::doctor::git_commit_distance(root, &origin.commit);
    Some(trajectory_between(
        origin_label(origin),
        origin,
        &current,
        commits_elapsed,
        days_elapsed,
    ))
}

pub(crate) fn percent_change(base: usize, delta: isize) -> Option<isize> {
    if base == 0 {
        return None;
    }
    let abs_pct = (delta.unsigned_abs().saturating_mul(100) + base / 2) / base;
    if abs_pct == 0 {
        return None;
    }
    let signed = abs_pct.cast_signed();
    Some(if delta.is_negative() { -signed } else { signed })
}

pub(crate) fn trend_label(blocking_delta: isize, review_delta: isize) -> &'static str {
    match (blocking_delta.cmp(&0), review_delta.cmp(&0)) {
        (Ordering::Less, _) | (Ordering::Equal, Ordering::Less) => "Improving",
        (Ordering::Greater, _) | (Ordering::Equal, Ordering::Greater) => "Growing debt",
        (Ordering::Equal, Ordering::Equal) => "Holding steady",
    }
}

pub(crate) fn format_tenths(tenths: usize) -> String {
    format!("{}.{}", tenths / 10, tenths % 10)
}

fn format_rate(tenths: usize) -> String {
    if tenths == 0 {
        "<0.1".into()
    } else {
        format!("~{}", format_tenths(tenths))
    }
}

pub(crate) fn format_span(commits: usize, days: usize) -> String {
    if commits == 0 {
        return "in uncommitted changes".into();
    }
    let noun = if commits == 1 { "commit" } else { "commits" };
    if days > 0 {
        format!("across {commits} {noun} ({days}d)")
    } else {
        format!("across {commits} {noun}")
    }
}

/// Beyond this many commits a linear projection says nothing useful, so the
/// ETA is reported as a bound instead of a falsely precise count.
const ETA_HORIZON_COMMITS: usize = 1000;

pub(crate) fn format_metric_pace(
    delta: isize,
    current: usize,
    unit: &str,
    commits: usize,
    days: usize,
) -> String {
    if commits == 0 {
        return String::new();
    }
    let (direction, burned) = match delta.cmp(&0) {
        Ordering::Less => ("burned", true),
        Ordering::Greater => ("added", false),
        Ordering::Equal => return String::new(),
    };
    let abs_delta = delta.unsigned_abs();
    let per_commit_tenths = (abs_delta.saturating_mul(10) + commits / 2) / commits;
    let mut pace = format!(
        "{} {unit} {direction}/commit",
        format_rate(per_commit_tenths)
    );
    if days >= 3 {
        let per_week_tenths = (abs_delta.saturating_mul(70) + days / 2) / days;
        let _ = write!(pace, " ({}/week)", format_rate(per_week_tenths));
    }
    if burned && current > 0 {
        let remaining = current.saturating_mul(commits).div_ceil(abs_delta);
        if remaining > ETA_HORIZON_COMMITS {
            let _ = write!(
                pace,
                " · over {ETA_HORIZON_COMMITS} commits to 0 {unit} at this pace"
            );
        } else {
            let _ = write!(pace, " · ~{remaining} commits to 0 {unit} at this pace");
        }
    }
    pace
}

pub(crate) fn format_pace_for_deltas(
    blocking_delta: isize,
    current_blocking: usize,
    review_delta: isize,
    current_review: usize,
    commits: usize,
    days: usize,
) -> String {
    if blocking_delta != 0 {
        format_metric_pace(blocking_delta, current_blocking, "blockers", commits, days)
    } else {
        format_metric_pace(review_delta, current_review, "review", commits, days)
    }
}

pub(crate) fn format_delta_with_percent(base: usize, delta: isize, unit: &str) -> String {
    match percent_change(base, delta) {
        Some(pct) => format!("{delta:+} {unit} ({pct:+}%)"),
        None => format!("{delta:+} {unit}"),
    }
}

fn format_transition(base: usize, current: usize, delta: isize, pct: Option<isize>) -> String {
    match pct {
        Some(pct) => format!("{base} -> {current} ({delta:+}, {pct:+}%)"),
        None => format!("{base} -> {current} ({delta:+})"),
    }
}

pub(crate) fn trajectory_between(
    origin_label: &str,
    origin: &BurnRateSnapshot,
    current: &BurnRateSnapshot,
    commits_elapsed: usize,
    days_elapsed: usize,
) -> BurnRateTrajectory {
    let blocking_delta = current.blocking.cast_signed() - origin.blocking.cast_signed();
    let review_delta = current.review.cast_signed() - origin.review.cast_signed();
    let ignored_delta = current.ignored.cast_signed() - origin.ignored.cast_signed();
    BurnRateTrajectory {
        origin_label: origin_label.into(),
        origin_commit: origin.commit.clone(),
        origin_score: origin.score,
        current_score: current.score,
        score_delta: isize::from(current.score) - isize::from(origin.score),
        origin_blocking: origin.blocking,
        current_blocking: current.blocking,
        blocking_delta,
        blocking_percent_change: percent_change(origin.blocking, blocking_delta),
        origin_review: origin.review,
        current_review: current.review,
        review_delta,
        review_percent_change: percent_change(origin.review, review_delta),
        origin_ignored: origin.ignored,
        current_ignored: current.ignored,
        ignored_delta,
        commits_elapsed,
        days_elapsed,
        trend: trend_label(blocking_delta, review_delta),
    }
}

fn paint_ansi(color: bool, code: &str, text: &str) -> String {
    if color {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

fn delta_ansi_code(delta: isize) -> &'static str {
    match delta.cmp(&0) {
        Ordering::Less => "32",
        Ordering::Greater => "31",
        Ordering::Equal => "2",
    }
}

fn trend_ansi_code(trend: &str) -> &'static str {
    match trend {
        "Improving" => "32",
        "Growing debt" => "31",
        _ => "2",
    }
}

/// Multi-line terminal trajectory block, led by `label` (the check summary says
/// whether it is the lifetime trend or a blocked commit's projection).
pub(crate) fn format_terminal_block(
    trajectory: &BurnRateTrajectory,
    label: &str,
    color: bool,
) -> String {
    let short_commit: String = trajectory.origin_commit.chars().take(7).collect();
    let span = format_span(trajectory.commits_elapsed, trajectory.days_elapsed);
    let header = paint_ansi(
        color,
        "1",
        &format!(
            "{label} (since {} {short_commit}, {span})",
            trajectory.origin_label
        ),
    );
    let bullet = paint_ansi(color, "2", "•");
    let blockers = paint_ansi(
        color,
        delta_ansi_code(trajectory.blocking_delta),
        &format_transition(
            trajectory.origin_blocking,
            trajectory.current_blocking,
            trajectory.blocking_delta,
            trajectory.blocking_percent_change,
        ),
    );
    let review = paint_ansi(
        color,
        delta_ansi_code(trajectory.review_delta),
        &format_transition(
            trajectory.origin_review,
            trajectory.current_review,
            trajectory.review_delta,
            trajectory.review_percent_change,
        ),
    );
    let trend = paint_ansi(color, trend_ansi_code(trajectory.trend), trajectory.trend);
    let pace = format_pace_for_deltas(
        trajectory.blocking_delta,
        trajectory.current_blocking,
        trajectory.review_delta,
        trajectory.current_review,
        trajectory.commits_elapsed,
        trajectory.days_elapsed,
    );
    let pace_suffix = if pace.is_empty() {
        String::new()
    } else {
        format!(" · {pace}")
    };
    format!(
        "{header}\n  {bullet} Blockers {blockers}\n  {bullet} Review   {review}\n  {bullet} Trend    {trend}{pace_suffix}"
    )
}

pub(crate) fn format_finding_log_line(trajectory: &BurnRateTrajectory) -> String {
    let short_commit: String = trajectory.origin_commit.chars().take(7).collect();
    let blockers = format_transition(
        trajectory.origin_blocking,
        trajectory.current_blocking,
        trajectory.blocking_delta,
        trajectory.blocking_percent_change,
    );
    let review = format_transition(
        trajectory.origin_review,
        trajectory.current_review,
        trajectory.review_delta,
        trajectory.review_percent_change,
    );
    let pace = format_pace_for_deltas(
        trajectory.blocking_delta,
        trajectory.current_blocking,
        trajectory.review_delta,
        trajectory.current_review,
        trajectory.commits_elapsed,
        trajectory.days_elapsed,
    );
    let pace_field = if pace.is_empty() {
        String::new()
    } else {
        format!(" | pace: {pace}")
    };
    format!(
        "Burn rate | origin: {} ({short_commit}) | commits: {} | days: {} | trend: {} | score: {} -> {} ({:+}) | blockers: {blockers} | review: {review} | ignored: {} -> {} ({:+}){pace_field}",
        trajectory.origin_label,
        trajectory.commits_elapsed,
        trajectory.days_elapsed,
        trajectory.trend,
        trajectory.origin_score,
        trajectory.current_score,
        trajectory.score_delta,
        trajectory.origin_ignored,
        trajectory.current_ignored,
        trajectory.ignored_delta,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(commit: &str, ts: u64, blocking: usize, review: usize) -> BurnRateSnapshot {
        BurnRateSnapshot {
            commit: commit.into(),
            commit_timestamp: ts,
            rule_pack: "rust-v1".into(),
            scope: String::new(),
            score: crate::doctor::health_score(50, blocking, review),
            scanned_files: 50,
            blocking,
            review,
            ignored: 0,
            is_adoption: false,
        }
    }

    #[test]
    fn percent_change_and_trend_label_handle_all_directions_and_zero_base() {
        assert_eq!(percent_change(0, 5), None);
        assert_eq!(percent_change(100, 0), None);
        assert_eq!(percent_change(241, 1), None);
        assert_eq!(percent_change(241, -1), None);
        assert_eq!(percent_change(700, -400), Some(-57));
        assert_eq!(percent_change(100, 25), Some(25));
        assert_eq!(percent_change(8, -1), Some(-13));

        assert_eq!(
            format_delta_with_percent(700, -400, "blockers"),
            "-400 blockers (-57%)"
        );
        assert_eq!(format_delta_with_percent(0, 2, "blockers"), "+2 blockers");

        assert_eq!(trend_label(-1, 5), "Improving");
        assert_eq!(trend_label(0, -1), "Improving");
        assert_eq!(trend_label(1, -5), "Growing debt");
        assert_eq!(trend_label(0, 1), "Growing debt");
        assert_eq!(trend_label(0, 0), "Holding steady");

        let mut adopted = snapshot("aaa", 100, 1, 0);
        assert_eq!(origin_label(&adopted), "baseline");
        adopted.is_adoption = true;
        assert_eq!(origin_label(&adopted), "adoption");
    }

    #[test]
    fn pace_formats_blockers_and_falls_back_to_review_when_blockers_are_steady() {
        assert_eq!(format_metric_pace(-10, 5, "blockers", 0, 7), "");
        assert_eq!(format_metric_pace(0, 5, "blockers", 4, 7), "");
        assert_eq!(
            format_metric_pace(-2, 1685, "review", 34, 5),
            "~0.1 review burned/commit (~2.8/week) · over 1000 commits to 0 review at this pace"
        );
        assert_eq!(
            format_metric_pace(-1, 1000, "review", 1, 0),
            "~1.0 review burned/commit · ~1000 commits to 0 review at this pace"
        );
        assert_eq!(
            format_pace_for_deltas(-400, 300, -40, 80, 10, 14),
            "~40.0 blockers burned/commit (~200.0/week) · ~8 commits to 0 blockers at this pace"
        );
        assert_eq!(
            format_pace_for_deltas(0, 0, -30, 20, 3, 7),
            "~10.0 review burned/commit (~30.0/week) · ~2 commits to 0 review at this pace"
        );
        assert_eq!(
            format_pace_for_deltas(0, 0, 6, 46, 2, 2),
            "~3.0 review added/commit"
        );
        assert_eq!(
            format_metric_pace(1, 5, "blockers", 100, 1000),
            "<0.1 blockers added/commit (<0.1/week)"
        );
        assert_eq!(format_pace_for_deltas(0, 0, 0, 0, 5, 10), "");
        assert_eq!(format_span(0, 0), "in uncommitted changes");
        assert_eq!(format_span(1, 0), "across 1 commit");
        assert_eq!(format_span(4, 14), "across 4 commits (14d)");
    }

    #[test]
    fn trajectory_formats_terminal_and_lossless_finding_log_lines() {
        let mut origin = snapshot("56e1659abcdef", 1_700_000_000, 700, 120);
        origin.score = 25;
        origin.ignored = 5;
        let mut current = snapshot("91d13cdabcdef", 1_701_209_600, 300, 80);
        current.score = 70;
        current.ignored = 2;
        let trajectory = trajectory_between("adoption", &origin, &current, 4, 14);
        assert_eq!(trajectory.score_delta, 45);
        assert_eq!(trajectory.ignored_delta, -3);
        assert_eq!(trajectory.blocking_delta, -400);
        assert_eq!(trajectory.blocking_percent_change, Some(-57));
        assert_eq!(trajectory.review_delta, -40);
        assert_eq!(trajectory.review_percent_change, Some(-33));
        assert_eq!(trajectory.trend, "Improving");

        let terminal = format_terminal_block(&trajectory, "Burn rate", false);
        assert_eq!(
            terminal,
            "Burn rate (since adoption 56e1659, across 4 commits (14d))\n  • Blockers 700 -> 300 (-400, -57%)\n  • Review   120 -> 80 (-40, -33%)\n  • Trend    Improving · ~100.0 blockers burned/commit (~200.0/week) · ~3 commits to 0 blockers at this pace"
        );
        let colored = format_terminal_block(&trajectory, "Burn rate", true);
        assert!(colored.contains("\x1b[1mBurn rate"), "{colored}");
        assert!(
            colored.contains("\x1b[32m700 -> 300 (-400, -57%)\x1b[0m"),
            "{colored}"
        );
        assert!(
            colored.contains("\x1b[32m120 -> 80 (-40, -33%)\x1b[0m"),
            "{colored}"
        );
        assert!(colored.contains("\x1b[32mImproving\x1b[0m"), "{colored}");
        let log_line = format_finding_log_line(&trajectory);
        assert!(
            log_line.starts_with("Burn rate | origin: adoption (56e1659) | commits: 4 | days: 14 | trend: Improving | score: 25 -> 70 (+45)"),
            "{log_line}"
        );
        assert!(
            log_line.contains("| blockers: 700 -> 300 (-400, -57%) | review: 120 -> 80 (-40, -33%) | ignored: 5 -> 2 (-3) | pace: ~100.0 blockers burned/commit"),
            "{log_line}"
        );

        let steady = trajectory_between("adoption", &origin, &origin, 0, 0);
        assert!(!format_terminal_block(&steady, "Burn rate", false).contains("burned/commit"));
        assert!(
            format_terminal_block(&steady, "Burn rate", true)
                .contains("\x1b[2m700 -> 700 (+0)\x1b[0m")
        );
        assert!(!format_finding_log_line(&steady).contains("| pace:"));
        let regressed = trajectory_between("adoption", &current, &origin, 2, 0);
        let regressed_color = format_terminal_block(&regressed, "Burn rate", true);
        assert!(
            regressed_color.contains("\x1b[31m300 -> 700 (+400, +133%)\x1b[0m"),
            "{regressed_color}"
        );
        assert!(
            regressed_color.contains("\x1b[31mGrowing debt\x1b[0m"),
            "{regressed_color}"
        );
    }

    fn make_test_report(
        blocking: usize,
        review: usize,
        ratchet: Option<crate::core::ratchet::RatchetSummary>,
    ) -> crate::report::Report {
        let policy_text = include_str!("../examples/quality-policy.json");
        let registry = crate::policy::registry_for_policy(policy_text).unwrap();
        let policy = crate::policy::parse(policy_text, &registry).unwrap();
        let mut report = crate::report::Report::new(
            &registry,
            &policy,
            "working_tree",
            &[],
            &crate::core::model::History::default(),
        );
        report.summary.blocking_findings = blocking;
        report.summary.review_signals = review;
        report.ratchet = ratchet;
        report
    }

    #[test]
    fn track_check_handles_working_tree_dirty_clean_and_ratchet_commits() {
        let dir =
            std::env::temp_dir().join(format!("smells-burnrate-track-{}", std::process::id()));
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
        fs::write(dir.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "c1"]);
        let sha1 = crate::doctor::git_rev_parse(&dir, "HEAD").unwrap();

        // First clean working-tree scan records sha1 and returns None (unchanged from self).
        let r1 = make_test_report(4, 2, None);
        assert_eq!(track_check(&dir, &r1, false), None);
        let entries = load_ledger(&ledger_path(&dir).unwrap());
        assert_eq!(
            (entries.len(), entries[0].rule_pack.as_str()),
            (1, "rust-v1")
        );

        // Dirty edit with fewer blockers returns trajectory without overwriting sha1.
        fs::write(dir.join("src/lib.rs"), "pub fn a() { let _ = 1; }\n").unwrap();
        let r_dirty = make_test_report(3, 2, None);
        let dirty_traj = track_check(&dir, &r_dirty, false).unwrap();
        assert_eq!(dirty_traj.blocking_delta, -1);
        assert_eq!(load_ledger(&ledger_path(&dir).unwrap())[0].blocking, 4);

        // Dirty edit changing only review signals also returns trajectory.
        let r_review = make_test_report(4, 1, None);
        assert_eq!(
            track_check(&dir, &r_review, false).unwrap().review_delta,
            -1
        );

        // Commit 2 cleanly: working-tree scan on new commit returns trajectory across 1 commit.
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "c2"]);
        let sha2 = crate::doctor::git_rev_parse(&dir, "HEAD").unwrap();
        let r2 = make_test_report(4, 2, None);
        let c2_traj = track_check(&dir, &r2, false).unwrap();
        assert_eq!(c2_traj.commits_elapsed, 1);
        assert_eq!(c2_traj.origin_commit, sha1);

        // Ratchet staged scan adds +1 commit for the staged commit and records missing reference_commit.
        let ratchet = crate::core::ratchet::RatchetSummary {
            reference_ref: "HEAD".into(),
            reference_commit: sha2.clone(),
            reference_blockers: 4,
            candidate_blockers: 2,
            regressed_blockers: 0,
            legacy_within_envelope: 2,
            reference_review: 2,
            reference_comparable_review: 2,
            legacy_review: 2,
            legacy_review_keys: std::collections::BTreeSet::new(),
            burndown_delta: -2,
            reference_suppressions: 0,
            candidate_suppressions: 0,
            new_suppressions: 0,
            suppression_guardrail_triggered: false,
            policy_changed: false,
            policy_weakened_rules: Vec::new(),
        };
        let r_staged = make_test_report(0, 2, Some(ratchet.clone()));
        let staged_traj = track_check(&dir, &r_staged, true).unwrap();
        assert_eq!(staged_traj.commits_elapsed, 2);
        assert_eq!(staged_traj.blocking_delta, -2);
        let wt_ratchet = track_check(&dir, &r_staged, false).unwrap();
        assert_eq!(wt_ratchet.commits_elapsed, 1);

        // Empty ledger with non-empty reference_commit seeds reference_commit.
        fs::remove_file(ledger_path(&dir).unwrap()).unwrap();
        let seeded = track_check(&dir, &r_staged, true).unwrap();
        assert_eq!(seeded.origin_commit, sha2);
        assert_eq!(seeded.commits_elapsed, 1);

        // Empty ledger with empty reference_commit returns None.
        fs::remove_file(ledger_path(&dir).unwrap()).unwrap();
        let empty_ref = make_test_report(
            0,
            2,
            Some(crate::core::ratchet::RatchetSummary {
                reference_commit: String::new(),
                ..ratchet
            }),
        );
        assert_eq!(track_check(&dir, &empty_ref, true), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ledger_upserts_orders_by_timestamp_and_persists_inside_git_dir() {
        let mut entries = Vec::new();
        upsert_snapshot(&mut entries, snapshot("bbb", 200, 50, 10), true);
        upsert_snapshot(&mut entries, snapshot("aaa", 100, 100, 20), true);
        assert_eq!(entries[0].commit, "aaa");
        assert_eq!(entries[1].commit, "bbb");

        // overwrite_existing = false preserves existing entry; true updates it.
        upsert_snapshot(&mut entries, snapshot("aaa", 100, 999, 999), false);
        assert_eq!(entries[0].blocking, 100);
        upsert_snapshot(&mut entries, snapshot("aaa", 100, 80, 15), true);
        assert_eq!(entries[0].blocking, 80);

        let dir =
            std::env::temp_dir().join(format!("smells-burnrate-ledger-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(ledger_path(&dir), None);
        assert!(load_ledger(&dir.join("missing.jsonl")).is_empty());

        let init = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&dir)
            .status()
            .unwrap();
        assert!(init.success());
        let recorded = record_snapshot(&dir, snapshot("ccc", 300, 10, 5), true).unwrap();
        assert_eq!(recorded.len(), 1);
        let path = ledger_path(&dir).unwrap();
        assert!(path.is_file());
        assert_eq!(load_ledger(&path), recorded);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ledger_isolates_rule_packs_and_reads_legacy_entries() {
        let mut entries = Vec::new();
        let rust = snapshot("aaa", 100, 50, 10);
        let mut ts = snapshot("aaa", 100, 10, 2);
        ts.rule_pack = "typescript-v1".into();
        upsert_snapshot(&mut entries, rust, true);
        upsert_snapshot(&mut entries, ts, true);
        assert_eq!(entries.len(), 2);
        assert_eq!(
            origin_for_pack(&entries, "rust-v1", "").unwrap().blocking,
            50
        );
        assert_eq!(
            origin_for_pack(&entries, "typescript-v1", "")
                .unwrap()
                .blocking,
            10
        );
        assert_eq!(origin_for_pack(&entries, "python-v1", ""), None);

        // Updating one pack on the same commit leaves the other pack untouched.
        let mut ts_updated = snapshot("aaa", 100, 8, 1);
        ts_updated.rule_pack = "typescript-v1".into();
        upsert_snapshot(&mut entries, ts_updated, true);
        assert_eq!(entries.len(), 2);
        assert_eq!(
            origin_for_pack(&entries, "rust-v1", "").unwrap().blocking,
            50
        );
        assert_eq!(
            origin_for_pack(&entries, "typescript-v1", "")
                .unwrap()
                .blocking,
            8
        );

        // Legacy ledger lines without `rule_pack` still deserialize and upgrade in place.
        let legacy: BurnRateSnapshot = serde_json::from_str(
            r#"{"commit":"legacy1","commit_timestamp":50,"score":90,"scanned_files":10,"blocking":3,"review":1,"ignored":0}"#,
        )
        .unwrap();
        assert!(legacy.rule_pack.is_empty());
        let mut legacy_entries = vec![legacy];
        assert_eq!(
            origin_for_pack(&legacy_entries, "rust-v1", "")
                .unwrap()
                .commit,
            "legacy1"
        );
        let upgraded = snapshot("legacy1", 50, 3, 1);
        upsert_snapshot(&mut legacy_entries, upgraded, true);
        assert_eq!(legacy_entries.len(), 1);
        assert_eq!(legacy_entries[0].rule_pack, "rust-v1");

        // An adoption snapshot takes precedence over an earlier pre-adoption baseline.
        let mut adopted_entries = vec![snapshot("pre_adopt", 50, 20, 5)];
        let mut adopt = snapshot("adopt_commit", 100, 18, 4);
        adopt.is_adoption = true;
        upsert_snapshot(&mut adopted_entries, adopt, true);
        assert_eq!(
            origin_for_pack(&adopted_entries, "rust-v1", "")
                .unwrap()
                .commit,
            "adopt_commit"
        );
    }

    #[test]
    fn ledger_isolates_subprojects_that_share_a_rule_pack() {
        let mut entries = Vec::new();
        let mut alpha = snapshot("aaa", 100, 40, 4);
        alpha.scope = "apps/alpha".into();
        let mut beta = snapshot("aaa", 100, 7, 1);
        beta.scope = "apps/beta".into();
        upsert_snapshot(&mut entries, alpha, true);
        upsert_snapshot(&mut entries, beta, true);
        assert_eq!(entries.len(), 2, "same commit and pack, different folders");
        let origin = |scope| origin_for_pack(&entries, "rust-v1", scope).map(|e| e.blocking);
        assert_eq!(origin("apps/alpha"), Some(40));
        assert_eq!(origin("apps/beta"), Some(7));
        assert_eq!(origin(""), None);

        // A legacy line (no pack, no scope) belongs to the root trajectory only.
        let legacy: BurnRateSnapshot = serde_json::from_str(
            r#"{"commit":"old","commit_timestamp":50,"score":90,"scanned_files":10,"blocking":3,"review":1,"ignored":0}"#,
        )
        .unwrap();
        entries.insert(0, legacy);
        assert_eq!(
            origin_for_pack(&entries, "rust-v1", "").map(|e| e.commit.as_str()),
            Some("old")
        );
        assert_eq!(
            origin_for_pack(&entries, "rust-v1", "apps/alpha").map(|e| e.blocking),
            Some(40)
        );

        // Root entries omit `scope`, so ledgers written before it stay byte-identical.
        let line = serde_json::to_string(&snapshot("ccc", 1, 0, 0)).unwrap();
        assert!(!line.contains("scope"), "{line}");
    }

    #[test]
    fn ledger_scope_is_the_folder_relative_to_the_work_tree() {
        let dir = std::env::temp_dir().join(format!("smells-ledger-scope-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("apps/alpha")).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&dir)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(ledger_scope(&dir), "");
        assert_eq!(ledger_scope(&dir.join("apps/alpha")), "apps/alpha");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn comparable_review_count_excludes_only_non_blocking_crap_reviews() {
        let mut report = make_test_report(1, 3, None);
        let policy_text = include_str!("../examples/quality-policy.json");
        let registry = crate::policy::registry_for_policy(policy_text).unwrap();
        let policy = crate::policy::parse(policy_text, &registry).unwrap();
        let loc = crate::report::Location {
            path: "src/lib.rs".into(),
            line: 1,
            column: 1,
        };
        for symbol in ["f_est", "f_block", "f_ignored"] {
            report.finding(
                &policy,
                "rust.function_crap",
                symbol,
                &loc,
                "crap",
                serde_json::json!(12),
                ">",
                serde_json::json!(10),
                true,
                serde_json::json!({}),
            );
        }
        report.finding(
            &policy,
            "rust.data_class",
            "S",
            &loc,
            "fields",
            serde_json::json!(3),
            ">=",
            serde_json::json!(2),
            true,
            serde_json::json!({}),
        );
        // Non-blocking CRAP indicator (excluded), blocking CRAP (not excluded), ignored CRAP
        // (not excluded), and non-CRAP review indicator (kept).
        report.evidence.findings[0].blocking = false;
        report.evidence.findings[0].status = "indicator".into();
        report.evidence.findings[1].blocking = true;
        report.evidence.findings[1].status = "violation".into();
        report.evidence.findings[2].blocking = false;
        report.evidence.findings[2].status = "ignored_match".into();
        report.evidence.findings[3].blocking = false;
        report.evidence.findings[3].status = "indicator".into();
        report.summary.review_signals = 2;
        assert_eq!(comparable_review_count(&report), 1);
    }
}
