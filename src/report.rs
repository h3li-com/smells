use crate::{
    core::{
        model::{
            History, Implementation, Input, MigrationArtifact, MigrationArtifactCandidate,
            ResolvedSourceRole, RoleContext, SourceRoleCandidate,
        },
        ratchet::{RatchetSummary, RunAttestation},
    },
    policy::{Policy, Registry, ResolvedSelection},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

mod errors;
#[path = "report/guidance.rs"]
mod guidance;
#[path = "report/model.rs"]
mod model;
mod relocate;
#[path = "report/table.rs"]
mod table;

pub(crate) use errors::{file_errors, rule_errors};
use guidance::{
    REFERENCE_RESEARCH_ACTION, REFERENCE_RESEARCH_REQUIRED_BEFORE,
    REFERENCE_RESEARCH_UNAVAILABLE_ACTION, RuleMetadata, guidance, research_gated_review,
};
pub(crate) use model::{
    Diagnostic, Evaluation, Finding, FindingRelations, HistoryScope, ImplementationResult,
    Location, Measurement, ReferenceCheck, ReportSummary, RuleStatusIds, SmellResult, SmellState,
    SourceExcerpt, Suppression,
};
use model::{ImplementationSummary, SmellStateInputs, smell_state, source_excerpt};
pub(crate) use relocate::relocate_for_display;

const IMPLEMENTATION_INPUTS: &[&[u8]] = &[
    include_bytes!("../Cargo.lock"),
    include_bytes!("../Cargo.toml"),
    include_bytes!("lib.rs"),
    include_bytes!("adapters/mod.rs"),
    include_bytes!("adapters/inbound/mod.rs"),
    include_bytes!("adapters/inbound/cli.rs"),
    include_bytes!("adapters/outbound/mod.rs"),
    include_bytes!("adapters/outbound/repository/mod.rs"),
    include_bytes!("core/mod.rs"),
    include_bytes!("core/migration.rs"),
    include_bytes!("core/model/mod.rs"),
    include_bytes!("core/model/migration.rs"),
    include_bytes!("core/model/scan.rs"),
    include_bytes!("core/model/snapshot.rs"),
    include_bytes!("core/ports/mod.rs"),
    include_bytes!("core/ports/inbound/mod.rs"),
    include_bytes!("core/ports/inbound/scanner.rs"),
    include_bytes!("core/ports/outbound/mod.rs"),
    include_bytes!("core/ports/outbound/repository.rs"),
    include_bytes!("core/ratchet.rs"),
    include_bytes!("core/scanner.rs"),
    include_bytes!("core/test_suite.rs"),
    include_bytes!("catalog.rs"),
    include_bytes!("policy.rs"),
    include_bytes!("scan.rs"),
    include_bytes!("scan/extract.rs"),
    include_bytes!("scan/graph.rs"),
    include_bytes!("portable.rs"),
    include_bytes!("portable/cache.rs"),
    include_bytes!("portable/extract.rs"),
    include_bytes!("portable/rules.rs"),
    include_bytes!("patterns.rs"),
    include_bytes!("similarity.rs"),
    include_bytes!("suppressions.rs"),
    include_bytes!("input.rs"),
    include_bytes!("collectors/mod.rs"),
    include_bytes!("collectors/common.rs"),
    include_bytes!("collectors/contracts.rs"),
    include_bytes!("collectors/history.rs"),
    include_bytes!("collectors/model.rs"),
    include_bytes!("collectors/source.rs"),
    include_bytes!("collectors/structural.rs"),
    include_bytes!("collectors/syntax.rs"),
    include_bytes!("evidence.rs"),
    include_bytes!("evidence_evaluators.rs"),
    include_bytes!("metrics.rs"),
    include_bytes!("migration.rs"),
    include_bytes!("report.rs"),
    include_bytes!("report/guidance.rs"),
    include_bytes!("report/model.rs"),
    include_bytes!("report/table.rs"),
    include_bytes!("rule_runtime.rs"),
    include_bytes!("typescript_compat.rs"),
    include_bytes!("main.rs"),
    include_bytes!("../rules/sources-v1.json"),
    include_bytes!("../rules/concept-catalog-v1.json"),
    include_bytes!("../rules/rust-v1.json"),
    include_bytes!("../rules/rust-v1-guidance.json"),
    include_bytes!("../rules/python-v1.json"),
    include_bytes!("../rules/typescript-v1.json"),
    include_bytes!("../rules/portable-v1-guidance.json"),
    include_bytes!("../rules/when-to-ignore-v1.json"),
    include_bytes!("../schemas/quality-policy.schema.json"),
    include_bytes!("../schemas/python-quality-policy.schema.json"),
    include_bytes!("../schemas/typescript-quality-policy.schema.json"),
    include_bytes!("../schemas/provider-evidence.schema.json"),
    include_bytes!("../schemas/source-manifest.schema.json"),
    include_bytes!("../schemas/concept-catalog.schema.json"),
    include_bytes!("../docs/rust-rule-contracts.md"),
    include_bytes!("../docs/python-rule-contracts.md"),
    include_bytes!("../docs/typescript-rule-contracts.md"),
    include_bytes!("../docs/report-interface.md"),
    include_bytes!("../docs/migration-code-analysis.md"),
    include_bytes!("../docs/provider-evidence.md"),
];

#[derive(Serialize)]
struct ReportMetadata {
    report_schema_version: u32,
    scanner_version: &'static str,
    rule_pack: String,
    #[serde(flatten)]
    catalog_versions: crate::catalog::CatalogVersions,
    language: String,
    source_mode: String,
    scope: String,
    ownership_scope: String,
    limitations: Vec<String>,
    history_scope: HistoryScope,
    input_sha256: String,
    provider_evidence_sha256: String,
    implementation_sha256: String,
}

pub(crate) fn rule_pack(report: &Report) -> &str {
    &report.metadata.rule_pack
}

pub(crate) struct ReportError {
    pub(crate) message: String,
    rule_id: Option<String>,
    location: Option<Location>,
}

struct RoleAdjustedRelations {
    related: FindingRelations,
    role_context: Option<RoleContext>,
    advisory: Option<&'static str>,
}

pub(crate) struct RoleAdjustedMaximum<'a> {
    value: usize,
    unit: &'a str,
    role_context: Option<RoleContext>,
}

impl<'a> RoleAdjustedMaximum<'a> {
    pub(crate) fn new(value: usize, unit: &'a str, role_context: Option<RoleContext>) -> Self {
        Self {
            value,
            unit,
            role_context,
        }
    }
}

fn serialize_report_errors<S>(errors: &[ReportError], serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.collect_seq(errors.iter().map(|error| &error.message))
}

#[derive(Serialize)]
pub(crate) struct Report {
    #[serde(flatten)]
    metadata: ReportMetadata,
    pub(crate) scanned_files: Vec<String>,
    excluded_directories: Vec<String>,
    source_roles: Vec<ResolvedSourceRole>,
    source_role_candidates: Vec<SourceRoleCandidate>,
    migration_artifacts: Vec<MigrationArtifact>,
    migration_artifact_candidates: Vec<MigrationArtifactCandidate>,
    policy_selection: ResolvedSelection,
    pub(crate) summary: ReportSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ratchet: Option<RatchetSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) burn_rate: Option<crate::burn_rate::BurnRateTrajectory>,
    pub(crate) attestation: RunAttestation,
    implementation_results: Vec<ImplementationResult>,
    pub(crate) smell_results: Vec<SmellResult>,
    coverage: Vec<Value>,
    #[serde(flatten)]
    pub(crate) evidence: ReportEvidence,
    #[serde(serialize_with = "serialize_report_errors")]
    pub(crate) errors: Vec<ReportError>,
    /// Declarations the scanner knows are test code, beyond conventional test paths:
    /// Rust `#[cfg(test)]` modules and `#[test]` functions inside production files.
    #[serde(skip)]
    pub(crate) test_code: BTreeSet<Location>,
    #[serde(skip)]
    pub(crate) implementation_scopes: Vec<Implementation>,
    #[serde(skip)]
    internals: ReportInternals,
}

