//! `smells policy upgrade`: moves a policy to the running scanner's rule
//! contracts while keeping the team's choices. Each drifted rule takes the
//! bundled version; its mode and the values of parameters that still exist are
//! kept, new parameters take the bundled default, and removed ones are dropped.
//! Rules the pack added are selected with the starter policy's mode and
//! defaults; rules it no longer has are removed. Only the changed values are
//! rewritten, so the rest of the file, its order and its formatting stay as
//! they were. The result must pass full policy validation before it is
//! written; otherwise nothing changes.

use crate::policy::{self, Mode, Registry, Rule, SelectionOptions};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{collections::BTreeMap, fmt::Write as _, fs, path::Path};

/// The policy text after the upgrade and one line per change.
#[derive(Debug)]
pub(crate) struct Upgrade {
    pub text: String,
    pub changes: Vec<String>,
    /// Rules whose kept mode is weaker than the current starter's, as
    /// `rule (mode)`. Informational: the upgrade never changes a team's mode.
    pub weaker_than_starter: Vec<String>,
}

/// Only the mode of a policy entry, whatever version its parameters follow.
#[derive(Deserialize)]
struct EntryMode {
    mode: Mode,
}

#[derive(Deserialize)]
struct RawPolicy<'a> {
    rule_pack: String,
    #[serde(borrow)]
    scanner_version: &'a RawValue,
    #[serde(borrow)]
    rules: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSelection {
    version: u32,
    mode: Mode,
    parameters: BTreeMap<String, u64>,
}

/// A rule entry in the order policies write it.
#[derive(Serialize)]
struct Entry<'a> {
    version: u32,
    mode: Mode,
    parameters: &'a BTreeMap<String, u64>,
}

/// One text replacement at a byte range of the policy.
struct Edit {
    start: usize,
    end: usize,
    text: String,
}

/// Upgrades the policy file in place, or only reports with `dry_run`.
pub(crate) fn run(policy_path: &Path, dry_run: bool) -> Result<u8, String> {
    let text = fs::read_to_string(policy_path)
        .map_err(|error| format!("cannot read {}: {error}", policy_path.display()))?;
    let upgrade = upgrade(&text)?;
    let shown = policy_path.display();
    if upgrade.changes.is_empty() {
        println!("✓ {shown} already matches the bundled rule contracts; nothing to upgrade");
        print_weaker_than_starter_note(&upgrade.weaker_than_starter);
        return Ok(0);
    }
    let verb = if dry_run { "Would upgrade" } else { "Upgraded" };
    println!("{verb} {shown} ({} change(s)):", upgrade.changes.len());
    for change in &upgrade.changes {
        println!("  - {change}");
    }
    print_weaker_than_starter_note(&upgrade.weaker_than_starter);
    if dry_run {
        println!("Run `smells policy upgrade` without --dry-run to write these changes.");
        return Ok(1);
    }
    fs::write(policy_path, &upgrade.text)
        .map_err(|error| format!("cannot write {shown}: {error}"))?;
    println!("Modes and parameter values you set were kept. Review the diff, then commit it.");
    Ok(0)
}

/// Informational only: names kept rules the current starter makes `required`.
fn print_weaker_than_starter_note(rules: &[String]) {
    if let Some(note) = weaker_than_starter_note(rules) {
        println!("{note}");
    }
}

fn weaker_than_starter_note(rules: &[String]) -> Option<String> {
    (!rules.is_empty()).then(|| {
        format!(
            "Note: the current starter policy makes these rules `required`; your policy keeps the mode you chose: {}. Set them to \"required\" to block on them; the upgrade never changes a mode.",
            rules.join(", ")
        )
    })
}

