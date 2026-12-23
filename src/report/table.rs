use super::{
    Finding, ImplementationResult, Location, Report, ReportError, SourceExcerpt,
    finding_in_source_files, path_in_source_files,
};
use crate::core::model::Implementation;
use std::io::{self, Write};

struct FindingLogEntry {
    detail: Vec<String>,
}

fn print_implementation_header(implementation: &ImplementationResult, language: &str) {
    let implementation_types = implementation.implementation_types.join(",");
    let runtime_types = implementation.runtime_types.join(",");
    let runtime_manifests = implementation.runtime_manifests.join(",");
    println!(
        "Implementation: {} | root: {} | ownership: {} | types: {} | runtimes: {} | manifests: {} | {} {} files",
        implementation.implementation_id,
        implementation
            .implementation_root
            .as_deref()
            .unwrap_or("unowned"),
        implementation.ownership,
        if implementation_types.is_empty() {
            "-"
        } else {
            &implementation_types
        },
        if runtime_types.is_empty() {
            "-"
        } else {
            &runtime_types
        },
        if runtime_manifests.is_empty() {
            "-"
        } else {
            &runtime_manifests
        },
        implementation.scanned_files,
        language,
    );
}

fn print_smell_results(implementation: &ImplementationResult) {
    println!(
        "Smell pattern | Pattern ID | Result | Matches | Blocking | Ignored | Review | Coverage"
    );
    for result in &implementation.smell_results {
        println!(
            "{} | {} | {} | {} | {} | {} | {} | {}",
            result.smell,
            result.smell_id,
            result.state,
            result.matched_findings,
            result.blocking_findings,
            result.ignored_findings,
            result.review_signals,
            result.coverage_status,
        );
    }
}

fn matched_finding_in_scope(matched: bool, in_scope: bool) -> bool {
    matched && in_scope
}

fn has_omitted_related_excerpts(count: usize) -> bool {
    count > 0
}

fn guidance_reference_matches(candidate: &str, expected: &str) -> bool {
    candidate == expected
}

fn source_line_marker(line: usize, focus_line: usize) -> &'static str {
    if line == focus_line { ">" } else { " " }
}

fn print_matched_findings(
    report: &Report,
    implementation: &ImplementationResult,
    scope: &Implementation,
) {
    println!("Matched evidence for {}:", implementation.implementation_id);
    println!(
        "Finding | Smell | Repository symbols | Metric | Value | Matches when | Threshold | Status | Repository evidence locations"
    );
    let matched_findings: Vec<_> = report
        .findings
        .iter()
        .enumerate()
        .filter(|(_, finding)| {
            matched_finding_in_scope(
                finding.evaluation.matched,
                finding_in_source_files(finding, &scope.source_files),
            )
        })
        .collect();
    for (index, finding) in &matched_findings {
        print_finding(*index, finding, scope);
    }
    if !matched_findings.is_empty() {
        println!(
            "Actionable findings for {}:",
            implementation.implementation_id
        );
    }
    for (index, finding) in &matched_findings {
        print_actionable_finding(report, *index, finding);
    }
}

fn print_finding(index: usize, finding: &Finding, scope: &Implementation) {
    let mut symbols = vec![];
    let mut locations = vec![];
    push_table_evidence(
        &finding.symbol,
        &finding.location,
        scope,
        &mut symbols,
        &mut locations,
    );
    for (symbol, location) in finding
        .related_symbols
        .iter()
        .zip(&finding.related_locations)
    {
        push_table_evidence(symbol, location, scope, &mut symbols, &mut locations);
    }
    println!(
        "{} | {} | {} | {} | {} | {} | {} | {} | {}",
        index,
        finding.smell,
        symbols.join(","),
        finding.evaluation.metric,
        finding.evaluation.observed,
        finding.evaluation.match_condition,
        finding.evaluation.threshold,
        finding.status,
        locations.join(",")
    );
}

fn push_table_evidence<'a>(
    symbol: &'a str,
    location: &Location,
    scope: &Implementation,
    symbols: &mut Vec<&'a str>,
    locations: &mut Vec<String>,
) {
    if path_in_source_files(&location.path, Some(&scope.source_files)) {
        symbols.push(symbol);
        locations.push(format!(
            "{}:{}:{}",
            location.path, location.line, location.column
        ));
    }
}