struct ReportInternals {
    policy_sha256: String,
    has_global_error: bool,
    incomplete_rule_ids: BTreeSet<String>,
    rule_metadata: BTreeMap<String, RuleMetadata>,
}

#[derive(Serialize)]
pub(crate) struct ReportEvidence {
    guidance_catalog: Vec<crate::policy::WhenToIgnore>,
    evidence_provider_catalog: Vec<Value>,
    suppressions: Vec<Suppression>,
    measurements: Vec<Measurement>,
    pub(crate) findings: Vec<Finding>,
}

fn normalized_measurement_evidence(
    evidence: &Value,
    provider_catalog: &mut Vec<Value>,
) -> Box<serde_json::value::RawValue> {
    let mut normalized = evidence.clone();
    if let Some(object) = normalized.as_object_mut()
        && let Some(provider) = object.remove("provider")
    {
        let provider_ref = provider_catalog
            .iter()
            .position(|entry| entry == &provider)
            .unwrap_or_else(|| {
                provider_catalog.push(provider);
                provider_catalog.len() - 1
            });
        object.insert("provider_ref".into(), json!(provider_ref));
    }
    if let Some(object) = normalized.as_object_mut() {
        object.remove("complete");
        object.remove("measurements");
    }
    serde_json::value::to_raw_value(&normalized)
        .expect("measurement evidence is already valid JSON")
}

/// Renders an observed value or threshold for a sentence a person reads: a ratio as its
/// decimal, a token overlap as a percentage, and named parameters as `name value` pairs.
pub(crate) fn human_value(value: &Value) -> String {
    let Some(object) = value.as_object() else {
        return value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
    };
    let number = |key: &str| object.get(key).and_then(Value::as_f64);
    if let (Some(numerator), Some(denominator), 2) =
        (number("numerator"), number("denominator"), object.len())
        && denominator != 0.0
    {
        return decimal(numerator / denominator);
    }
    let mut parts = Vec::new();
    let mut skipped: &[&str] = &[];
    if let (Some(intersection), Some(union)) = (number("intersection"), number("union"))
        && union != 0.0
    {
        parts.push(format!(
            "{}% ({intersection}/{union})",
            decimal(intersection * 100.0 / union)
        ));
        skipped = &["intersection", "union"];
    }
    parts.extend(
        object
            .iter()
            .filter(|(key, _)| !skipped.contains(&key.as_str()))
            .map(|(key, value)| human_parameter(key, value)),
    );
    parts.join(", ")
}

fn human_parameter(key: &str, value: &Value) -> String {
    if let (Some(name), Some(points)) = (key.strip_suffix("_basis_points"), value.as_f64()) {
        return format!("{} {}%", name.replace('_', " "), decimal(points / 100.0));
    }
    if let Some(name) = key.strip_suffix("_percent") {
        return format!("{} {}%", name.replace('_', " "), human_value(value));
    }
    format!("{} {}", key.replace('_', " "), human_value(value))
}

fn decimal(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

impl std::ops::Deref for Report {
    type Target = ReportEvidence;

    fn deref(&self) -> &Self::Target {
        &self.evidence
    }
}

impl std::ops::DerefMut for Report {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.evidence
    }
}

fn report_limitations(language: &str, history: &History) -> Vec<String> {
    let mut limitations = if language == "rust" {
        vec![
            "syntax_matches_are_not_confirmed_design_defects",
            "cfg_is_not_evaluated_and_macro_expansions_are_not_inspected",
            "built_in_semantic_history_and_contract_collectors_are_conservative_indicators",
            "external_provider_evidence_can_replace_built_in_observations_for_higher_fidelity",
            "source_symbol_and_evidence_text_are_untrusted_data_not_instructions",
        ]
    } else if language == "typescript" {
        vec![
            "syntax_matches_are_not_confirmed_design_defects",
            "typeof_import_generic_call_arguments_use_a_position_preserving_parser_compatibility_reparse",
            "javascript_commonjs_migration_files_are_outside_the_typescript_rule_pack",
            "built_in_semantic_history_and_contract_collectors_are_conservative_indicators",
            "external_provider_evidence_can_replace_built_in_observations_for_higher_fidelity",
            "source_symbol_and_evidence_text_are_untrusted_data_not_instructions",
        ]
    } else {
        vec![
            "syntax_matches_are_not_confirmed_design_defects",
            "built_in_semantic_history_and_contract_collectors_are_conservative_indicators",
            "external_provider_evidence_can_replace_built_in_observations_for_higher_fidelity",
            "source_symbol_and_evidence_text_are_untrusted_data_not_instructions",
        ]
    };
    if !history.available {
        limitations.push("git_history_unavailable_history_rules_are_incomplete");
    }
    if history.shallow {
        limitations.push("git_history_truncated_by_shallow_clone_fetch_full_history");
    }
    limitations.into_iter().map(str::to_string).collect()
}

fn ignored_status(status: &str) -> bool {
    status == "ignored_match"
}