pub(crate) fn upgrade(text: &str) -> Result<Upgrade, String> {
    let raw: RawPolicy<'_> =
        serde_json::from_str(text).map_err(|error| format!("invalid policy: {error}"))?;
    let registry = policy::registry(&raw.rule_pack)?;
    let starter = starter_selections(&registry.rule_pack)?;
    let entries: BTreeMap<String, &RawValue> = serde_json::from_str(raw.rules.get())
        .map_err(|error| format!("invalid policy rules: {error}"))?;
    let mut changes = Vec::new();
    let edits = rule_edits(text, &raw, &registry, &entries, &mut changes)?;
    let missing = missing_rules(&registry, &entries, &starter, &mut changes)?;
    let upgraded = finish(apply(text, edits), &missing, &registry)?;
    Ok(Upgrade {
        text: upgraded,
        changes,
        weaker_than_starter: weaker_than_starter(&registry, &entries, &starter),
    })
}

/// Kept rules the current starter makes `required` while the policy does not.
fn weaker_than_starter(
    registry: &Registry,
    entries: &BTreeMap<String, &RawValue>,
    starter: &BTreeMap<String, RawSelection>,
) -> Vec<String> {
    registry
        .rules
        .iter()
        .filter(|rule| {
            starter
                .get(&rule.id)
                .is_some_and(|s| s.mode == Mode::Required)
        })
        .filter_map(|rule| {
            let entry = serde_json::from_str::<EntryMode>(entries.get(&rule.id)?.get()).ok()?;
            (entry.mode != Mode::Required)
                .then(|| format!("{} ({})", rule.id, mode_name(entry.mode)))
        })
        .collect()
}

/// Every in-place edit: the scanner pin, drifted rules and removed rules.
fn rule_edits(
    text: &str,
    raw: &RawPolicy<'_>,
    registry: &Registry,
    entries: &BTreeMap<String, &RawValue>,
    changes: &mut Vec<String>,
) -> Result<Vec<Edit>, String> {
    let mut edits = Vec::new();
    scanner_version_edit(text, raw.scanner_version, &mut edits, changes)?;
    drifted_rule_edits(text, registry, entries, &mut edits, changes)?;
    removed_rule_edits(text, raw, registry, entries, &mut edits, changes)?;
    Ok(edits)
}

/// Adds the missing rules and validates the result before it may be written.
fn finish(
    edited: String,
    missing: &[(String, RawSelection)],
    registry: &Registry,
) -> Result<String, String> {
    let upgraded = if missing.is_empty() {
        edited
    } else {
        insert(&edited, missing)?
    };
    policy::parse_with_selection(&upgraded, registry, &SelectionOptions::default())
        .map_err(|error| format!("cannot upgrade the policy automatically: {error}"))?;
    Ok(upgraded)
}

/// Pins the policy to the running scanner version.
fn scanner_version_edit(
    text: &str,
    value: &RawValue,
    edits: &mut Vec<Edit>,
    changes: &mut Vec<String>,
) -> Result<(), String> {
    let current = env!("CARGO_PKG_VERSION");
    let pinned: String = serde_json::from_str(value.get())
        .map_err(|error| format!("invalid policy scanner_version: {error}"))?;
    if pinned != current {
        edits.push(replace(text, value, format!("\"{current}\"")));
        changes.push(format!("scanner_version {pinned} -> {current}"));
    }
    Ok(())
}

/// Moves each selected rule whose contract drifted to the bundled one.
fn drifted_rule_edits(
    text: &str,
    registry: &Registry,
    entries: &BTreeMap<String, &RawValue>,
    edits: &mut Vec<Edit>,
    changes: &mut Vec<String>,
) -> Result<(), String> {
    for rule in &registry.rules {
        let Some(value) = entries.get(&rule.id) else {
            continue;
        };
        let selection: RawSelection = serde_json::from_str(value.get())
            .map_err(|error| format!("invalid policy rule {}: {error}", rule.id))?;
        if let Some((entry, change)) = upgraded_entry(rule, &selection) {
            edits.push(replace(text, value, render(text, value, &entry)?));
            changes.push(change);
        }
    }
    Ok(())
}

