use crate::core::model::RoleContext;
use crate::policy::Mode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub(crate) struct Location {
    pub path: String,
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Serialize)]
pub(crate) struct Finding {
    #[serde(flatten)]
    pub identity: FindingIdentity,
    pub symbol: String,
    pub location: Location,
    pub related_symbols: Vec<String>,
    pub related_locations: Vec<Location>,
    #[serde(skip_serializing)]
    pub source_excerpt: Option<SourceExcerpt>,
    #[serde(skip_serializing)]
    pub related_source_excerpts: Vec<SourceExcerpt>,
    #[serde(skip_serializing)]
    pub omitted_related_excerpts: usize,
    pub evaluation: Evaluation,
    pub diagnostic: Diagnostic,
    pub status: String,
    pub blocking: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role_context: Option<RoleContext>,
    pub suppression: Option<Suppression>,
    #[serde(skip_serializing)]
    pub evidence: Value,
}

#[derive(Debug, Serialize)]
pub(crate) struct FindingIdentity {
    pub finding_id: String,
    pub measurement_index: usize,
    pub rule_id: String,
    pub rule_version: u32,
    pub guidance_ref: String,
    pub smell_id: String,
    pub smell: String,
    pub category: String,
    pub pattern_type: String,
    pub certainty: String,
    pub policy_mode: Mode,
}

impl std::ops::Deref for Finding {
    type Target = FindingIdentity;

    fn deref(&self) -> &Self::Target {
        &self.identity
    }
}

impl std::ops::DerefMut for Finding {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.identity
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Suppression {
    pub suppression_id: String,
    pub rule_id: String,
    pub reason: String,
    pub directive_location: Location,
    pub target_location: Location,
    pub target_end_line: usize,
    pub state: String,
}

#[derive(Debug)]
pub(crate) struct Measurement {
    pub rule_id: String,
    pub symbol: String,
    pub location: Location,
    pub related_symbols: Vec<String>,
    pub related_locations: Vec<Location>,
    pub observed: Value,
    pub matched: bool,
    pub role_context: Option<RoleContext>,
    pub evidence: Box<RawValue>,
}

#[derive(Serialize)]
struct CompactEvaluation<'a> {
    observed: &'a Value,
    matched: bool,
}

#[derive(Serialize)]
struct SerializableMeasurement<'a> {
    rule_id: &'a str,
    symbol: &'a str,
    location: &'a Location,
    related_symbols: &'a [String],
    related_locations: &'a [Location],
    evaluation: CompactEvaluation<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    role_context: Option<&'a RoleContext>,
    evidence: &'a RawValue,
}

impl Serialize for Measurement {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        SerializableMeasurement {
            rule_id: &self.rule_id,
            symbol: &self.symbol,
            location: &self.location,
            related_symbols: &self.related_symbols,
            related_locations: &self.related_locations,
            evaluation: CompactEvaluation {
                observed: &self.observed,
                matched: self.matched,
            },
            role_context: self.role_context.as_ref(),
            evidence: &self.evidence,
        }
        .serialize(serializer)
    }
}