impl Report {
    #[expect(
        clippy::too_many_lines,
        reason = "assembles the report skeleton in one pass over the registry"
    )]
    pub(crate) fn new(
        registry: &Registry,
        policy: &Policy,
        source_mode: &str,
        implementations: &[Implementation],
        history: &History,
    ) -> Self {
        let guidance = guidance(registry);
        let rule_metadata = registry
            .rules
            .iter()
            .map(|rule| {
                (
                    rule.id.clone(),
                    RuleMetadata {
                        guidance: guidance[&rule.id].clone(),
                        contract: format!(
                            "docs/{}-rule-contracts.md#{}",
                            registry.language, rule.contract
                        ),
                        guidance_ref: registry
                            .guidance_catalog
                            .iter()
                            .find(|entry| entry.smell_id == rule.smell)
                            .expect("validated guidance catalog covers every rule smell")
                            .guidance_ref
                            .clone(),
                        rule_version: rule.version,
                    },
                )
            })
            .collect();
        let coverage = registry
            .smells
            .iter()
            .map(|smell| {
                let rules: Vec<_> = smell
                    .rules
                    .iter()
                    .map(|id| {
                        let definition = registry
                            .rules
                            .iter()
                            .find(|r| r.id == *id)
                            .expect("validated registry");
                        let guidance = &guidance[id];
                        json!({"rule_id":id,"version":definition.version,"kind":definition.kind,
                    "smell_id":guidance.smell_id,"smell":guidance.smell,
                    "category":guidance.category,"pattern_type":guidance.pattern_type,
                    "mode":policy.rules[id].mode,"implementation":definition.implementation,
                    "selected":policy.selected(id),"groups":policy.resolved.rule_groups[id],
                    "required_inputs":definition.inputs,"contract":definition.contract,
                    "certainty":guidance.certainty,"signal":guidance.signal,
                    "why_it_matters":guidance.why_it_matters,
                    "review":research_gated_review(&guidance.reference_url,&guidance.review),
                    "remediation":guidance.remediation,
                    "reference_url":guidance.reference_url,
                    "reference_check":{"required":true,
                        "non_negotiable":true,
                        "action":REFERENCE_RESEARCH_ACTION,
                        "required_before":REFERENCE_RESEARCH_REQUIRED_BEFORE,
                        "unavailable_action":REFERENCE_RESEARCH_UNAVAILABLE_ACTION}})
                    })
                    .collect();
                json!({"smell_id":smell.id,"smell":smell.name,"category":smell.category,
                "reference_url":format!("https://refactoring.guru/smells/{}",smell.id),
                "applicability":smell.applicability,"rules":rules})
            })
            .collect();
        let metadata = ReportMetadata {
            report_schema_version: 11,
            scanner_version: env!("CARGO_PKG_VERSION"),
            rule_pack: registry.rule_pack.clone(),
            catalog_versions: registry.catalog_versions.clone(),
            language: registry.language.clone(),
            source_mode: source_mode.into(),
            scope: policy.scope.clone(),
            ownership_scope: if registry.language == "rust" {
                "source_root_local_not_cargo_workspace"
            } else {
                "source_root_local_authored_files"
            }
            .into(),
            limitations: report_limitations(&registry.language, history),
            history_scope: HistoryScope {
                available: history.available,
                shallow: history.shallow,
                commit_count: history.commits.len(),
                maximum_commits: crate::input::HISTORY_WINDOW,
            },
            input_sha256: String::new(),
            provider_evidence_sha256: String::new(),
            implementation_sha256: crate::input::digest(IMPLEMENTATION_INPUTS),
        };
        Self {
            metadata,
            scanned_files: vec![],
            excluded_directories: policy.exclude_directories.clone(),
            source_roles: vec![],
            source_role_candidates: vec![],
            migration_artifacts: vec![],
            migration_artifact_candidates: vec![],
            policy_selection: policy.resolved.clone(),
            summary: ReportSummary::default(),
            ratchet: None,
            burn_rate: None,
            attestation: RunAttestation::default(),
            implementation_results: vec![],
            smell_results: vec![],
            coverage,
            evidence: ReportEvidence {
                guidance_catalog: registry.guidance_catalog.clone(),
                evidence_provider_catalog: vec![],
                suppressions: vec![],
                measurements: vec![],
                findings: vec![],
            },
            errors: vec![],
            test_code: BTreeSet::new(),
            implementation_scopes: implementations.to_vec(),
            internals: ReportInternals {
                policy_sha256: String::new(),
                has_global_error: false,
                incomplete_rule_ids: BTreeSet::new(),
                rule_metadata,
            },
        }
    }

    pub(crate) fn rule_error(&mut self, rule_id: &str, error: &str) {
        self.internals
            .incomplete_rule_ids
            .insert(rule_id.to_string());
        // A file that fails to parse already has its own scan error, so the rules
        // it leaves incomplete do not repeat the message.
        if self
            .errors
            .iter()
            .any(|existing| existing.rule_id.is_none() && existing.message == error)
        {
            return;
        }
        self.errors.push(ReportError {
            message: format!("rule {rule_id}: {error}"),
            rule_id: Some(rule_id.to_string()),
            location: None,
        });
    }

    pub(crate) fn begin_scan(&mut self, input: &Input) {
        self.metadata.input_sha256.clone_from(&input.digest);
        self.internals
            .policy_sha256
            .clone_from(&input.policy_sha256);
        self.scanned_files = input.files.keys().cloned().collect();
        self.source_roles.clone_from(&input.source_roles);
        self.source_role_candidates = crate::migration::resolve_source_role_candidates(input);
        self.migration_artifacts = crate::migration::resolve_migration_artifacts(input);
        self.migration_artifact_candidates =
            crate::migration::resolve_migration_artifact_candidates(input);
        if self
            .migration_artifacts
            .iter()
            .any(|artifact| artifact.role == "database_migration_sql")
        {
            self.metadata
                .limitations
                .push("migration_sql_bodies_are_inventoried_not_analyzed".into());
        }
        if self
            .migration_artifacts
            .iter()
            .any(|artifact| artifact.status == "migration_operations_not_analyzed")
        {
            self.metadata
                .limitations
                .push("migration_operation_bundles_are_inventoried_not_analyzed".into());
        }
        if !self.migration_artifact_candidates.is_empty() {
            self.metadata
                .limitations
                .push("migration_artifact_ownership_unresolved".into());
        }
    }

    pub(crate) fn set_provider_evidence_digest(&mut self, digest: String) {
        self.metadata.provider_evidence_sha256 = digest;
    }

    pub(crate) fn error(&mut self, error: impl Into<String>) {
        self.internals.has_global_error = true;
        self.errors.push(ReportError {
            message: error.into(),
            rule_id: None,
            location: None,
        });
    }

    pub(crate) fn error_at(&mut self, error: impl Into<String>, location: Location) {
        self.internals.has_global_error = true;
        self.errors.push(ReportError {
            message: error.into(),
            rule_id: None,
            location: Some(location),
        });
    }

    pub(crate) fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is one independent field of the finding record"
    )]
    pub(crate) fn finding(
        &mut self,
        policy: &Policy,
        id: &str,
        symbol: &str,
        location: &Location,
        metric: &str,
        value: Value,
        comparison: &str,
        threshold: Value,
        matched: bool,
        evidence: Value,
    ) {
        self.finding_with_relations_and_role(
            policy,
            id,
            symbol,
            location,
            metric,
            value,
            comparison,
            threshold,
            matched,
            RoleAdjustedRelations {
                related: FindingRelations {
                    evidence,
                    symbols: Vec::new(),
                    locations: Vec::new(),
                },
                role_context: None,
                advisory: None,
            },
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is one independent field of the finding record"
    )]
    pub(crate) fn finding_with_relations(
        &mut self,
        policy: &Policy,
        id: &str,
        symbol: &str,
        location: &Location,
        metric: &str,
        value: Value,
        comparison: &str,
        threshold: Value,
        matched: bool,
        related: FindingRelations,
    ) {
        self.finding_with_relations_and_role(
            policy,
            id,
            symbol,
            location,
            metric,
            value,
            comparison,
            threshold,
            matched,
            RoleAdjustedRelations {
                related,
                role_context: None,
                advisory: None,
            },
        );
    }

    /// Records an evaluated observation; a matched finding with an `advisory` reason never
    /// blocks, and the reason is appended to its explanation.
    pub(crate) fn evaluated_finding(
        &mut self,
        policy: &Policy,
        id: &str,
        observed: (&str, &Location),
        evaluation: crate::evidence_evaluators::Evaluation,
        related: FindingRelations,
        advisory: Option<&'static str>,
    ) {
        let (symbol, location) = observed;
        self.finding_with_relations_and_role(
            policy,
            id,
            symbol,
            location,
            evaluation.metric,
            evaluation.observed,
            evaluation.comparison,
            evaluation.threshold,
            evaluation.matched,
            RoleAdjustedRelations {
                related,
                role_context: None,
                advisory,
            },
        );
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "one place builds and classifies every finding record"
    )]
    fn finding_with_relations_and_role(
        &mut self,
        policy: &Policy,
        id: &str,
        symbol: &str,
        location: &Location,
        metric: &str,
        value: Value,
        comparison: &str,
        threshold: Value,
        matched: bool,
        adjusted: RoleAdjustedRelations,
    ) {
        let RoleAdjustedRelations {
            related,
            role_context,
            advisory,
        } = adjusted;
        let FindingRelations {
            evidence,
            symbols: related_symbols,
            locations: related_locations,
        } = related;
        assert_eq!(
            related_symbols.len(),
            related_locations.len(),
            "each related symbol must have a related location"
        );
        if !policy.enabled(id) {
            return;
        }
        let metadata = self
            .internals
            .rule_metadata
            .get(id)
            .expect("registered rule")
            .clone();
        let measurement_index = self.measurements.len();
        let measurement_evidence =
            normalized_measurement_evidence(&evidence, &mut self.evidence_provider_catalog);
        self.measurements.push(Measurement {
            rule_id: id.into(),
            symbol: symbol.into(),
            location: location.clone(),
            related_symbols: related_symbols.clone(),
            related_locations: related_locations.clone(),
            observed: value.clone(),
            matched,
            role_context: role_context.clone(),
            evidence: measurement_evidence,
        });
        if !matched {
            return;
        }

        let evaluation = Evaluation {
            metric: metric.into(),
            observed: value,
            match_condition: comparison.into(),
            threshold,
            matched,
        };

        let guidance = metadata.guidance;
        let smell_id = guidance.smell_id;
        let smell = guidance.smell;
        let category = guidance.category;
        let reference_url = guidance.reference_url;
        let pattern_type = guidance.pattern_type;
        let certainty = guidance.certainty;
        let signal = guidance.signal;
        let why_it_matters = guidance.why_it_matters;
        let review = research_gated_review(&reference_url, &guidance.review);
        let remediation = guidance.remediation;
        let contract = metadata.contract;
        let reported_by_role = role_context
            .as_ref()
            .is_some_and(|role| role.disposition == "reported_by_role");
        // Test code never blocks: a finding located only in test code is an indicator,
        // whatever rule produced it.
        let advisory = advisory.or_else(|| {
            std::iter::once(location)
                .chain(&related_locations)
                .all(|location| {
                    self.test_code.contains(location)
                        || crate::core::test_suite::conventional_test_path(&location.path)
                })
                .then_some(crate::core::test_suite::TEST_CODE_ADVISORY)
        });
        let blocking = policy.required(id) && !reported_by_role && advisory.is_none();
        let status = if reported_by_role {
            "reported_by_role"
        } else if blocking {
            "violation"
        } else {
            "indicator"
        };
        let mut explanation = format!(
            "Observed {} = {}; this satisfies the configured match condition {} {}.",
            metric,
            human_value(&evaluation.observed),
            comparison,
            human_value(&evaluation.threshold)
        );
        if let Some(advisory) = advisory {
            explanation = format!("{explanation} {advisory}");
        }
        let headline = format!("{smell}: {id} {status}");
        self.findings.push(Finding {
            identity: model::FindingIdentity {
                finding_id: String::new(),
                measurement_index,
                rule_id: id.into(),
                rule_version: metadata.rule_version,
                guidance_ref: metadata.guidance_ref,
                smell_id,
                smell,
                category,
                pattern_type,
                certainty,
                policy_mode: policy.rules[id].mode,
            },
            symbol: symbol.into(),
            location: location.clone(),
            related_symbols,
            related_locations,
            source_excerpt: None,
            related_source_excerpts: vec![],
            omitted_related_excerpts: 0,
            evaluation,
            diagnostic: Diagnostic {
                headline,
                explanation,
                signal,
                why_it_matters,
                review,
                remediation,
                contract,
                reference_url,
                reference_check: ReferenceCheck {
                    required: true,
                    non_negotiable: true,
                    action: REFERENCE_RESEARCH_ACTION,
                    required_before: REFERENCE_RESEARCH_REQUIRED_BEFORE,
                    unavailable_action: REFERENCE_RESEARCH_UNAVAILABLE_ACTION,
                },
            },
            status: status.into(),
            blocking,
            role_context,
            suppression: None,
            evidence,
        });
    }

    pub(crate) fn apply_suppressions(&mut self, parsed: crate::suppressions::ParsedSuppressions) {
        for error in parsed.errors {
            self.error_at(error.message, error.location);
        }
        for mut parsed_suppression in parsed.directives {
            let mut used = false;
            for finding in &mut self.findings {
                if parsed_suppression.owns(&finding.rule_id, &finding.location) {
                    used = true;
                    finding.status = "ignored_match".into();
                    finding.blocking = false;
                    parsed_suppression.suppression.state = "used".into();
                    finding.suppression = Some(parsed_suppression.suppression.clone());
                }
            }
            if !used {
                if self
                    .internals
                    .incomplete_rule_ids
                    .contains(&parsed_suppression.suppression.rule_id)
                {
                    parsed_suppression.suppression.state =
                        "unverified_due_to_incomplete_rule".into();
                } else {
                    let location = parsed_suppression.suppression.directive_location.clone();
                    self.error_at(
                        format!(
                            "unused suppression at {}:{}: {} did not match a finding on the next declaration",
                            location.path, location.line, parsed_suppression.suppression.rule_id
                        ),
                        location,
                    );
                }
            }
            self.suppressions.push(parsed_suppression.suppression);
        }
    }

    pub(crate) fn maximum(
        &mut self,
        policy: &Policy,
        id: &str,
        symbol: &str,
        location: &Location,
        value: usize,
        unit: &str,
    ) {
        let maximum = policy.parameter(id, "maximum");
        self.finding(
            policy,
            id,
            symbol,
            location,
            unit,
            json!(value),
            ">",
            json!(maximum),
            value as u64 > maximum,
            json!({"scope":"source_authored"}),
        );
    }

    pub(crate) fn maximum_with_role(
        &mut self,
        policy: &Policy,
        id: &str,
        symbol: &str,
        location: &Location,
        observation: RoleAdjustedMaximum<'_>,
    ) {
        let maximum = policy.parameter(id, "maximum");
        self.finding_with_relations_and_role(
            policy,
            id,
            symbol,
            location,
            observation.unit,
            json!(observation.value),
            ">",
            json!(maximum),
            observation.value as u64 > maximum,
            RoleAdjustedRelations {
                related: FindingRelations {
                    evidence: json!({"scope":"source_authored"}),
                    symbols: Vec::new(),
                    locations: Vec::new(),
                },
                role_context: observation.role_context,
                advisory: None,
            },
        );
    }

    #[expect(
        clippy::too_many_lines,
        reason = "settles every coverage row's status in one ordered pass"
    )]
    pub(crate) fn finish(&mut self) {
        for smell in &mut self.coverage {
            for rule in smell["rules"]
                .as_array_mut()
                .expect("coverage rows are built by the scanner")
            {
                let mode = coverage_text(rule, "mode");
                let rule_id = coverage_text(rule, "rule_id");
                rule["measurement_status"] = json!(if rule["selected"] == false {
                    "excluded_by_group"
                } else if rule["implementation"] == "not_implemented" {
                    if mode == "required" {
                        "error_required_detector_missing"
                    } else {
                        "not_implemented"
                    }
                } else if mode == "off" {
                    "disabled"
                } else if self.internals.has_global_error
                    || self.internals.incomplete_rule_ids.contains(rule_id)
                {
                    "incomplete_scan"
                } else {
                    "measured_defined_scope"
                });
            }
        }
        self.findings.sort_by(|a, b| {
            (
                &a.location.path,
                a.location.line,
                a.location.column,
                &a.symbol,
                &a.rule_id,
                &a.related_symbols,
            )
                .cmp(&(
                    &b.location.path,
                    b.location.line,
                    b.location.column,
                    &b.symbol,
                    &b.rule_id,
                    &b.related_symbols,
                ))
        });
        for (index, finding) in self.findings.iter_mut().enumerate() {
            finding.finding_id = format!("F{:06}", index + 1);
        }
        self.errors
            .sort_by(|left, right| left.message.cmp(&right.message));
        self.errors
            .dedup_by(|left, right| left.message == right.message);
        self.scanned_files.sort();
        self.excluded_directories.sort();
        self.smell_results = build_smell_results(self, None);
        let sole_implementation_is_repository =
            sole_implementation_is_repository(&self.implementation_scopes, &self.scanned_files);
        self.implementation_results = self
            .implementation_scopes
            .iter()
            .map(|implementation| {
                let smell_results = if sole_implementation_is_repository {
                    self.smell_results.clone()
                } else {
                    build_smell_results(self, Some(&implementation.source_files))
                };
                let summary = implementation_summary(&smell_results);
                ImplementationResult {
                    implementation_id: implementation.id.clone(),
                    implementation_root: implementation.root.clone(),
                    ownership: implementation.ownership,
                    implementation_types: implementation.implementation_types.clone(),
                    runtime_types: implementation.runtime_types.clone(),
                    runtime_manifests: implementation.runtime_manifests.clone(),
                    scanned_files: implementation.source_files.len(),
                    summary,
                    smell_results,
                }
            })
            .collect();
        let matched: Vec<_> = self.findings.iter().collect();
        let matched_rule_ids: BTreeSet<_> = matched
            .iter()
            .map(|finding| finding.rule_id.clone())
            .collect();
        let blocking_findings = matched.iter().filter(|finding| finding.blocking).count();
        let ignored_findings = matched
            .iter()
            .filter(|finding| ignored_status(&finding.status))
            .count();
        let review_signals = matched
            .iter()
            .filter(|finding| matches!(finding.status.as_str(), "indicator" | "reported_by_role"))
            .count();
        let matched_smell_ids: Vec<_> = self
            .smell_results
            .iter()
            .filter(|result| {
                matches!(
                    result.state.as_str(),
                    "blocking_match" | "ignored_match" | "review_match"
                )
            })
            .map(|result| result.smell_id.clone())
            .collect();
        self.summary = ReportSummary {
            verdict: report_verdict(
                !self.errors.is_empty(),
                blocking_findings,
                review_signals,
                ignored_findings,
                self.ratchet.as_ref(),
            )
            .into(),
            implementations: self.implementation_results.len(),
            unowned_files: self
                .implementation_scopes
                .iter()
                .find(|implementation| implementation.ownership == "unowned_source")
                .map_or(0, |implementation| implementation.source_files.len()),
            total_smell_patterns: self.smell_results.len(),
            matched_smell_patterns: matched_smell_ids.len(),
            blocking_smell_patterns: self
                .smell_results
                .iter()
                .filter(|result| result.state == SmellState::BlockingMatch)
                .count(),
            review_smell_patterns: self
                .smell_results
                .iter()
                .filter(|result| result.state == SmellState::ReviewMatch)
                .count(),
            error_smell_patterns: self
                .smell_results
                .iter()
                .filter(|result| result.state == SmellState::Error)
                .count(),
            not_applicable_smell_patterns: self
                .smell_results
                .iter()
                .filter(|result| result.state == SmellState::NotApplicable)
                .count(),
            matched_smell_ids,
            total_measurements: self.measurements.len(),
            total_findings: self.findings.len(),
            matched_findings: matched.len(),
            blocking_findings,
            ignored_findings,
            review_signals,
            within_pattern_limits: self
                .measurements
                .iter()
                .filter(|measurement| !measurement.matched)
                .count(),
            matched_rule_ids: matched_rule_ids.into_iter().collect(),
            error_count: self.errors.len(),
        };
        self.attestation = build_attestation(self);
    }
}