/// Removes selections of rules the pack no longer registers.
fn removed_rule_edits(
    text: &str,
    raw: &RawPolicy<'_>,
    registry: &Registry,
    entries: &BTreeMap<String, &RawValue>,
    edits: &mut Vec<Edit>,
    changes: &mut Vec<String>,
) -> Result<(), String> {
    for (id, value) in entries {
        if !registry.rules.iter().any(|rule| &rule.id == id) {
            edits.push(removal(text, raw.rules, id, value)?);
            changes.push(format!("{id}: removed (not in {})", registry.rule_pack));
        }
    }
    Ok(())
}

/// The bundled contract for a drifted rule, keeping the policy's mode and the
/// values of parameters that still exist, with a description of the change.
fn upgraded_entry(rule: &Rule, selection: &RawSelection) -> Option<(RawSelection, String)> {
    let same_keys = selection.parameters.keys().eq(rule.parameters.keys());
    if selection.version == rule.version && same_keys {
        return None;
    }
    let mut notes = vec![format!(
        "{}: v{} -> v{}",
        rule.id, selection.version, rule.version
    )];
    let mut parameters = BTreeMap::new();
    for (name, default) in &rule.parameters {
        let value = selection.parameters.get(name).copied().unwrap_or_else(|| {
            notes.push(format!("added parameter {name} = {default}"));
            *default
        });
        parameters.insert(name.clone(), value);
    }
    for name in selection.parameters.keys() {
        if !rule.parameters.contains_key(name) {
            notes.push(format!("dropped parameter {name}"));
        }
    }
    let entry = RawSelection {
        version: rule.version,
        mode: selection.mode,
        parameters,
    };
    Some((entry, notes.join(", ")))
}

/// Registered rules the policy does not select, with the starter policy's
/// mode and parameters.
fn missing_rules(
    registry: &Registry,
    entries: &BTreeMap<String, &RawValue>,
    starter: &BTreeMap<String, RawSelection>,
    changes: &mut Vec<String>,
) -> Result<Vec<(String, RawSelection)>, String> {
    let mut missing = Vec::new();
    for rule in &registry.rules {
        if entries.contains_key(&rule.id) {
            continue;
        }
        let selection = starter
            .get(&rule.id)
            .ok_or_else(|| format!("starter policy does not select {}", rule.id))?;
        changes.push(format!(
            "{}: added with the starter mode ({})",
            rule.id,
            mode_name(selection.mode)
        ));
        missing.push((
            rule.id.clone(),
            RawSelection {
                version: rule.version,
                mode: selection.mode,
                parameters: selection.parameters.clone(),
            },
        ));
    }
    Ok(missing)
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Required => "required",
        Mode::Report => "report",
        Mode::Off => "off",
    }
}

fn starter_selections(rule_pack: &str) -> Result<BTreeMap<String, RawSelection>, String> {
    #[derive(Deserialize)]
    struct Starter {
        rules: BTreeMap<String, RawSelection>,
    }
    let (_, text) = crate::doctor::starter_policy_by_pack(rule_pack)
        .ok_or_else(|| format!("no starter policy for {rule_pack}"))?;
    serde_json::from_str::<Starter>(text)
        .map(|starter| starter.rules)
        .map_err(|error| format!("invalid embedded starter policy: {error}"))
}

/// Byte offset of `part`, a slice borrowed from `text`.
fn offset(text: &str, part: &str) -> usize {
    part.as_ptr() as usize - text.as_ptr() as usize
}

fn replace(text: &str, value: &RawValue, replacement: String) -> Edit {
    let start = offset(text, value.get());
    Edit {
        start,
        end: start + value.get().len(),
        text: replacement,
    }
}