fn print_actionable_finding(report: &Report, index: usize, finding: &Finding) {
    println!(
        "Actionable finding {index} | {} | {} | pattern_type={} | certainty={} | status={}",
        finding.smell, finding.rule_id, finding.pattern_type, finding.certainty, finding.status
    );
    println!("  Issue: {}", finding.diagnostic.headline);
    println!(
        "  Primary location: {}:{}:{} | symbol: {}",
        finding.location.path, finding.location.line, finding.location.column, finding.symbol
    );
    println!(
        "  Observed versus threshold: {} = {}; matches when {} {}",
        finding.evaluation.metric,
        super::human_value(&finding.evaluation.observed),
        finding.evaluation.match_condition,
        super::human_value(&finding.evaluation.threshold)
    );
    println!("  Evidence: {}", finding.diagnostic.explanation);
    println!("  Signal: {}", finding.diagnostic.signal);
    print_source_excerpt("Source excerpt", finding.source_excerpt.as_ref());
    for (related_index, excerpt) in finding.related_source_excerpts.iter().enumerate() {
        print_source_excerpt(
            &format!("Related source excerpt {}", related_index + 1),
            Some(excerpt),
        );
    }
    if has_omitted_related_excerpts(finding.omitted_related_excerpts) {
        println!(
            "  Related source excerpts omitted: {} (all locations remain in the evidence row and JSON report)",
            finding.omitted_related_excerpts
        );
    }
    println!("  Why it matters: {}", finding.diagnostic.why_it_matters);
    println!("  Remediation: {}", finding.diagnostic.remediation);
    println!("  Contract: {}", finding.diagnostic.contract);
    println!("  Reference URL: {}", finding.diagnostic.reference_url);
    println!("  Review guidance: {}", finding.diagnostic.review);
    let guidance = report
        .guidance_catalog
        .iter()
        .find(|guidance| guidance_reference_matches(&guidance.guidance_ref, &finding.guidance_ref))
        .expect("finding guidance reference must resolve");
    println!("  When to ignore [{}]:", guidance.guidance_ref);
    println!(
        "    provenance={} | source={} | checked={}",
        guidance.provenance, guidance.source_url, guidance.checked_on
    );
    for (index, item) in guidance.items.iter().enumerate() {
        println!("    {}. {item}", index + 1);
    }
    println!(
        "  Suppression form: smells: ignore[{}] -- <non-empty reason>",
        finding.rule_id
    );
}

fn print_source_excerpt(label: &str, excerpt: Option<&SourceExcerpt>) {
    let Some(excerpt) = excerpt else {
        println!("  {label}: unavailable");
        return;
    };
    println!(
        "  {label}: {}:{}:{}",
        excerpt.path, excerpt.focus_line, excerpt.focus_column
    );
    for line in &excerpt.lines {
        let marker = source_line_marker(line.line, excerpt.focus_line);
        println!("    {marker} {:>6} | {}", line.line, line.text);
    }
}

fn error_location(location: Option<&Location>) -> String {
    location.map_or_else(
        || "-".into(),
        |location| format!("{}:{}:{}", location.path, location.line, location.column),
    )
}

fn error_log_entry(index: usize, error: &ReportError) -> FindingLogEntry {
    let id = format!("E{:06}", index + 1);
    let rule = error.rule_id.as_deref().unwrap_or("scanner");
    FindingLogEntry {
        detail: vec![
            format!("Error {id}"),
            "Status: scanner_error (unsuppressible)".into(),
            format!("Rule: {rule}"),
            format!("Primary location: {}", error_location(error.location.as_ref())),
            format!("Error: {}", error.message),
            "Action: inspect this complete error and its source context; a scanner error cannot be suppressed.".into(),
            String::new(),
        ],
    }
}