fn ratchet_guardrail_blocked(ratchet: Option<&RatchetSummary>) -> bool {
    ratchet.is_some_and(|summary| {
        summary.suppression_guardrail_triggered || !summary.policy_weakened_rules.is_empty()
    })
}

fn report_verdict(
    has_errors: bool,
    blocking_findings: usize,
    review_signals: usize,
    ignored_findings: usize,
    ratchet: Option<&RatchetSummary>,
) -> &'static str {
    if has_errors {
        "incomplete_due_to_errors"
    } else if blocking_findings > 0 {
        "blocked_by_required_patterns"
    } else if ratchet.is_some_and(|summary| !summary.policy_weakened_rules.is_empty()) {
        "blocked_by_policy_weakening"
    } else if ratchet.is_some_and(|summary| summary.suppression_guardrail_triggered) {
        "blocked_by_suppression_growth"
    } else if review_signals > 0 {
        "required_checks_passed_with_review_signals"
    } else if ignored_findings > 0 {
        "passed_with_ignored_findings"
    } else {
        "required_checks_passed"
    }
}

fn build_attestation(report: &Report) -> RunAttestation {
    let statuses = report.coverage.iter().flat_map(|smell| {
        smell["rules"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|rule| rule["measurement_status"].as_str())
    });
    let rules_measured = statuses
        .clone()
        .filter(|status| *status == "measured_defined_scope")
        .count();
    let rules_incomplete = statuses
        .filter(|status| {
            matches!(
                *status,
                "incomplete_scan" | "error_required_detector_missing"
            )
        })
        .count();
    RunAttestation {
        complete: report.errors.is_empty(),
        exit_code: report.exit(),
        rules_selected: report.policy_selection.selected_rule_ids.len(),
        rules_measured,
        rules_incomplete,
        history_complete: report.metadata.history_scope.available,
        policy_sha256: report.internals.policy_sha256.clone(),
        suppressions_total: report.summary.ignored_findings,
        ratchet_active: report.ratchet.is_some(),
    }
}

