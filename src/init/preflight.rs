//! The measuring scan `smells init` runs on the starter policy it just wrote, so
//! `init` never reports a setup that every later scan rejects.
//!
//! It adjusts only what keeps the scan from running at all: fixture folders whose
//! files are not UTF-8 text, and the `limits.maximum_pairs` resource budget. It
//! never changes a rule, a mode, or a detector threshold.

use std::{fs, path::Path};

use regex::Regex;

use crate::{
    core::analyze_captured, input, input::CaptureError, policy::SelectionOptions, similarity,
};

/// Folder names that hold test data rather than authored source. A non-UTF-8 file
/// under one of these is a fixture, so `init` excludes the folder; anywhere else
/// it stops and names the file, because excluding it could hide real source.
const FIXTURE_DIRECTORIES: &[&str] = &[
    "__fixtures__",
    "__snapshots__",
    "fixture",
    "fixtures",
    "golden",
    "goldens",
    "snapshots",
    "test-data",
    "test_data",
    "testdata",
];

/// Most fixture folders `init` excludes before it stops and asks for a decision.
const MAXIMUM_EXCLUSIONS: usize = 16;

/// `limits.maximum_pairs` is rounded up to a multiple of this.
const PAIR_STEP: usize = 50_000;

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct Preflight {
    pub files: usize,
    pub excluded: Vec<Exclusion>,
    pub pairs: Option<PairSizing>,
    /// Rules the measuring scan could not run for reasons other than the pair
    /// budget (for example no Git history yet); `smells check` reports them as
    /// incomplete, so `init` names them instead of claiming a clean scan.
    pub incomplete_rules: Vec<IncompleteRule>,
    /// Why the scan cannot run; `init` fails instead of reporting success.
    pub error: Option<String>,
}

/// A fixture folder `init` excluded, and the file that kept the scan from running.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Exclusion {
    pub directory: String,
    pub file: String,
    pub reason: &'static str,
}

/// A rule the scan could not run, and the scanner's reason.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct IncompleteRule {
    pub rule: String,
    pub reason: String,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct PairSizing {
    pub starter: usize,
    pub needed: usize,
    pub limit: usize,
}

const NOT_UTF8: &str = "is not UTF-8 text";
const DOES_NOT_PARSE: &str = "does not parse";

pub(crate) fn run(root: &Path, policy_path: &Path) -> Preflight {
    let mut session = Session {
        root,
        policy_path,
        text: String::new(),
        preflight: Preflight::default(),
    };
    if let Err(error) = session.measure() {
        session.preflight.error = Some(error);
    }
    session.preflight
}

/// A source file the scanner could not parse, with the scanner's message.
struct UnparsableFile {
    path: String,
    message: String,
}

/// What one measuring scan learned.
struct MeasuringScan {
    /// Exact comparisons the largest similarity join needed.
    needed: usize,
    unparsable: Option<UnparsableFile>,
    incomplete_rules: Vec<IncompleteRule>,
}

/// The policy file being adjusted, its current text, and what was done to it.
struct Session<'a> {
    root: &'a Path,
    policy_path: &'a Path,
    text: String,
    preflight: Preflight,
}