fn finding_log_entry(report: &Report, finding: &Finding, status: &'static str) -> FindingLogEntry {
    let guidance = report
        .guidance_catalog
        .iter()
        .find(|guidance| guidance.guidance_ref == finding.guidance_ref)
        .expect("finding guidance reference must resolve");
    let mut detail = vec![
        format!("Finding {}", finding.finding_id),
        format!("Status: {status}"),
        format!("Rule: {} v{}", finding.rule_id, finding.rule_version),
        format!("Policy mode: {:?}", finding.policy_mode).to_lowercase(),
        format!(
            "Primary location: {}:{}:{} | symbol: {}",
            finding.location.path, finding.location.line, finding.location.column, finding.symbol
        ),
    ];
    if let Some(role) = &finding.role_context {
        detail.push(format!(
            "Role adjustment: {}/{} | framework: {} | Implementation: {} | source: {} | confidence: {} | disposition: {}",
            role.source_role,
            role.declaration_role,
            role.framework,
            role.implementation_id,
            role.source,
            role.confidence,
            role.disposition
        ));
        detail.push(format!("Role evidence: {}", role.evidence.join(", ")));
    }
    for (index, (symbol, location)) in finding
        .related_symbols
        .iter()
        .zip(&finding.related_locations)
        .enumerate()
    {
        detail.push(format!(
            "Related location {}: {}:{}:{} | symbol: {}",
            index + 1,
            location.path,
            location.line,
            location.column,
            symbol
        ));
    }
    detail.extend([
        format!(
            "Policy evaluation: {} = {}; matches when {} {}",
            finding.evaluation.metric,
            super::human_value(&finding.evaluation.observed),
            finding.evaluation.match_condition,
            super::human_value(&finding.evaluation.threshold)
        ),
        format!("Why it matched: {}", finding.diagnostic.explanation),
        format!("Evidence: {}", finding.evidence),
        format!("Signal: {}", finding.diagnostic.signal),
        format!("Why it matters: {}", finding.diagnostic.why_it_matters),
        format!("Remediation: {}", finding.diagnostic.remediation),
        format!("Contract: {}", finding.diagnostic.contract),
        format!("Reference URL: {}", finding.diagnostic.reference_url),
        format!(
            "Review guidance: {}",
            super::guidance::review_steps(&finding.diagnostic.review)
        ),
        format!("When to ignore [{}]", guidance.guidance_ref),
        format!("Provenance: {}", guidance.provenance),
        format!("Guidance source: {}", guidance.source_url),
        format!("Guidance checked: {}", guidance.checked_on),
    ]);
    for (index, item) in guidance.items.iter().enumerate() {
        detail.push(format!("  {}. {item}", index + 1));
    }
    detail.push(format!(
        "Suppression form: smells: ignore[{}] -- <non-empty reason>",
        finding.rule_id
    ));
    if let Some(suppression) = &finding.suppression {
        detail.push(format!(
            "Accepted suppression: {}:{}:{} | reason: {}",
            suppression.directive_location.path,
            suppression.directive_location.line,
            suppression.directive_location.column,
            suppression.reason
        ));
    }
    detail.push("Agent requirement: inspect the complete finding, reference, source, callers, and tests before proposing remediation or adding a suppression; never suppress merely to pass the hook.".into());
    if let Some(excerpt) = &finding.source_excerpt {
        detail.push(format!(
            "Source excerpt: {}:{}:{}",
            excerpt.path, excerpt.focus_line, excerpt.focus_column
        ));
        for line in &excerpt.lines {
            let marker = source_line_marker(line.line, excerpt.focus_line);
            detail.push(format!("  {marker} {:>6} | {}", line.line, line.text));
        }
    } else {
        detail.push("Source excerpt: unavailable".into());
    }
    detail.push(String::new());
    FindingLogEntry { detail }
}

#[derive(Clone, Copy)]
enum FindingLogTarget<'a> {
    Error(usize, &'a ReportError),
    Finding(&'a Finding, &'static str),
}

fn finding_log_targets(report: &Report) -> Vec<FindingLogTarget<'_>> {
    let mut targets: Vec<_> = report
        .errors
        .iter()
        .enumerate()
        .map(|(index, error)| FindingLogTarget::Error(index, error))
        .collect();
    for status in ["blocking", "ignored", "review"] {
        targets.extend(
            report
                .findings
                .iter()
                .filter(|finding| match status {
                    "blocking" => finding.blocking,
                    "ignored" => finding.status == "ignored_match",
                    "review" => {
                        matches!(finding.status.as_str(), "indicator" | "reported_by_role")
                            && !report
                                .ratchet
                                .as_ref()
                                .is_some_and(|ratchet| ratchet.is_legacy_review(finding))
                    }
                    _ => false,
                })
                .map(|finding| FindingLogTarget::Finding(finding, status)),
        );
    }
    targets
}

fn log_entry(report: &Report, target: FindingLogTarget<'_>) -> FindingLogEntry {
    match target {
        FindingLogTarget::Error(index, error) => error_log_entry(index, error),
        FindingLogTarget::Finding(finding, status) => finding_log_entry(report, finding, status),
    }
}

pub(super) fn ratchet_summary_note(
    ratchet: Option<&crate::core::ratchet::RatchetSummary>,
) -> String {
    let Some(ratchet) = ratchet else {
        return String::new();
    };
    let weakened = if ratchet.policy_weakened_rules.is_empty() {
        String::new()
    } else {
        format!(
            " | weakened_rules: {}",
            ratchet.policy_weakened_rules.join(",")
        )
    };
    format!(
        " | base: {} | legacy: {} | legacy_review: {} | delta: {:+} | new_ignores: {}{}",
        ratchet.reference_ref,
        ratchet.legacy_within_envelope,
        ratchet.legacy_review,
        ratchet.burndown_delta,
        ratchet.new_suppressions,
        weakened
    )
}