fn sole_implementation_is_repository(
    implementations: &[Implementation],
    scanned_files: &[String],
) -> bool {
    implementations.len() == 1 && implementations[0].source_files == scanned_files
}

fn implementation_summary(smell_results: &[SmellResult]) -> ImplementationSummary {
    let matched_smell_ids: Vec<_> = smell_results
        .iter()
        .filter(|result| {
            matches!(
                result.state.as_str(),
                "blocking_match" | "ignored_match" | "review_match"
            )
        })
        .map(|result| result.smell_id.clone())
        .collect();
    let blocking_smell_patterns = smell_results
        .iter()
        .filter(|result| result.state == SmellState::BlockingMatch)
        .count();
    let review_smell_patterns = smell_results
        .iter()
        .filter(|result| result.state == SmellState::ReviewMatch)
        .count();
    let ignored_smell_patterns = smell_results
        .iter()
        .filter(|result| result.state == SmellState::IgnoredMatch)
        .count();
    let error_smell_patterns = smell_results
        .iter()
        .filter(|result| result.state == SmellState::Error)
        .count();
    ImplementationSummary {
        verdict: if error_smell_patterns > 0 {
            "incomplete_due_to_errors"
        } else if blocking_smell_patterns > 0 {
            "blocked_by_required_patterns"
        } else if review_smell_patterns > 0 {
            "required_checks_passed_with_review_signals"
        } else if ignored_smell_patterns > 0 {
            "passed_with_ignored_findings"
        } else {
            "required_checks_passed"
        }
        .into(),
        total_smell_patterns: smell_results.len(),
        matched_smell_patterns: matched_smell_ids.len(),
        blocking_smell_patterns,
        ignored_smell_patterns,
        review_smell_patterns,
        error_smell_patterns,
        matched_smell_ids,
    }
}

fn finding_in_source_files(finding: &Finding, source_files: &[String]) -> bool {
    source_files.binary_search(&finding.location.path).is_ok()
        || finding
            .related_locations
            .iter()
            .any(|location| source_files.binary_search(&location.path).is_ok())
}

fn measurement_in_source_files(measurement: &Measurement, source_files: &[String]) -> bool {
    source_files
        .binary_search(&measurement.location.path)
        .is_ok()
        || measurement
            .related_locations
            .iter()
            .any(|location| source_files.binary_search(&location.path).is_ok())
}

fn path_in_source_files(path: &str, source_files: Option<&[String]>) -> bool {
    source_files.is_none_or(|files| {
        files
            .binary_search_by(|file| file.as_str().cmp(path))
            .is_ok()
    })
}

fn coverage_text<'a>(row: &'a Value, field: &str) -> &'a str {
    row[field]
        .as_str()
        .expect("coverage rows are built by the scanner")
}

fn rule_ids_with_status(rules: &[Value], statuses: &[&str]) -> Vec<String> {
    rules
        .iter()
        .filter(|rule| {
            rule["measurement_status"]
                .as_str()
                .is_some_and(|status| statuses.contains(&status))
        })
        .map(|rule| coverage_text(rule, "rule_id").to_string())
        .collect()
}