/// Renders an entry in the style of the one it replaces: one line when that
/// entry was on one line, otherwise indented to match its key.
fn render(text: &str, value: &RawValue, selection: &RawSelection) -> Result<String, String> {
    let entry = Entry {
        version: selection.version,
        mode: selection.mode,
        parameters: &selection.parameters,
    };
    if !value.get().contains('\n') {
        return serde_json::to_string(&entry).map_err(|error| error.to_string());
    }
    let start = offset(text, value.get());
    let line_start = text[..start].rfind('\n').map_or(0, |index| index + 1);
    let indent = leading_whitespace(&text[line_start..start]);
    pretty(&entry, indent)
}

fn pretty(entry: &Entry<'_>, indent: &str) -> Result<String, String> {
    let rendered = serde_json::to_string_pretty(entry).map_err(|error| error.to_string())?;
    Ok(rendered.replace('\n', &format!("\n{indent}")))
}

fn leading_whitespace(line: &str) -> &str {
    let end = line
        .find(|character: char| !character.is_whitespace())
        .unwrap_or(line.len());
    &line[..end]
}

/// Removes `"id": value` and the comma that joins it to its neighbour.
fn removal(text: &str, rules: &RawValue, id: &str, value: &RawValue) -> Result<Edit, String> {
    let rules_start = offset(text, rules.get());
    let value_start = offset(text, value.get());
    let value_end = value_start + value.get().len();
    let key_start = text[rules_start..value_start]
        .rfind(&format!("\"{id}\""))
        .map(|index| rules_start + index)
        .ok_or_else(|| format!("cannot locate policy rule {id}"))?;
    let after = &text[value_end..];
    let next = after.trim_start();
    if let Some(rest) = next.strip_prefix(',') {
        let end = text.len() - rest.trim_start().len();
        return Ok(Edit {
            start: key_start,
            end,
            text: String::new(),
        });
    }
    let before = text[..key_start].trim_end();
    let start = if before.ends_with(',') {
        before.len() - 1
    } else {
        key_start
    };
    Ok(Edit {
        start,
        end: value_end,
        text: String::new(),
    })
}

fn apply(text: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|edit| std::cmp::Reverse(edit.start));
    let mut upgraded = text.to_string();
    for edit in edits {
        upgraded.replace_range(edit.start..edit.end, &edit.text);
    }
    upgraded
}

/// Appends rule entries at the end of the `rules` object, in the style of its
/// entries.
fn insert(text: &str, missing: &[(String, RawSelection)]) -> Result<String, String> {
    let raw: RawPolicy<'_> =
        serde_json::from_str(text).map_err(|error| format!("invalid policy: {error}"))?;
    let rules = raw.rules.get();
    let rules_start = offset(text, rules);
    let close = rules_start + rules.len() - 1;
    let body = text[rules_start + 1..close].trim_end();
    let anchor = rules_start + 1 + body.len();
    let (indent, one_line) = entry_style(text, rules_start + 1, anchor);
    let mut added = String::new();
    for (index, (id, selection)) in missing.iter().enumerate() {
        let entry = Entry {
            version: selection.version,
            mode: selection.mode,
            parameters: &selection.parameters,
        };
        let value = if one_line {
            serde_json::to_string(&entry).map_err(|error| error.to_string())?
        } else {
            pretty(&entry, &indent)?
        };
        let comma = if body.is_empty() && index == 0 {
            ""
        } else {
            ","
        };
        let _ = write!(added, "{comma}\n{indent}\"{id}\": {value}");
    }
    let mut upgraded = text.to_string();
    upgraded.insert_str(anchor, &added);
    Ok(upgraded)
}