/// The first `limit` errors and blocking findings formatted for a short terminal
/// summary, keeping the Issue Index prefix while adding the human smell name,
/// symbol, and observed vs. threshold so a developer sees what failed at a glance.
pub(super) fn top_issues(report: &Report, limit: usize) -> Vec<String> {
    finding_log_targets(report)
        .into_iter()
        .filter(|target| {
            matches!(
                target,
                FindingLogTarget::Error(..) | FindingLogTarget::Finding(_, "blocking")
            )
        })
        .take(limit)
        .map(summary_issue_line)
        .collect()
}

fn short_symbol(symbol: &str) -> &str {
    symbol.rsplit("::").next().unwrap_or(symbol)
}

fn summary_issue_line(target: FindingLogTarget<'_>) -> String {
    let base = index_line(target);
    match target {
        FindingLogTarget::Error(_, error) => format!("{base} — {}", error.message),
        FindingLogTarget::Finding(finding, _) => {
            let symbol = short_symbol(&finding.symbol);
            let observed = super::human_value(&finding.evaluation.observed);
            let threshold = super::human_value(&finding.evaluation.threshold);
            let metric = finding.evaluation.metric.replace('_', " ");
            format!(
                "{base} — {} (`{symbol}`: {metric} {observed}, matches {} {threshold})",
                finding.smell, finding.evaluation.match_condition
            )
        }
    }
}

/// One Issue Index line, without the detail pointer the Finding Log appends.
fn index_line(target: FindingLogTarget<'_>) -> String {
    match target {
        FindingLogTarget::Error(index, error) => format!(
            "E{:06} | scanner_error | {} | {}",
            index + 1,
            error.rule_id.as_deref().unwrap_or("scanner"),
            error_location(error.location.as_ref()),
        ),
        FindingLogTarget::Finding(finding, status) => format!(
            "{} | {} | {} | {}:{}:{}",
            finding.finding_id,
            status,
            finding.rule_id,
            finding.location.path,
            finding.location.line,
            finding.location.column,
        ),
    }
}

fn finding_log_header(report: &Report) -> Vec<String> {
    let mut lines = vec![
        "Smells Finding Log".to_owned(),
        format!(
            "Scan summary | verdict: {} | findings: {} | blocking: {} | ignored: {} | review: {} | errors: {}{}",
            report.summary.verdict,
            report.summary.matched_findings,
            report.summary.blocking_findings,
            report.summary.ignored_findings,
            report.summary.review_signals,
            report.summary.error_count,
            ratchet_summary_note(report.ratchet.as_ref())
        ),
    ];
    if let Some(burn_rate) = &report.burn_rate {
        lines.push(crate::burn_rate::format_finding_log_line(burn_rate));
    }
    if let Some(ratchet) = &report.ratchet {
        lines.push(format!(
            "Omitted {} legacy blocking and {} legacy review finding(s) already present at {}; run `smells check` without --base or --staged for the complete log.",
            ratchet.legacy_within_envelope, ratchet.legacy_review, ratchet.reference_ref
        ));
    }
    lines.extend([
        "Read the Issue Index first, then jump to each exact detail line.".to_owned(),
        super::guidance::FINDING_LOG_RESEARCH_GATE.to_owned(),
        String::new(),
        "Issue Index".to_owned(),
    ]);
    lines
}