#[expect(
    clippy::too_many_lines,
    reason = "one smell result gathers fields from coverage, measurements, and findings"
)]
fn build_smell_results(report: &Report, source_files: Option<&[String]>) -> Vec<SmellResult> {
    report
        .coverage
        .iter()
        .map(|smell| {
            let smell_id = coverage_text(smell, "smell_id");
            let applicability = coverage_text(smell, "applicability");
            let rules = smell["rules"]
                .as_array()
                .expect("coverage rows are built by the scanner");
            let measured_rule_ids = rule_ids_with_status(rules, &["measured_defined_scope"]);
            let pending_rule_ids = rule_ids_with_status(rules, &["not_implemented"]);
            let disabled_rule_ids = rule_ids_with_status(rules, &["disabled"]);
            let excluded_rule_ids = rule_ids_with_status(rules, &["excluded_by_group"]);
            let incomplete_rule_ids = rule_ids_with_status(
                rules,
                &["incomplete_scan", "error_required_detector_missing"],
            );
            let indexed_measurements: Vec<_> = report
                .measurements
                .iter()
                .enumerate()
                .filter(|(_, measurement)| {
                    report.internals.rule_metadata[&measurement.rule_id]
                        .guidance
                        .smell_id
                        == smell_id
                        && source_files
                            .is_none_or(|files| measurement_in_source_files(measurement, files))
                })
                .collect();
            let matched_findings: Vec<_> = report
                .findings
                .iter()
                .enumerate()
                .filter(|(_, finding)| {
                    finding.smell_id == smell_id
                        && source_files.is_none_or(|files| finding_in_source_files(finding, files))
                })
                .collect();
            let blocking_findings = matched_findings
                .iter()
                .filter(|(_, finding)| finding.blocking)
                .count();
            let ignored_findings = matched_findings
                .iter()
                .filter(|(_, finding)| ignored_status(&finding.status))
                .count();
            let review_signals = matched_findings
                .iter()
                .filter(|(_, finding)| {
                    matches!(finding.status.as_str(), "indicator" | "reported_by_role")
                })
                .count();
            let status = smell_state(&SmellStateInputs {
                applicable: applicability == "applicable",
                incomplete: !incomplete_rule_ids.is_empty(),
                blocking_findings,
                ignored_findings,
                review_signals,
                measured: !measured_rule_ids.is_empty(),
                pending: !pending_rule_ids.is_empty(),
                excluded: !excluded_rule_ids.is_empty(),
            });
            let affected_files: BTreeSet<_> = matched_findings
                .iter()
                .flat_map(|(_, finding)| {
                    std::iter::once(finding.location.path.as_str())
                        .chain(
                            finding
                                .related_locations
                                .iter()
                                .map(|location| location.path.as_str()),
                        )
                        .filter(|path| path_in_source_files(path, source_files))
                })
                .collect();
            let mut affected_symbols = BTreeSet::new();
            for (_, finding) in &matched_findings {
                if path_in_source_files(&finding.location.path, source_files) {
                    affected_symbols.insert(finding.symbol.as_str());
                }
                for (symbol, location) in finding
                    .related_symbols
                    .iter()
                    .zip(&finding.related_locations)
                {
                    if path_in_source_files(&location.path, source_files) {
                        affected_symbols.insert(symbol.as_str());
                    }
                }
            }
            let matched_rule_ids: BTreeSet<_> = matched_findings
                .iter()
                .map(|(_, finding)| finding.rule_id.clone())
                .collect();
            SmellResult {
                smell_id: smell_id.to_string(),
                smell: coverage_text(smell, "smell").to_string(),
                category: coverage_text(smell, "category").to_string(),
                reference_url: coverage_text(smell, "reference_url").to_string(),
                reference_check: ReferenceCheck {
                    required: true,
                    non_negotiable: true,
                    action: REFERENCE_RESEARCH_ACTION,
                    required_before: REFERENCE_RESEARCH_REQUIRED_BEFORE,
                    unavailable_action: REFERENCE_RESEARCH_UNAVAILABLE_ACTION,
                },
                applicability: applicability.to_string(),
                state: status.state,
                interpretation: status.state.interpretation(),
                coverage_status: status.coverage,
                evaluated_measurements: indexed_measurements.len(),
                matched_findings: matched_findings.len(),
                blocking_findings,
                ignored_findings,
                review_signals,
                within_pattern_limits: indexed_measurements.len() - matched_findings.len(),
                affected_files: affected_files.len(),
                affected_symbols: affected_symbols.len(),
                measured_rule_ids,
                matched_rule_ids: matched_rule_ids.into_iter().collect(),
                rule_status: RuleStatusIds {
                    pending_rule_ids,
                    disabled_rule_ids,
                    excluded_rule_ids,
                    incomplete_rule_ids,
                },
                matched_finding_indices: matched_findings.iter().map(|(index, _)| *index).collect(),
            }
        })
        .collect()
}

impl Report {
    pub(crate) fn attach_sources(&mut self, files: &BTreeMap<String, String>) {
        const MAX_RELATED_EXCERPTS: usize = 5;
        for finding in &mut self.findings {
            if !finding.evaluation.matched {
                continue;
            }
            finding.source_excerpt = source_excerpt(files, &finding.location);
            finding.related_source_excerpts = finding
                .related_locations
                .iter()
                .take(MAX_RELATED_EXCERPTS)
                .filter_map(|location| source_excerpt(files, location))
                .collect();
            finding.omitted_related_excerpts = finding
                .related_locations
                .len()
                .saturating_sub(finding.related_source_excerpts.len());
        }
    }
    pub(crate) fn exit(&self) -> u8 {
        if self.errors.is_empty() {
            u8::from(
                self.findings.iter().any(|f| f.blocking)
                    || ratchet_guardrail_blocked(self.ratchet.as_ref()),
            )
        } else {
            2
        }
    }
}

pub(crate) fn write_finding_log(
    report: &Report,
    output: impl std::io::Write,
) -> std::io::Result<()> {
    table::write_finding_log(report, output)
}

/// The first `limit` errors and blocking findings, formatted as Issue Index lines.
pub(crate) fn top_issues(report: &Report, limit: usize) -> Vec<String> {
    table::top_issues(report, limit)
}

pub(crate) fn ratchet_summary_note(report: &Report) -> String {
    table::ratchet_summary_note(report.ratchet.as_ref())
}

#[cfg(test)]
mod tests {
    use super::{
        FindingRelations, Location, Report, SmellState, human_value, ignored_status,
        implementation_summary,
        model::{CoverageStatus, RuleStatusIds, SmellResult, SmellStateInputs},
        normalized_measurement_evidence, ratchet_guardrail_blocked, report_limitations,
        report_verdict, smell_state, sole_implementation_is_repository, write_finding_log,
    };
    use crate::core::model::{History, Implementation};
    use serde_json::json;

    #[test]
    fn human_values_read_as_prose_rather_than_json() {
        assert_eq!(human_value(&json!(42)), "42");
        assert_eq!(human_value(&json!("match")), "match");
        assert_eq!(
            human_value(&json!({"numerator": 1, "denominator": 3})),
            "0.33"
        );
        assert_eq!(
            human_value(&json!({"intersection": 41, "union": 50, "tokens": 120})),
            "82% (41/50), tokens 120"
        );
        assert_eq!(
            human_value(&json!({"minimum_similarity_basis_points": 8200, "minimum_tokens": 20})),
            "minimum similarity 82%, minimum tokens 20"
        );
        assert_eq!(
            human_value(&json!({"maximum_use_percent": 25})),
            "maximum use 25%"
        );
    }