impl Session<'_> {
    fn measure(&mut self) -> Result<(), String> {
        self.text = fs::read_to_string(self.policy_path)
            .map_err(|error| format!("cannot read {}: {error}", self.policy_path.display()))?;
        loop {
            // No source yet: nothing to measure, and the first scan with code runs.
            let Some(mut captured) = self.capture()? else {
                return Ok(());
            };
            self.preflight.files = captured.input.files.len();
            let starter = captured.input.policy.limits.maximum_pairs;
            let scan = scan_with_minimal_budget(&mut captured)?;
            if self.excluded_unparsable_fixture(scan.unparsable.as_ref())? {
                continue;
            }
            self.size_pair_budget(starter, scan.needed)?;
            self.preflight.incomplete_rules = scan.incomplete_rules;
            return match scan.unparsable {
                None => Ok(()),
                Some(file) => Err(format!(
                    "{}; fix the file, or if it is test data add a folder name from its path to `exclude_directories` in the policy file",
                    file.message
                )),
            };
        }
    }

    /// Captures the working tree, excluding fixture folders whose files are not
    /// UTF-8 text; `None` when the project has no source files yet.
    fn capture(&mut self) -> Result<Option<crate::core::model::CapturedInput>, String> {
        loop {
            let captured = input::working_tree_with_policy_text(
                self.root,
                &self.text,
                &SelectionOptions::default(),
            );
            let error = match captured {
                Ok(captured) => return Ok(Some(captured)),
                Err(CaptureError::NoSourceFiles { .. }) => return Ok(None),
                Err(error) => error,
            };
            let CaptureError::NonUtf8Source(file) = &error else {
                return Err(error.into());
            };
            let Some(directory) = self.fixture_folder_to_exclude(file) else {
                return Err(error.into());
            };
            self.exclude(directory, file, NOT_UTF8)?;
        }
    }

    /// Excludes the fixture folder holding an unparsable file; `true` when it did,
    /// so the scan reruns without it.
    fn excluded_unparsable_fixture(
        &mut self,
        unparsable: Option<&UnparsableFile>,
    ) -> Result<bool, String> {
        let Some(file) = unparsable else {
            return Ok(false);
        };
        let Some(directory) = self.fixture_folder_to_exclude(&file.path) else {
            return Ok(false);
        };
        self.exclude(directory, &file.path, DOES_NOT_PARSE)?;
        Ok(true)
    }

    /// The fixture folder to exclude for `file`, while exclusion slots remain.
    fn fixture_folder_to_exclude<'f>(&self, file: &'f str) -> Option<&'f str> {
        fixture_folder_within_budget(file, self.preflight.excluded.len())
    }

    fn exclude(&mut self, directory: &str, file: &str, reason: &'static str) -> Result<(), String> {
        let text = with_excluded_directory(&self.text, directory)?;
        self.write(text)?;
        self.preflight.excluded.push(Exclusion {
            directory: directory.to_string(),
            file: file.to_string(),
            reason,
        });
        Ok(())
    }

    fn size_pair_budget(&mut self, starter: usize, needed: usize) -> Result<(), String> {
        if needed <= starter {
            return Ok(());
        }
        let limit = suggested_pair_limit(needed);
        let text = with_maximum_pairs(&self.text, limit)?;
        self.write(text)?;
        self.preflight.pairs = Some(PairSizing {
            starter,
            needed,
            limit,
        });
        Ok(())
    }

    /// Validates `text` as a policy, then writes it and keeps it as the current text.
    fn write(&mut self, text: String) -> Result<(), String> {
        let registry = crate::policy::registry_for_policy(&text)?;
        crate::policy::parse(&text, &registry)?;
        fs::write(self.policy_path, &text)
            .map_err(|error| format!("cannot write {}: {error}", self.policy_path.display()))?;
        self.text = text;
        Ok(())
    }
}

/// Scans once with a pair budget of one and reports what the scan needs.
fn scan_with_minimal_budget(
    captured: &mut crate::core::model::CapturedInput,
) -> Result<MeasuringScan, String> {
    // A budget of one verifies almost nothing: every join still counts its exact
    // candidate pairs, so the scan learns what it needs without paying for it.
    captured.input.policy.limits.maximum_pairs = 1;
    similarity::take_peak_comparisons();
    let report = analyze_captured(captured)?;
    let needed = similarity::take_peak_comparisons();
    let unparsable = crate::report::file_errors(&report)
        .next()
        .map(|(path, message)| UnparsableFile {
            path: path.to_string(),
            message: message.to_string(),
        });
    // The budget overruns are this scan's own doing; any other rule error is one
    // `smells check` reports too.
    let mut incomplete_rules = Vec::<IncompleteRule>::new();
    for (rule, message) in crate::report::rule_errors(&report) {
        if message.contains(similarity::PAIR_BUDGET_EXCEEDED)
            || incomplete_rules.iter().any(|known| known.rule == rule)
        {
            continue;
        }
        incomplete_rules.push(IncompleteRule {
            rule: rule.to_string(),
            reason: rule_error_reason(rule, message).to_string(),
        });
    }
    Ok(MeasuringScan {
        needed,
        unparsable,
        incomplete_rules,
    })
}

/// The scanner's reason without the rule name it already carries.
fn rule_error_reason<'m>(rule: &str, message: &'m str) -> &'m str {
    let reason = message
        .strip_prefix("rule ")
        .and_then(|rest| rest.strip_prefix(rule))
        .and_then(|rest| rest.strip_prefix(": "))
        .unwrap_or(message);
    reason
        .strip_suffix(rule)
        .and_then(|rest| rest.strip_suffix(": "))
        .unwrap_or(reason)
}

/// The fixture folder holding `file`, unless `excluded` already used every slot.
fn fixture_folder_within_budget(file: &str, excluded: usize) -> Option<&str> {
    if excluded >= MAXIMUM_EXCLUSIONS {
        return None;
    }
    fixture_directory(file)
}