fn write_finding_log_index(
    report: &Report,
    targets: &[FindingLogTarget<'_>],
    header_lines: usize,
    output: &mut impl Write,
) -> io::Result<()> {
    // Detail entries start after the header, one index line per target, and a blank line.
    let mut detail_line = header_lines + targets.len() + 2;
    for target in targets {
        let detail_line_count = log_entry(report, *target).detail.len();
        writeln!(
            output,
            "{} | detail line {detail_line}",
            index_line(*target)
        )?;
        detail_line += detail_line_count;
    }
    writeln!(output)?;
    Ok(())
}

fn write_finding_log_details(
    report: &Report,
    targets: Vec<FindingLogTarget<'_>>,
    output: &mut impl Write,
) -> io::Result<()> {
    for target in targets {
        let entry = log_entry(report, target);
        for line in entry.detail {
            writeln!(output, "{line}")?;
        }
    }
    Ok(())
}

pub(super) fn write_finding_log(report: &Report, mut output: impl Write) -> io::Result<()> {
    let targets = finding_log_targets(report);
    let header = finding_log_header(report);
    for line in &header {
        writeln!(output, "{line}")?;
    }
    write_finding_log_index(report, &targets, header.len(), &mut output)?;
    write_finding_log_details(report, targets, &mut output)
}

impl Report {
    pub(crate) fn print_table(&self) {
        println!(
            "Scope: {} | source: {} | {} {} files",
            self.metadata.scope,
            self.metadata.source_mode,
            self.scanned_files.len(),
            self.metadata.language,
        );
        println!(
            "Scan summary | verdict: {} | implementations: {} | matched patterns: {}/{} | blocking patterns: {} | review patterns: {} | matched findings: {} | blocking findings: {} | ignored findings: {} | review signals: {} | errors: {}{}",
            self.summary.verdict,
            self.summary.implementations,
            self.summary.matched_smell_patterns,
            self.summary.total_smell_patterns,
            self.summary.blocking_smell_patterns,
            self.summary.review_smell_patterns,
            self.summary.matched_findings,
            self.summary.blocking_findings,
            self.summary.ignored_findings,
            self.summary.review_signals,
            self.summary.error_count,
            ratchet_summary_note(self.ratchet.as_ref()),
        );
        for (implementation, scope) in self
            .implementation_results
            .iter()
            .zip(&self.implementation_scopes)
        {
            print_implementation_header(implementation, &self.metadata.language);
            print_smell_results(implementation);
            print_matched_findings(self, implementation, scope);
        }
        for error in &self.errors {
            eprintln!("ERROR: {}", error.message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        guidance_reference_matches, has_omitted_related_excerpts, matched_finding_in_scope,
        ratchet_summary_note, source_line_marker,
    };
    use crate::core::ratchet::RatchetSummary;

    #[test]
    fn ratchet_summary_note_formats_clean_burndown_and_weakened_rules() {
        assert_eq!(ratchet_summary_note(None), "");
        let mut summary = RatchetSummary {
            reference_ref: "origin/main".into(),
            reference_commit: "abc123".into(),
            reference_blockers: 5,
            candidate_blockers: 3,
            regressed_blockers: 0,
            legacy_within_envelope: 3,
            reference_review: 4,
            reference_comparable_review: 4,
            legacy_review: 4,
            legacy_review_keys: std::collections::BTreeSet::new(),
            burndown_delta: -2,
            reference_suppressions: 1,
            candidate_suppressions: 1,
            new_suppressions: 0,
            suppression_guardrail_triggered: false,
            policy_changed: false,
            policy_weakened_rules: Vec::new(),
        };
        assert_eq!(
            ratchet_summary_note(Some(&summary)),
            " | base: origin/main | legacy: 3 | legacy_review: 4 | delta: -2 | new_ignores: 0"
        );
        summary.policy_weakened_rules =
            vec!["rust.function_lines".into(), "rust.unused_code".into()];
        assert_eq!(
            ratchet_summary_note(Some(&summary)),
            " | base: origin/main | legacy: 3 | legacy_review: 4 | delta: -2 | new_ignores: 0 | weakened_rules: rust.function_lines,rust.unused_code"
        );
    }

    #[test]
    fn table_includes_only_matched_findings_owned_by_the_current_scope() {
        assert!(matched_finding_in_scope(true, true));
        assert!(!matched_finding_in_scope(true, false));
        assert!(!matched_finding_in_scope(false, true));
        assert!(!matched_finding_in_scope(false, false));
    }

    #[test]
    fn actionable_output_uses_exact_boundaries_and_identity() {
        assert!(!has_omitted_related_excerpts(0));
        assert!(has_omitted_related_excerpts(1));
        assert!(guidance_reference_matches("guidance-a", "guidance-a"));
        assert!(!guidance_reference_matches("guidance-a", "guidance-b"));
        assert_eq!(source_line_marker(7, 7), ">");
        assert_eq!(source_line_marker(6, 7), " ");
        assert_eq!(source_line_marker(8, 7), " ");
        assert_eq!(super::short_symbol("crate::orders::charge"), "charge");
        assert_eq!(super::short_symbol("plain_fn"), "plain_fn");
    }

    #[test]
    fn summary_issue_line_adds_human_context_for_errors_and_findings() {
        let error = super::ReportError {
            message: "unexpected token".into(),
            location: Some(super::Location {
                path: "src/lib.rs".into(),
                line: 4,
                column: 2,
            }),
            rule_id: None,
        };
        assert_eq!(
            super::summary_issue_line(super::FindingLogTarget::Error(0, &error)),
            "E000001 | scanner_error | scanner | src/lib.rs:4:2 — unexpected token"
        );
    }
}