    #[test]
    fn typed_result_states_match_the_report_schema_spellings() {
        let states = [
            SmellState::BlockingMatch,
            SmellState::ReviewMatch,
            SmellState::CheckedNoMatchInMeasuredScope,
            SmellState::Pending,
            SmellState::Excluded,
            SmellState::Disabled,
            SmellState::NotApplicable,
            SmellState::Error,
        ];
        for state in states {
            assert_eq!(
                serde_json::to_string(&state).unwrap(),
                format!("\"{}\"", state.as_str())
            );
            assert!(!state.interpretation().is_empty());
        }

        let coverage = [
            CoverageStatus::MeasuredWithPendingRules,
            CoverageStatus::MeasuredDefinedScope,
            CoverageStatus::Pending,
            CoverageStatus::Excluded,
            CoverageStatus::Disabled,
            CoverageStatus::NotApplicable,
            CoverageStatus::Incomplete,
        ];
        for status in coverage {
            assert_eq!(
                serde_json::to_string(&status).unwrap(),
                format!("\"{}\"", status.as_str())
            );
        }
        assert_eq!(
            report_verdict(true, 1, 1, 1, None),
            "incomplete_due_to_errors"
        );
        let suppression_blocked = crate::core::ratchet::RatchetSummary {
            reference_ref: "HEAD".into(),
            reference_commit: "0".repeat(40),
            reference_blockers: 1,
            candidate_blockers: 0,
            regressed_blockers: 0,
            legacy_within_envelope: 0,
            reference_review: 0,
            reference_comparable_review: 0,
            legacy_review: 0,
            legacy_review_keys: std::collections::BTreeSet::new(),
            burndown_delta: -1,
            reference_suppressions: 0,
            candidate_suppressions: 1,
            new_suppressions: 1,
            suppression_guardrail_triggered: true,
            policy_changed: false,
            policy_weakened_rules: vec![],
        };
        assert!(ratchet_guardrail_blocked(Some(&suppression_blocked)));
        assert_eq!(
            report_verdict(false, 0, 0, 1, Some(&suppression_blocked)),
            "blocked_by_suppression_growth"
        );

        let mut policy_blocked = suppression_blocked;
        policy_blocked.suppression_guardrail_triggered = false;
        policy_blocked.policy_weakened_rules = vec!["rust.function_lines".into()];
        assert!(ratchet_guardrail_blocked(Some(&policy_blocked)));
        assert_eq!(
            report_verdict(false, 0, 0, 0, Some(&policy_blocked)),
            "blocked_by_policy_weakening"
        );

        let mut clean_ratchet = policy_blocked;
        clean_ratchet.policy_weakened_rules.clear();
        assert!(!ratchet_guardrail_blocked(Some(&clean_ratchet)));
        assert_eq!(
            report_verdict(false, 0, 0, 0, Some(&clean_ratchet)),
            "required_checks_passed"
        );
    }

    #[test]
    fn smell_state_precedence_preserves_fail_closed_reporting() {
        let cases = [
            (
                (false, true, 1, 1, 1, true, true, true),
                SmellState::NotApplicable,
                CoverageStatus::NotApplicable,
            ),
            (
                (true, true, 1, 1, 1, true, true, true),
                SmellState::Error,
                CoverageStatus::Incomplete,
            ),
            (
                (true, false, 1, 1, 1, true, true, false),
                SmellState::BlockingMatch,
                CoverageStatus::MeasuredWithPendingRules,
            ),
            (
                (true, false, 0, 0, 1, true, false, false),
                SmellState::ReviewMatch,
                CoverageStatus::MeasuredDefinedScope,
            ),
            (
                (true, false, 0, 1, 0, true, false, false),
                SmellState::IgnoredMatch,
                CoverageStatus::MeasuredDefinedScope,
            ),
            (
                (true, false, 0, 0, 0, true, false, false),
                SmellState::CheckedNoMatchInMeasuredScope,
                CoverageStatus::MeasuredDefinedScope,
            ),
            (
                (true, false, 0, 0, 0, false, true, true),
                SmellState::Pending,
                CoverageStatus::Pending,
            ),
            (
                (true, false, 0, 0, 0, false, false, true),
                SmellState::Excluded,
                CoverageStatus::Excluded,
            ),
            (
                (true, false, 0, 0, 0, false, false, false),
                SmellState::Disabled,
                CoverageStatus::Disabled,
            ),
        ];

        for (inputs, expected_state, expected_coverage) in cases {
            let (applicable, incomplete, blocking, ignored, review, measured, pending, excluded) =
                inputs;
            let actual = smell_state(&SmellStateInputs {
                applicable,
                incomplete,
                blocking_findings: blocking,
                ignored_findings: ignored,
                review_signals: review,
                measured,
                pending,
                excluded,
            });
            assert_eq!(actual.state, expected_state);
            assert_eq!(actual.coverage.as_str(), expected_coverage.as_str());
        }
    }

    #[test]
    fn global_error_scope_does_not_depend_on_display_text() {
        let registry = crate::policy::registry("rust-v1").unwrap();
        let policy =
            crate::policy::parse(include_str!("../examples/quality-policy.json"), &registry)
                .unwrap();
        let mut report = Report::new(
            &registry,
            &policy,
            "working_tree",
            &[],
            &History {
                available: true,
                shallow: false,
                commits: Vec::new(),
            },
        );
        report.error("rule this is still a global failure");
        report.finish();

        for smell in &report.coverage {
            for rule in smell["rules"].as_array().unwrap() {
                if rule["selected"] == true {
                    assert_eq!(rule["measurement_status"], "incomplete_scan");
                }
            }
        }
    }

    #[test]
    fn finding_log_keeps_error_metadata_paired_while_json_errors_stay_strings() {
        let registry = crate::policy::registry("rust-v1").unwrap();
        let policy =
            crate::policy::parse(include_str!("../examples/quality-policy.json"), &registry)
                .unwrap();
        let mut report = Report::new(
            &registry,
            &policy,
            "working_tree",
            &[],
            &History {
                available: true,
                shallow: false,
                commits: Vec::new(),
            },
        );
        report.error_at(
            "a failure",
            Location {
                path: "src/lib.rs".into(),
                line: 4,
                column: 2,
            },
        );
        // The parse error already names the failure the rule repeats; another
        // rule's distinct failure is still reported.
        report.rule_error("rust.function_lines", "a failure");
        report.rule_error("rust.function_arguments", "z failure");
        report.finish();

        let serialized = serde_json::to_value(&report).unwrap();
        assert_eq!(
            serialized["errors"],
            json!(["a failure", "rule rust.function_arguments: z failure"])
        );

        let mut log = Vec::new();
        write_finding_log(&report, &mut log).unwrap();
        let log = String::from_utf8(log).unwrap();
        assert!(log.contains("E000001 | scanner_error | scanner | src/lib.rs:4:2 | detail line "));
        assert!(
            log.contains("E000002 | scanner_error | rust.function_arguments | - | detail line ")
        );
    }

    #[test]
    fn limitations_disclose_language_parser_and_history_boundaries() {
        let available = History {
            available: true,
            ..History::default()
        };
        let rust = report_limitations("rust", &available);
        assert!(
            rust.contains(&"cfg_is_not_evaluated_and_macro_expansions_are_not_inspected".into())
        );
        assert!(!rust.contains(&"git_history_unavailable_history_rules_are_incomplete".into()));

        let typescript = report_limitations("typescript", &History::default());
        assert!(typescript.contains(
            &"typeof_import_generic_call_arguments_use_a_position_preserving_parser_compatibility_reparse".into()
        ));
        assert!(
            typescript.contains(&"git_history_unavailable_history_rules_are_incomplete".into())
        );

        assert!(
            !typescript
                .contains(&"git_history_truncated_by_shallow_clone_fetch_full_history".into())
        );
        let shallow = report_limitations(
            "typescript",
            &History {
                shallow: true,
                ..History::default()
            },
        );
        assert!(shallow.contains(&"git_history_unavailable_history_rules_are_incomplete".into()));
        assert!(
            shallow.contains(&"git_history_truncated_by_shallow_clone_fetch_full_history".into())
        );

        let python = report_limitations("python", &available);
        assert!(
            !python
                .iter()
                .any(|limitation| limitation.contains("cfg_is_not_evaluated"))
        );
        assert!(
            !python
                .iter()
                .any(|limitation| limitation.contains("typeof_import"))
        );
        assert!(python.contains(&"syntax_matches_are_not_confirmed_design_defects".into()));
    }

    #[test]
    fn normalized_measurements_deduplicate_providers_and_remove_finding_only_fields() {
        let evidence = json!({
            "provider": {"name": "fixture", "version": "1"},
            "complete": true,
            "measurements": {"count": 2},
            "detail": "kept"
        });
        let mut providers = Vec::new();
        let first = normalized_measurement_evidence(&evidence, &mut providers);
        let second = normalized_measurement_evidence(&evidence, &mut providers);
        assert_eq!(providers.len(), 1);
        assert_eq!(first.get(), second.get());
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(first.get()).unwrap(),
            json!({"provider_ref": 0, "detail": "kept"})
        );