/// The deepest fixture folder containing `file`, so the exclusion stays narrow.
fn fixture_directory(file: &str) -> Option<&str> {
    let mut folders = file.split('/').collect::<Vec<_>>();
    folders.pop();
    folders
        .into_iter()
        .rev()
        .find(|folder| FIXTURE_DIRECTORIES.contains(folder))
}

/// Twice the measured need, rounded up, so ordinary growth does not fail the
/// next commit. The limit bounds scan cost; it does not change any finding.
fn suggested_pair_limit(needed: usize) -> usize {
    needed
        .saturating_mul(2)
        .div_ceil(PAIR_STEP)
        .saturating_mul(PAIR_STEP)
}

fn with_maximum_pairs(text: &str, limit: usize) -> Result<String, String> {
    let field = Regex::new(r#"("maximum_pairs"\s*:\s*)\d+"#).expect("static maximum_pairs regex");
    if field.find_iter(text).count() != 1 {
        return Err("cannot set `limits.maximum_pairs` in the starter policy".into());
    }
    Ok(field
        .replace(text, |captures: &regex::Captures<'_>| {
            format!("{}{limit}", &captures[1])
        })
        .into_owned())
}

fn with_excluded_directory(text: &str, directory: &str) -> Result<String, String> {
    let cannot_add = || "cannot add to `exclude_directories` in the starter policy".to_string();
    let list = Regex::new(r#"(?s)("exclude_directories"\s*:\s*)\[(.*?)\]"#)
        .expect("static exclude_directories regex");
    let captures = list.captures(text).ok_or_else(cannot_add)?;
    let mut names = serde_json::from_str::<Vec<String>>(&format!("[{}]", &captures[2]))
        .map_err(|_| cannot_add())?;
    if names.iter().any(|name| name == directory) {
        return Err(cannot_add());
    }
    names.push(directory.to_string());
    names.sort();
    let rendered = names
        .iter()
        .map(|name| format!("    {}", serde_json::Value::from(name.as_str())))
        .collect::<Vec<_>>()
        .join(",\n");
    let whole = captures.get(0).expect("whole exclude_directories match");
    Ok(format!(
        "{}{}[\n{rendered}\n  ]{}",
        &text[..whole.start()],
        &captures[1],
        &text[whole.end()..]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const STARTER: &str = include_str!("../../examples/quality-policy.json");

    fn crate_dir(name: &str, policy: &str, files: &[(&str, &[u8])]) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("smells-preflight-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(dir.join("quality-policy.json"), policy).unwrap();
        for (path, bytes) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        dir
    }

    const DUPLICATES: &[u8] = b"pub fn first(a: u32, b: u32) -> u32 { let c = a + b; let d = c * 2; let e = d - a; e + b + c + d }\n\
pub fn second(a: u32, b: u32) -> u32 { let c = a + b; let d = c * 2; let e = d - a; e + b + c + d }\n\
pub fn third(a: u32, b: u32) -> u32 { let c = a + b; let d = c * 2; let e = d - a; e + b + c + d }\n";

    #[test]
    fn preflight_sizes_the_pair_budget_and_excludes_only_fixture_folders() {
        let tight = with_maximum_pairs(STARTER, 1).unwrap();
        let dir = crate_dir(
            "size",
            &tight,
            &[
                ("src/lib.rs", DUPLICATES),
                ("tests/snapshots/latin1.rs", b"// caf\xe9\n"),
                ("tests/fixtures/broken.rs", b"fn broken( {\n"),
            ],
        );
        let policy_path = dir.join("quality-policy.json");
        let preflight = run(&dir, &policy_path);
        assert_eq!(preflight.error, None);
        assert_eq!(preflight.files, 1);
        assert_eq!(
            preflight.excluded,
            vec![
                Exclusion {
                    directory: "snapshots".into(),
                    file: "tests/snapshots/latin1.rs".into(),
                    reason: NOT_UTF8,
                },
                Exclusion {
                    directory: "fixtures".into(),
                    file: "tests/fixtures/broken.rs".into(),
                    reason: DOES_NOT_PARSE,
                },
            ]
        );
        let pairs = preflight.pairs.expect("budget raised");
        assert_eq!(pairs.starter, 1);
        assert!(pairs.needed > 1);
        assert_eq!(pairs.limit, suggested_pair_limit(pairs.needed));
        let written = fs::read_to_string(&policy_path).unwrap();
        assert!(written.contains(&format!(r#""maximum_pairs": {}"#, pairs.limit)));
        assert!(written.contains("\"snapshots\""));
        // Not a Git repository: the history rules cannot run, and preflight says so.
        let rerun = run(&dir, &policy_path);
        assert_eq!((rerun.files, rerun.error, rerun.pairs), (1, None, None));
        assert!(rerun.excluded.is_empty());
        assert_eq!(
            rerun.incomplete_rules[..],
            ["rust.divergent_change", "rust.shotgun_surgery"].map(|rule| IncompleteRule {
                rule: rule.to_string(),
                reason: "Git history is unavailable for built-in collector".to_string(),
            })
        );

        let source = crate_dir("source", STARTER, &[("src/lib.rs", b"// caf\xe9\n")]);
        let failed = run(&source, &source.join("quality-policy.json"));
        assert!(
            failed
                .error
                .unwrap()
                .starts_with("non-UTF-8 input: src/lib.rs;")
        );
        assert_eq!(
            fs::read_to_string(source.join("quality-policy.json")).unwrap(),
            STARTER
        );

        let unparsable = crate_dir("unparsable", STARTER, &[("src/lib.rs", b"fn broken( {\n")]);
        let failed = run(&unparsable, &unparsable.join("quality-policy.json"));
        let error = failed.error.unwrap();
        assert!(error.starts_with("parse error in src/lib.rs:"), "{error}");
        assert!(error.ends_with("to `exclude_directories` in the policy file"));
        assert_eq!(failed.excluded, vec![]);

        let empty = crate_dir("empty", STARTER, &[]);
        assert_eq!(
            run(&empty, &empty.join("quality-policy.json")),
            Preflight::default()
        );
        let missing = run(&empty, &empty.join("absent.json"));
        assert!(missing.error.unwrap().starts_with("cannot read"));
        for dir in [dir, source, unparsable, empty] {
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn fixture_directory_picks_the_deepest_fixture_folder_only() {
        assert_eq!(
            fixture_directory("tests/snapshots/sample.modified.rs"),
            Some("snapshots")
        );
        assert_eq!(
            fixture_directory("fixtures/a/__snapshots__/x.ts"),
            Some("__snapshots__")
        );
        assert_eq!(fixture_directory("tests/encoding.rs"), None);
        assert_eq!(fixture_directory("src/snapshots.rs"), None);
        assert_eq!(fixture_directory("snapshots"), None);
    }

    #[test]
    fn fixture_folder_within_budget_requires_a_fixture_folder_and_a_free_slot() {
        let file = "tests/testdata/latin1.py";
        assert_eq!(fixture_folder_within_budget(file, 0), Some("testdata"));
        assert_eq!(
            fixture_folder_within_budget(file, MAXIMUM_EXCLUSIONS - 1),
            Some("testdata")
        );
        assert_eq!(fixture_folder_within_budget(file, MAXIMUM_EXCLUSIONS), None);
        assert_eq!(fixture_folder_within_budget("src/legacy.py", 0), None);
    }

    #[test]
    fn suggested_pair_limit_doubles_and_rounds_up() {
        assert_eq!(suggested_pair_limit(1), 50_000);
        assert_eq!(suggested_pair_limit(25_000), 50_000);
        assert_eq!(suggested_pair_limit(25_001), 100_000);
        assert_eq!(suggested_pair_limit(205_295), 450_000);
        assert_eq!(suggested_pair_limit(usize::MAX), usize::MAX);
    }

    #[test]
    fn policy_edits_change_only_the_named_field_and_stay_valid() {
        let sized = with_maximum_pairs(STARTER, 450_000).unwrap();
        assert!(sized.contains(r#""maximum_pairs": 450000"#));
        assert_eq!(
            sized.replace(r#""maximum_pairs": 450000"#, r#""maximum_pairs": 100000"#),
            STARTER
        );
        let excluded = with_excluded_directory(&sized, "snapshots").unwrap();
        let registry = crate::policy::registry_for_policy(&excluded).unwrap();
        let policy = crate::policy::parse(&excluded, &registry).unwrap();
        assert!(
            policy
                .exclude_directories
                .contains(&"snapshots".to_string())
        );
        assert_eq!(policy.limits.maximum_pairs, 450_000);
        assert!(
            excluded.contains("    \"node_modules\",\n    \"snapshots\",\n    \"target\"\n  ],")
        );
        assert!(with_excluded_directory(&excluded, "snapshots").is_err());
        assert!(with_excluded_directory("{}", "snapshots").is_err());
        assert!(with_maximum_pairs("{}", 1).is_err());
        let twice = format!("{STARTER}{STARTER}");
        assert!(with_maximum_pairs(&twice, 1).is_err());
    }
}