/// The indentation of the first rule key in the `rules` body and whether its
/// value fits on that line; the first key is always a rule, never a nested
/// parameter. An empty object takes four spaces and one-line entries.
fn entry_style(text: &str, body_start: usize, anchor: usize) -> (String, bool) {
    let body = &text[body_start..anchor];
    let Some(first) = body.lines().find(|line| !line.trim().is_empty()) else {
        return ("    ".into(), true);
    };
    let line = first.trim_end();
    let one_line = line.ends_with('}') || line.ends_with("},");
    (leading_whitespace(first).to_string(), one_line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const COMPACT: &str = include_str!("../examples/quality-policy.json");
    const PRETTY: &str = include_str!("../examples/python-quality-policy.json");

    fn with(text: &str, from: &str, to: &str) -> String {
        assert!(text.contains(from), "{from}");
        text.replacen(from, to, 1)
    }

    #[test]
    fn current_policy_needs_no_upgrade() {
        let upgrade = upgrade(COMPACT).unwrap();
        assert!(upgrade.changes.is_empty());
        assert_eq!(upgrade.text, COMPACT);
        assert!(super::upgrade(PRETTY).unwrap().changes.is_empty());
    }

    #[test]
    fn rules_kept_weaker_than_the_starter_are_noted_but_unchanged() {
        assert!(upgrade(COMPACT).unwrap().weaker_than_starter.is_empty());
        let relaxed = with(
            COMPACT,
            "\"rust.duplicate_functions\": {\"version\":1,\"mode\":\"required\"",
            "\"rust.duplicate_functions\": {\"version\":1,\"mode\":\"report\"",
        );
        let relaxed = with(
            &relaxed,
            &format!("\"scanner_version\": \"{}\"", env!("CARGO_PKG_VERSION")),
            "\"scanner_version\": \"0.6.0\"",
        );
        let upgrade = upgrade(&relaxed).unwrap();
        assert_eq!(
            upgrade.weaker_than_starter,
            vec!["rust.duplicate_functions (report)".to_string()]
        );
        assert!(
            upgrade
                .text
                .contains("\"rust.duplicate_functions\": {\"version\":1,\"mode\":\"report\"")
        );
    }

    #[test]
    fn drifted_rules_take_the_bundled_version_and_keep_team_choices() {
        let stale = with(
            COMPACT,
            "\"rust.divergent_change\": {\"version\":3,\"mode\":\"report\",\"parameters\":{\"minimum_changes\":3,\"minimum_responsibilities\":3}}",
            "\"rust.divergent_change\": {\"version\":2,\"mode\":\"required\",\"parameters\":{\"minimum_changes\":5,\"legacy\":1}}",
        );
        let stale = with(
            &stale,
            &format!("\"scanner_version\": \"{}\"", env!("CARGO_PKG_VERSION")),
            "\"scanner_version\": \"0.5.0\"",
        );
        let upgrade = upgrade(&stale).unwrap();
        assert_eq!(
            upgrade.changes,
            vec![
                format!("scanner_version 0.5.0 -> {}", env!("CARGO_PKG_VERSION")),
                "rust.divergent_change: v2 -> v3, added parameter minimum_responsibilities = 3, dropped parameter legacy".to_string(),
            ]
        );
        assert!(upgrade.text.contains(
            "\"rust.divergent_change\": {\"version\":3,\"mode\":\"required\",\"parameters\":{\"minimum_changes\":5,\"minimum_responsibilities\":3}}"
        ));
        // Everything else is byte-for-byte the same.
        let restored = with(
            &upgrade.text,
            "{\"version\":3,\"mode\":\"required\",\"parameters\":{\"minimum_changes\":5,\"minimum_responsibilities\":3}}",
            "{\"version\":3,\"mode\":\"report\",\"parameters\":{\"minimum_changes\":3,\"minimum_responsibilities\":3}}",
        );
        assert_eq!(restored, COMPACT);
    }

    #[test]
    fn pretty_policies_keep_their_layout() {
        let stale = with(
            PRETTY,
            "\"python.shotgun_surgery\": {\n      \"version\": 3,",
            "\"python.shotgun_surgery\": {\n      \"version\": 2,",
        );
        let upgrade = upgrade(&stale).unwrap();
        assert_eq!(upgrade.changes, vec!["python.shotgun_surgery: v2 -> v3"]);
        assert_eq!(upgrade.text, PRETTY);
    }

    #[test]
    fn missing_rules_are_added_and_unknown_rules_removed() {
        let mut value: Value = serde_json::from_str(COMPACT).unwrap();
        let rules = value["rules"].as_object_mut().unwrap();
        let removed = rules.remove("rust.navigation_chains").unwrap();
        rules.insert("rust.retired".into(), removed.clone());
        let stale = serde_json::to_string_pretty(&value).unwrap();
        let upgrade = upgrade(&stale).unwrap();
        assert_eq!(
            upgrade.changes,
            vec![
                "rust.retired: removed (not in rust-v1)".to_string(),
                "rust.navigation_chains: added with the starter mode (report)".to_string(),
            ]
        );
        assert!(
            upgrade
                .text
                .contains("},\n    \"rust.navigation_chains\": {\n      \"version\": 3,")
        );
        let upgraded: Value = serde_json::from_str(&upgrade.text).unwrap();
        assert_eq!(upgraded["rules"]["rust.navigation_chains"], removed);
        assert!(upgraded["rules"].get("rust.retired").is_none());
    }

    #[test]
    fn removal_handles_first_middle_and_last_entries() {
        let text = r#"{"rules": {"a": 1, "b": 2, "c": 3}}"#;
        let raw: RawPolicyRules<'_> = serde_json::from_str(text).unwrap();
        let entries: BTreeMap<String, &RawValue> = serde_json::from_str(raw.rules.get()).unwrap();
        let without = |id: &str| {
            apply(
                text,
                vec![removal(text, raw.rules, id, entries[id]).unwrap()],
            )
        };
        assert_eq!(without("a"), r#"{"rules": {"b": 2, "c": 3}}"#);
        assert_eq!(without("b"), r#"{"rules": {"a": 1, "c": 3}}"#);
        assert_eq!(without("c"), r#"{"rules": {"a": 1, "b": 2}}"#);
    }

    #[derive(Deserialize)]
    struct RawPolicyRules<'a> {
        #[serde(borrow)]
        rules: &'a RawValue,
    }

    #[test]
    fn insertion_matches_the_entry_style() {
        assert_eq!(entry_style("{}", 1, 1), ("    ".into(), true));
        let text = "{\n  \"a\": {\n    \"x\": 1\n  }\n}";
        assert_eq!(entry_style(text, 1, text.len() - 2), ("  ".into(), false));
        let text = "{\n    \"a\": {\"x\":1},\n    \"b\": {\"x\":2}\n}";
        assert_eq!(entry_style(text, 1, text.len() - 2), ("    ".into(), true));
        let text = "{\n    \"a\": {\"x\":1}\n}";
        assert_eq!(entry_style(text, 1, text.len() - 2), ("    ".into(), true));
    }

    #[test]
    fn insertion_into_an_empty_rules_object_separates_entries_with_commas() {
        let selection = |version| RawSelection {
            version,
            mode: Mode::Required,
            parameters: BTreeMap::from([("limit".to_string(), 3)]),
        };
        let text = r#"{"rule_pack": "rust-v1", "scanner_version": "x", "rules": {}}"#;
        let missing = [
            ("a".to_string(), selection(1)),
            ("b".to_string(), selection(2)),
        ];
        let upgraded = insert(text, &missing).unwrap();
        let parsed: Value = serde_json::from_str(&upgraded).unwrap();
        assert_eq!(parsed["rules"]["a"]["version"], 1);
        assert_eq!(parsed["rules"]["b"]["version"], 2);
        let one = insert(text, &missing[..1]).unwrap();
        assert!(one.contains("\"rules\": {\n    \"a\": {"), "{one}");
    }

    #[test]
    fn a_policy_that_stays_invalid_is_not_upgraded() {
        let broken = with(COMPACT, "\"schema_version\": 2", "\"schema_version\": 1");
        let error = upgrade(&broken).unwrap_err();
        assert!(
            error.starts_with("cannot upgrade the policy automatically: "),
            "{error}"
        );
        assert!(upgrade("{").unwrap_err().starts_with("invalid policy: "));
    }
}