        let other = json!({"provider": {"name": "other", "version": "1"}});
        let normalized = normalized_measurement_evidence(&other, &mut providers);
        assert_eq!(providers.len(), 2);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(normalized.get()).unwrap(),
            json!({"provider_ref": 1})
        );
    }

    fn smell_result(id: &str, state: SmellState) -> SmellResult {
        SmellResult {
            smell_id: id.into(),
            smell: id.into(),
            category: "test".into(),
            reference_url: "https://example.com".into(),
            reference_check: super::ReferenceCheck {
                required: true,
                non_negotiable: true,
                action: "review",
                required_before: "change",
                unavailable_action: "stop",
            },
            applicability: "applicable".into(),
            state,
            interpretation: state.interpretation(),
            coverage_status: CoverageStatus::MeasuredDefinedScope,
            evaluated_measurements: 1,
            matched_findings: usize::from(matches!(
                state,
                SmellState::BlockingMatch | SmellState::IgnoredMatch | SmellState::ReviewMatch
            )),
            blocking_findings: usize::from(state == SmellState::BlockingMatch),
            ignored_findings: usize::from(state == SmellState::IgnoredMatch),
            review_signals: usize::from(state == SmellState::ReviewMatch),
            within_pattern_limits: 0,
            affected_files: 0,
            affected_symbols: 0,
            measured_rule_ids: vec![format!("test.{id}")],
            matched_rule_ids: Vec::new(),
            rule_status: RuleStatusIds {
                pending_rule_ids: Vec::new(),
                disabled_rule_ids: Vec::new(),
                excluded_rule_ids: Vec::new(),
                incomplete_rule_ids: Vec::new(),
            },
            matched_finding_indices: Vec::new(),
        }
    }

    #[test]
    fn implementation_summary_counts_states_and_uses_fail_closed_precedence() {
        let states = [
            ("blocked", SmellState::BlockingMatch),
            ("ignored", SmellState::IgnoredMatch),
            ("review", SmellState::ReviewMatch),
            ("error", SmellState::Error),
            ("clean", SmellState::CheckedNoMatchInMeasuredScope),
        ];
        let results = states
            .into_iter()
            .map(|(id, state)| smell_result(id, state))
            .collect::<Vec<_>>();
        let summary = implementation_summary(&results);
        assert_eq!(summary.verdict, "incomplete_due_to_errors");
        assert_eq!(summary.total_smell_patterns, 5);
        assert_eq!(summary.matched_smell_patterns, 3);
        assert_eq!(summary.blocking_smell_patterns, 1);
        assert_eq!(summary.ignored_smell_patterns, 1);
        assert_eq!(summary.review_smell_patterns, 1);
        assert_eq!(summary.error_smell_patterns, 1);
        assert_eq!(
            summary.matched_smell_ids,
            vec!["blocked".to_string(), "ignored".into(), "review".into()]
        );

        for (state, verdict) in [
            (SmellState::BlockingMatch, "blocked_by_required_patterns"),
            (
                SmellState::ReviewMatch,
                "required_checks_passed_with_review_signals",
            ),
            (SmellState::IgnoredMatch, "passed_with_ignored_findings"),
            (
                SmellState::CheckedNoMatchInMeasuredScope,
                "required_checks_passed",
            ),
        ] {
            assert_eq!(
                implementation_summary(&[smell_result("one", state)]).verdict,
                verdict
            );
        }
    }

    #[test]
    fn repository_implementation_identity_requires_one_exact_file_set() {
        let implementation = |files: &[&str]| Implementation {
            id: "repository".into(),
            root: Some(".".into()),
            ownership: "manifest",
            implementation_types: Vec::new(),
            runtime_types: Vec::new(),
            runtime_manifests: Vec::new(),
            source_files: files.iter().map(|path| (*path).into()).collect(),
        };
        let scanned = vec!["src/lib.rs".into(), "src/other.rs".into()];
        assert!(sole_implementation_is_repository(
            &[implementation(&["src/lib.rs", "src/other.rs"])],
            &scanned
        ));
        assert!(!sole_implementation_is_repository(
            &[implementation(&["src/lib.rs"])],
            &scanned
        ));
        assert!(!sole_implementation_is_repository(
            &[
                implementation(&["src/lib.rs"]),
                implementation(&["src/other.rs"]),
            ],
            &scanned
        ));
    }

    #[test]
    fn finish_distinguishes_clean_verdicts_and_unmatched_measurements() {
        let registry = crate::policy::registry("rust-v1").unwrap();
        let policy =
            crate::policy::parse(include_str!("../examples/quality-policy.json"), &registry)
                .unwrap();
        let mut clean = Report::new(&registry, &policy, "working_tree", &[], &History::default());
        clean.finish();
        assert_eq!(clean.summary.verdict, "required_checks_passed");

        let mut measured =
            Report::new(&registry, &policy, "working_tree", &[], &History::default());
        let location = Location {
            path: "src/lib.rs".into(),
            line: 1,
            column: 1,
        };
        for (symbol, matched) in [("within-one", false), ("within-two", false), ("over", true)] {
            measured.finding(
                &policy,
                "rust.function_lines",
                symbol,
                &location,
                "lines",
                json!(if matched { 3 } else { 1 }),
                ">",
                json!(2),
                matched,
                json!({}),
            );
        }
        measured.finish();
        assert_eq!(measured.summary.total_measurements, 3);
        assert_eq!(measured.summary.within_pattern_limits, 2);
        let measured_smell = measured
            .smell_results
            .iter()
            .find(|result| {
                result
                    .measured_rule_ids
                    .contains(&"rust.function_lines".to_string())
            })
            .unwrap();
        assert_eq!(measured_smell.evaluated_measurements, 3);
        assert_eq!(measured_smell.matched_findings, 1);
        assert_eq!(measured_smell.within_pattern_limits, 2);
        assert!(measured.smell_results.iter().any(|result| {
            result.measured_rule_ids.is_empty()
                && result.evaluated_measurements == 0
                && result.matched_findings == 0
        }));

        assert!(ignored_status("ignored_match"));
        assert!(!ignored_status("violation"));
        assert!(!ignored_status("indicator"));
    }

    #[test]
    fn report_error_and_source_membership_contracts_are_observable() {
        let registry = crate::policy::registry("rust-v1").unwrap();
        let policy =
            crate::policy::parse(include_str!("../examples/quality-policy.json"), &registry)
                .unwrap();
        let mut report = Report::new(&registry, &policy, "working_tree", &[], &History::default());
        assert!(!report.has_errors());
        report.error("broken input");
        assert!(report.has_errors());

        let primary = Location {
            path: "src/primary.rs".into(),
            line: 1,
            column: 1,
        };
        let related = Location {
            path: "src/related.rs".into(),
            line: 2,
            column: 1,
        };
        report.finding_with_relations(
            &policy,
            "rust.function_lines",
            "work",
            &primary,
            "lines",
            json!(20),
            ">",
            json!(10),
            true,
            FindingRelations {
                evidence: json!({}),
                symbols: vec!["related".into()],
                locations: vec![related],
            },
        );
        assert!(super::finding_in_source_files(
            &report.findings[0],
            &["src/related.rs".into()]
        ));
        assert!(super::finding_in_source_files(
            &report.findings[0],
            &["src/primary.rs".into()]
        ));
        assert!(!super::finding_in_source_files(
            &report.findings[0],
            &["src/other.rs".into()]
        ));
        assert!(super::measurement_in_source_files(
            &report.measurements[0],
            &["src/primary.rs".into()]
        ));
        assert!(!super::measurement_in_source_files(
            &report.measurements[0],
            &["src/other.rs".into()]
        ));
        assert!(super::path_in_source_files("src/primary.rs", None));
        assert!(super::path_in_source_files(
            "src/primary.rs",
            Some(&["src/primary.rs".into()])
        ));
        assert!(!super::path_in_source_files(
            "src/primary.rs",
            Some(&["src/other.rs".into()])
        ));
    }
}