pub(crate) struct FindingRelations {
    pub evidence: Value,
    pub symbols: Vec<String>,
    pub locations: Vec<Location>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct SourceExcerpt {
    pub path: String,
    pub focus_line: usize,
    pub focus_column: usize,
    pub lines: Vec<SourceLine>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct SourceLine {
    pub line: usize,
    pub display_start_column: usize,
    pub text: String,
    pub truncated_before: bool,
    pub truncated_after: bool,
}

pub(super) fn source_excerpt(
    files: &BTreeMap<String, String>,
    location: &Location,
) -> Option<SourceExcerpt> {
    const CONTEXT: usize = 1;
    const MAX_CHARACTERS: usize = 320;
    const FOCUS_LEAD: usize = 80;
    let source = files.get(&location.path)?;
    let source_lines: Vec<_> = source.split('\n').collect();
    if location.line == 0 || location.line > source_lines.len() {
        return None;
    }
    let start_line = location.line.saturating_sub(CONTEXT).max(1);
    let end_line = (location.line + CONTEXT).min(source_lines.len());
    let lines = (start_line..=end_line)
        .map(|line_number| {
            let raw = source_lines[line_number - 1];
            let length = raw.chars().count();
            let focus = if line_number == location.line {
                location.column.saturating_sub(1).min(length)
            } else {
                0
            };
            let display_start = if length <= MAX_CHARACTERS {
                0
            } else {
                focus
                    .saturating_sub(FOCUS_LEAD)
                    .min(length - MAX_CHARACTERS)
            };
            let text: String = raw
                .chars()
                .skip(display_start)
                .take(MAX_CHARACTERS)
                .collect();
            SourceLine {
                line: line_number,
                display_start_column: display_start + 1,
                text,
                truncated_before: display_start > 0,
                truncated_after: display_start + MAX_CHARACTERS < length,
            }
        })
        .collect();
    Some(SourceExcerpt {
        path: location.path.clone(),
        focus_line: location.line,
        focus_column: location.column,
        lines,
    })
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct ReportSummary {
    pub verdict: String,
    pub implementations: usize,
    pub unowned_files: usize,
    pub total_smell_patterns: usize,
    pub matched_smell_patterns: usize,
    pub blocking_smell_patterns: usize,
    pub review_smell_patterns: usize,
    pub error_smell_patterns: usize,
    /// Smells the language pack cannot express, such as inheritance smells in Rust.
    pub not_applicable_smell_patterns: usize,
    pub matched_smell_ids: Vec<String>,
    pub total_measurements: usize,
    pub total_findings: usize,
    pub matched_findings: usize,
    pub blocking_findings: usize,
    pub ignored_findings: usize,
    pub review_signals: usize,
    pub within_pattern_limits: usize,
    pub matched_rule_ids: Vec<String>,
    pub error_count: usize,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct SmellResult {
    pub smell_id: String,
    pub smell: String,
    pub category: String,
    pub reference_url: String,
    pub reference_check: ReferenceCheck,
    pub applicability: String,
    pub state: SmellState,
    pub interpretation: &'static str,
    pub coverage_status: CoverageStatus,
    pub evaluated_measurements: usize,
    pub matched_findings: usize,
    pub blocking_findings: usize,
    pub ignored_findings: usize,
    pub review_signals: usize,
    pub within_pattern_limits: usize,
    pub affected_files: usize,
    pub affected_symbols: usize,
    pub measured_rule_ids: Vec<String>,
    pub matched_rule_ids: Vec<String>,
    #[serde(flatten)]
    pub rule_status: RuleStatusIds,
    pub matched_finding_indices: Vec<usize>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct RuleStatusIds {
    pub pending_rule_ids: Vec<String>,
    pub disabled_rule_ids: Vec<String>,
    pub excluded_rule_ids: Vec<String>,
    pub incomplete_rule_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SmellState {
    BlockingMatch,
    IgnoredMatch,
    ReviewMatch,
    CheckedNoMatchInMeasuredScope,
    Pending,
    Excluded,
    Disabled,
    NotApplicable,
    Error,
}

impl SmellState {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::BlockingMatch => "blocking_match",
            Self::IgnoredMatch => "ignored_match",
            Self::ReviewMatch => "review_match",
            Self::CheckedNoMatchInMeasuredScope => "checked_no_match_in_measured_scope",
            Self::Pending => "pending",
            Self::Excluded => "excluded",
            Self::Disabled => "disabled",
            Self::NotApplicable => "not_applicable",
            Self::Error => "error",
        }
    }

    pub(super) fn interpretation(self) -> &'static str {
        match self {
            Self::NotApplicable => {
                "This canonical smell does not apply to the selected language model."
            }
            Self::Error => "Measurement is incomplete; do not infer that this smell is absent.",
            Self::BlockingMatch => {
                "One or more required deterministic rules matched this smell pattern."
            }
            Self::IgnoredMatch => {
                "One or more deterministic matches were explicitly accepted by audited source-local suppressions."
            }
            Self::ReviewMatch => {
                "One or more report-only deterministic rules matched; semantic review is required before deciding whether to refactor."
            }
            Self::CheckedNoMatchInMeasuredScope => {
                "No enabled implemented rule matched in its defined source scope; this is not proof that the semantic smell is absent."
            }
            Self::Pending => {
                "No detector for this smell ran because its registered rules are not implemented yet."
            }
            Self::Excluded => {
                "All registered detectors for this smell were excluded by the resolved policy groups."
            }
            Self::Disabled => "All registered detectors for this smell are disabled by policy.",
        }
    }
}

impl std::fmt::Display for SmellState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CoverageStatus {
    MeasuredWithPendingRules,
    MeasuredDefinedScope,
    Pending,
    Excluded,
    Disabled,
    NotApplicable,
    Incomplete,
}

impl CoverageStatus {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::MeasuredWithPendingRules => "measured_with_pending_rules",
            Self::MeasuredDefinedScope => "measured_defined_scope",
            Self::Pending => "pending",
            Self::Excluded => "excluded",
            Self::Disabled => "disabled",
            Self::NotApplicable => "not_applicable",
            Self::Incomplete => "incomplete",
        }
    }
}

impl std::fmt::Display for CoverageStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

pub(super) struct SmellStatus {
    pub(super) state: SmellState,
    pub(super) coverage: CoverageStatus,
}

fn measured_coverage(measured: bool, pending: bool, excluded: bool) -> CoverageStatus {
    if measured && pending {
        CoverageStatus::MeasuredWithPendingRules
    } else if measured {
        CoverageStatus::MeasuredDefinedScope
    } else if pending {
        CoverageStatus::Pending
    } else if excluded {
        CoverageStatus::Excluded
    } else {
        CoverageStatus::Disabled
    }
}

fn measured_state(
    blocking_findings: usize,
    ignored_findings: usize,
    review_signals: usize,
    measured: bool,
    pending: bool,
    excluded: bool,
) -> SmellState {
    if blocking_findings > 0 {
        SmellState::BlockingMatch
    } else if review_signals > 0 {
        SmellState::ReviewMatch
    } else if ignored_findings > 0 {
        SmellState::IgnoredMatch
    } else if measured {
        SmellState::CheckedNoMatchInMeasuredScope
    } else if pending {
        SmellState::Pending
    } else if excluded {
        SmellState::Excluded
    } else {
        SmellState::Disabled
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent fact about one smell's coverage"
)]
pub(super) struct SmellStateInputs {
    pub(super) applicable: bool,
    pub(super) incomplete: bool,
    pub(super) blocking_findings: usize,
    pub(super) ignored_findings: usize,
    pub(super) review_signals: usize,
    pub(super) measured: bool,
    pub(super) pending: bool,
    pub(super) excluded: bool,
}

pub(super) fn smell_state(inputs: &SmellStateInputs) -> SmellStatus {
    if !inputs.applicable {
        return SmellStatus {
            state: SmellState::NotApplicable,
            coverage: CoverageStatus::NotApplicable,
        };
    }
    if inputs.incomplete {
        return SmellStatus {
            state: SmellState::Error,
            coverage: CoverageStatus::Incomplete,
        };
    }
    SmellStatus {
        state: measured_state(
            inputs.blocking_findings,
            inputs.ignored_findings,
            inputs.review_signals,
            inputs.measured,
            inputs.pending,
            inputs.excluded,
        ),
        coverage: measured_coverage(inputs.measured, inputs.pending, inputs.excluded),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn location(path: &str, line: usize, column: usize) -> Location {
        Location {
            path: path.into(),
            line,
            column,
        }
    }

    #[test]
    fn source_excerpt_rejects_unknown_and_out_of_range_locations() {
        let files = BTreeMap::from([("sample.rs".into(), "first\nsecond".into())]);
        assert!(source_excerpt(&files, &location("missing.rs", 1, 1)).is_none());
        assert!(source_excerpt(&files, &location("sample.rs", 0, 1)).is_none());
        assert!(source_excerpt(&files, &location("sample.rs", 3, 1)).is_none());
        assert!(source_excerpt(&files, &location("sample.rs", 2, 1)).is_some());
    }

    #[test]
    fn source_excerpt_uses_one_context_line_and_one_based_display_columns() {
        let files = BTreeMap::from([("sample.rs".into(), "zero\none\ntwo\nthree\nfour".into())]);
        let excerpt = source_excerpt(&files, &location("sample.rs", 3, 2)).unwrap();
        assert_eq!(excerpt.path, "sample.rs");
        assert_eq!(excerpt.focus_line, 3);
        assert_eq!(excerpt.focus_column, 2);
        assert_eq!(
            excerpt
                .lines
                .iter()
                .map(|line| (line.line, line.display_start_column, line.text.as_str()))
                .collect::<Vec<_>>(),
            [(2, 1, "one"), (3, 1, "two"), (4, 1, "three")]
        );
        assert!(
            excerpt
                .lines
                .iter()
                .all(|line| !line.truncated_before && !line.truncated_after)
        );
    }

    #[test]
    fn source_excerpt_truncation_keeps_the_focus_visible_at_start_middle_and_end() {
        let long = "é".repeat(500);
        let files = BTreeMap::from([("long.py".into(), long)]);
        let cases = [
            (1, 1, false, true),
            (251, 171, true, true),
            (500, 181, true, false),
        ];
        for (focus_column, display_start, before, after) in cases {
            let excerpt = source_excerpt(&files, &location("long.py", 1, focus_column)).unwrap();
            let line = &excerpt.lines[0];
            assert_eq!(line.line, 1);
            assert_eq!(line.display_start_column, display_start);
            assert_eq!(line.text.chars().count(), 320);
            assert_eq!(line.truncated_before, before);
            assert_eq!(line.truncated_after, after);
            assert!(focus_column >= line.display_start_column);
            assert!(focus_column < line.display_start_column + line.text.chars().count());
        }
    }

    #[test]
    fn measurement_serialization_keeps_compact_evaluation_and_raw_evidence() {
        let measurement = Measurement {
            rule_id: "rust.rule".into(),
            symbol: "src/lib.rs::run".into(),
            location: location("src/lib.rs", 2, 3),
            related_symbols: vec!["src/lib.rs::other".into()],
            related_locations: vec![location("src/lib.rs", 4, 1)],
            observed: json!({"lines": 10}),
            matched: true,
            role_context: None,
            evidence: serde_json::value::to_raw_value(&json!({"collector": "test"})).unwrap(),
        };
        let value = serde_json::to_value(&measurement).unwrap();
        assert_eq!(value["rule_id"], "rust.rule");
        assert_eq!(value["location"]["line"], 2);
        assert_eq!(value["evaluation"]["observed"]["lines"], 10);
        assert_eq!(value["evaluation"]["matched"], true);
        assert_eq!(value["evidence"]["collector"], "test");
        assert!(value.get("matched").is_none());
    }

    #[test]
    fn state_labels_interpretations_and_display_are_stable_report_contracts() {
        let states = [
            (
                SmellState::BlockingMatch,
                "blocking_match",
                "One or more required deterministic rules matched this smell pattern.",
            ),
            (
                SmellState::IgnoredMatch,
                "ignored_match",
                "One or more deterministic matches were explicitly accepted by audited source-local suppressions.",
            ),
            (
                SmellState::ReviewMatch,
                "review_match",
                "One or more report-only deterministic rules matched; semantic review is required before deciding whether to refactor.",
            ),
            (
                SmellState::CheckedNoMatchInMeasuredScope,
                "checked_no_match_in_measured_scope",
                "No enabled implemented rule matched in its defined source scope; this is not proof that the semantic smell is absent.",
            ),
            (
                SmellState::Pending,
                "pending",
                "No detector for this smell ran because its registered rules are not implemented yet.",
            ),
            (
                SmellState::Excluded,
                "excluded",
                "All registered detectors for this smell were excluded by the resolved policy groups.",
            ),
            (
                SmellState::Disabled,
                "disabled",
                "All registered detectors for this smell are disabled by policy.",
            ),
            (
                SmellState::NotApplicable,
                "not_applicable",
                "This canonical smell does not apply to the selected language model.",
            ),
            (
                SmellState::Error,
                "error",
                "Measurement is incomplete; do not infer that this smell is absent.",
            ),
        ];
        for (state, label, interpretation) in states {
            assert_eq!(state.as_str(), label);
            assert_eq!(state.to_string(), label);
            assert_eq!(state.interpretation(), interpretation);
            assert_eq!(
                serde_json::to_string(&state).unwrap(),
                format!("\"{label}\"")
            );
        }

        let coverage = [
            (
                CoverageStatus::MeasuredWithPendingRules,
                "measured_with_pending_rules",
            ),
            (
                CoverageStatus::MeasuredDefinedScope,
                "measured_defined_scope",
            ),
            (CoverageStatus::Pending, "pending"),
            (CoverageStatus::Excluded, "excluded"),
            (CoverageStatus::Disabled, "disabled"),
            (CoverageStatus::NotApplicable, "not_applicable"),
            (CoverageStatus::Incomplete, "incomplete"),
        ];
        for (status, label) in coverage {
            assert_eq!(status.as_str(), label);
            assert_eq!(status.to_string(), label);
            assert_eq!(
                serde_json::to_string(&status).unwrap(),
                format!("\"{label}\"")
            );
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct ImplementationSummary {
    pub verdict: String,
    pub total_smell_patterns: usize,
    pub matched_smell_patterns: usize,
    pub blocking_smell_patterns: usize,
    pub ignored_smell_patterns: usize,
    pub review_smell_patterns: usize,
    pub error_smell_patterns: usize,
    pub matched_smell_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ImplementationResult {
    pub implementation_id: String,
    pub implementation_root: Option<String>,
    pub ownership: &'static str,
    pub implementation_types: Vec<String>,
    pub runtime_types: Vec<String>,
    pub runtime_manifests: Vec<String>,
    pub scanned_files: usize,
    pub summary: ImplementationSummary,
    pub smell_results: Vec<SmellResult>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Evaluation {
    pub metric: String,
    pub observed: Value,
    pub match_condition: String,
    pub threshold: Value,
    pub matched: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct Diagnostic {
    pub headline: String,
    pub explanation: String,
    pub signal: String,
    pub why_it_matters: String,
    pub review: String,
    pub remediation: String,
    pub contract: String,
    pub reference_url: String,
    pub reference_check: ReferenceCheck,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ReferenceCheck {
    pub required: bool,
    pub non_negotiable: bool,
    pub action: &'static str,
    pub required_before: &'static str,
    pub unavailable_action: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct HistoryScope {
    pub available: bool,
    pub shallow: bool,
    pub commit_count: usize,
    pub maximum_commits: usize,
}
