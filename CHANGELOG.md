# Changelog

All notable changes to Smells are recorded here. Release tags use `vMAJOR.MINOR.PATCH`.

## Unreleased

- CLI UI & DevX polish across all commands:
  - Added `--flag=value` parsing for every value option (e.g.
    `--smell=long-method`, `--category=bloaters`, `--path=services/api`),
    a global `--no-color` flag alongside `NO_COLOR`, and Levenshtein
    "did you mean?" typo suggestions for unknown flags, categories, and smells.
  - Added `smells catalog [--rule-pack PACK]` to browse all 5 categories,
    shorthand flags, 23 canonical smell IDs, and bundled rule IDs, plus TTY
    color highlighting for `smells --help` and `smells init` (with dynamically
    aligned `Next steps` comments and repo-relative paths).
  - Upgraded `smells check` TTY output to 2-line finding cards (eliminating
    mid-word line wrapping on 80–100 col terminals), a concise `Summary:`
    footer, and a 1-line human `Next:` hint on blocked runs (keeping piped
    output and `smells-findings.log` lossless and unchanged for scripts/agents).
  - Upgraded `smells doctor` TTY output with hanging-indent wrapping in
    `Setup & Governance`, filter-aware `policy` (`(filter: ...)`) and
    `pre_commit_hook` suggestions, and unified multi-line bullets for
    `Burndown` / `Maturation`.
- Category and smell filtering now works consistently across `smells doctor`,
  `smells check`, `smells policy show`, and `smells init --hook`: pass category
  shorthands (`--bloaters`, `--oo-abusers` / `--object-orientation-abusers`,
  `--change-preventers`, `--dispensables`, `--couplers`), `--category NAME`, or
  `--smell NAME` (repeatable, fail-closed on unknown names). Filtered `doctor`
  runs show `Filter: ...`, scope the category scorecard and `Next steps` to the
  selected smells, and never pollute `.git/smells/burn-rate.jsonl`; filtered
  `init --hook` writes the chosen filter flags directly into
  `.git/hooks/pre-commit`.
- Upgraded `smells check` terminal output with clear section spacing, visual
  status badges (`✓` / `✗`), multi-line bulleted `Lifetime burn rate`
  (`• Blockers`, `• Review`, `• Trend`), a titled `Blocking findings` section,
  and TTY color styling (respecting `NO_COLOR` and `CLICOLOR_FORCE`), while
  keeping `smells-findings.log` 100% lossless and preserving greppable lines
  (`Scan summary | ...`, `Finding Log: ...`).
- Expanded `smells --help` (and subcommand `--help`) to explain what `smells`
  is, contrast `smells doctor` vs. `smells check`, list all 5 categories and
  all 23 canonical smell IDs, break down every component of a finding and the
  lossless Finding Log, and document category/smell filter flags and the
  pre-commit hook workflow.
- `smells doctor` records the historical `base_files` count on backfilled base and
  adoption snapshots in `.git/smells/burn-rate.jsonl` instead of the current file
  count, and reports non-UTF-8 source files and empty-corpus capture failures
  under `✗ scan` rather than blaming `✗ policy`, and when a `scan` error is a
  `maximum_pairs` budget overrun its `Next steps` direct you to `smells init` (or
  raising `limits.maximum_pairs`) instead of parser-fixture exclusions.
- `smells init` now runs the starter policy it writes before reporting success
  (`✓ scan N source file(s) scan cleanly with this policy`).
  - It raises `limits.maximum_pairs` when this repository's largest similarity join
    needs more exact comparisons than the starter allows: to twice the measured need,
    rounded up to 50,000, and it says so. That keeps large repositories (nushell,
    SQLAlchemy, TypeORM, Drizzle) from failing every commit after setup. The limit
    bounds scan cost only; no rule, mode or threshold changes.
  - It adds a fixture folder (`snapshots`, `fixtures`, `testdata`, `__snapshots__`,
    ...) to `exclude_directories` when a file in it is not UTF-8 text or does not
    parse, and names that file.
  - Any other capture failure or unparsable source stops `init` with `✗ scan`, the
    file and the fix, and exit code 2, instead of a ✓ that every later scan
    contradicts. An existing policy that `init` keeps is not changed.
  - When a rule cannot run, such as the history rules in a repository without Git
    history, `init` prints `! scan` and names each rule with the reason instead of
    `✓ ... scan cleanly`; `smells check` reports those rules as incomplete.
- Scoped staged scans (`check --staged --policy backend/quality-policy.json`, the
  subproject hook) print paths relative to the repository root
  (`backend/alembic/env.py:141:1`) and symbols (`backend/alembic/env.py::run`) in
  the hook summary and the Finding Log, and a legacy finding still counts as legacy
  there. The JSON report and `--format table` keep paths relative to the policy's
  `scope`.
- The hook's burn-rate line is labelled `Lifetime burn rate` (or `Lifetime burn rate
  if this commit landed`), so its since-adoption totals no longer read as this
  commit's verdict. When the codebase changed size, doctor's trend line adds file
  counts and blocker density (`files 300 -> 1400, blockers per 100 files 3.0 -> 3.1`),
  and `doctor --format json` adds `base_files` and `current_files` to each burndown.
- `smells policy upgrade` lists the rules it keeps at a weaker mode than the current
  starter policy (for example `rust.duplicate_functions (report)` on a v0.6.0 policy).
  It prints the note even when the policy already matches the current contracts.
  This is informational only: the upgrade still never changes a mode.
- Faster scans on large Rust repositories. Migration inference checks for Refinery
  and SeaORM markers before it lexes a crate and compiles its regexes once, so a cold
  nushell scan drops from about 102 s to 24 s with identical findings. Staged and
  reference captures read blobs through one `git cat-file --batch` process instead of
  one process per file, so the nushell hook drops from about 283 s to 39 s. A
  malformed batch response fails the scan closed.
- The hook's skip notice names the policy's folder for a subproject hook
  ("nothing is staged under backend/, the folder this policy scans") and says
  "nothing is staged" for an empty commit, instead of "none of the 0 staged change(s)".
- The `--base`/`--staged` verdict line says "legacy blocking smell(s)" and now ends with
  the review and ignored totals, with CRAP estimates kept apart as in the plain verdict,
  so it agrees with the burn-rate line printed under it.

- The pre-commit hook (`smells check --staged --base HEAD`, default output) skips the
  scan when no staged change inside the policy's folder touches a file the scan reads:
  a scanned source (inline `smells: ignore` markers live there), a captured manifest,
  a migration artifact candidate, a symbolic link, or the policy itself. Docs, CI and
  other config commits then pass instantly instead of re-scanning a large repository.
  Any other form of `check` (`--format`, `--report`, `--coverage`, `--evidence`, a
  base other than `HEAD`, or no `--base`) always scans, and the staged policy is still
  loaded and validated, so a missing, unstaged, drifted or invalid policy keeps
  failing. A skip prints why and replaces the Finding Log with that note.
- **Compatibility:** `divergent_change` and `shotgun_surgery` move from version 2 to
  version 3 in all three rule packs (`rust.`, `python.`, `typescript.`). The history
  window now holds the latest 200 commits that change a scanned source file; commits
  that change none (docs, CI, lockfiles, generated files) no longer take a slot, so a
  repository with frequent non-source commits no longer sees a shorter co-change window
  than one without. Existing policies report contract drift for these six rules until
  upgraded: run `smells policy upgrade` (or take the matching starter policy). Shallow
  clones are now reported as truncated only when Git ran out of history before the
  window held 200 source-changing commits.
- Add `smells policy upgrade [--path DIR] [--policy FILE] [--dry-run]`. It moves a
  policy to the running scanner: updates `scanner_version`, takes the bundled version
  of each drifted rule while keeping its mode and the parameter values that still
  exist (new parameters get the bundled default, removed ones are dropped), removes
  rules the pack no longer has, and adds new rules with the starter policy's mode.
  Only the changed values are rewritten, so key order, formatting, and exceptions stay
  as they were. The result must pass full policy validation or nothing is written.
  `--dry-run` lists the changes and exits 1 when an upgrade is needed, 0 when none is.
- The burn-rate ledger (`.git/smells/burn-rate.jsonl`) now keys trajectories by rule
  pack *and* scanned folder. Two subprojects with the same language (for example two
  Python services) used to overwrite each other's baseline and report a mixed
  trajectory. Root-folder entries are written exactly as before; older ledger lines
  stay with the repository-root trajectory and never leak into a subproject's.
- `smells doctor` now says when `smells check` would exit 1: with blocking findings and
  no `--base` ratchet, the next steps state that the check gate fails on existing
  findings while doctor, a health report, exits 0, and how `--base <ref>` changes that.
- Scope `smells check --staged --policy <dir>/<policy>.json` to the policy's folder, the
  same way `smells check --path <dir>` is scoped. Monorepo pre-commit hooks used to scan
  every staged source of that language in the whole repository with one subproject's
  policy, so the hook reported more blockers than `smells check --path <dir>` (595 vs
  574 on a real Python backend). Staged paths, provider evidence, coverage, and the
  `--base` reference are now read relative to the policy folder.
- `smells init` reuses the single standard policy file already in the target folder
  (`smells-policy.json`, `<language>-quality-policy.json`, or `quality-policy.json`)
  and points the hook at it, instead of writing a second `quality-policy.json` that
  made the next `smells doctor` fail with "multiple policy files found". Several
  standard policy files in one folder now make `init` stop and name them.
- `smells check` without `--policy` now finds the same standard policy files as
  `smells doctor` and `smells init` (`quality-policy.json`, `smells-policy.json`, and
  `<language>-quality-policy.json`) instead of only `quality-policy.json`, so a
  repository whose policy is `smells-policy.json` no longer gets told to run
  `smells init` right after running it. Several standard files stop the scan and name them.
- `smells init` checks a policy it keeps. When the scanner would reject it (for
  example a stale `scanner_version` pin), `init` prints `✗ policy` with the reason and
  the exact `smells policy upgrade --path <dir>` command (with
  `smells init --path <dir> --force` as the replace-it fallback), and exits 2 instead
  of showing a green tick and suggesting a `doctor` run that fails.
- The `smells check` verdict line splits non-blocking CRAP estimates out of the review
  count (`650 non-blocking review signal(s) + 1186 CRAP estimate(s)`), so it uses the
  same review number as the burn-rate line printed under it.
- `maximum_pairs budget exceeded` scan errors now report the exact budget the scan
  needs and the value to set (`this scan needs 412339 exact comparisons; policy limit
  is 250000; set limits.maximum_pairs to at least 412339 ...`). Past the limit the join
  keeps counting candidate pairs but never verifies them, so the scan still fails
  closed and the starter limit is unchanged.
- Non-UTF-8 source errors still fail closed, and now say how to proceed: convert the
  file to UTF-8 or add its folder name to `exclude_directories` in the policy file.
- Policy rule contract drift now lists every drifted rule with its policy and scanner
  version (or parameter keys) in one error, instead of stopping at the first rule, and
  says how to fix it (`smells policy upgrade`, with `--dry-run` to preview).
- On a commit the hook blocks, the burn-rate line now reads `Burn rate if this commit
  landed (...)`. The blocked commit is never recorded, so the line no longer looks like
  recorded history that disagrees with the ledger.
- Burn-rate ETAs past 1000 commits now read `over 1000 commits to 0 review at this
  pace` instead of a falsely precise count such as `~28645 commits`.

## 0.7.0 - 2026-12-18

- Add lifetime repo-maturation burn rate across pre-commit hooks, `smells check`,
  `smells-findings.log`, and `smells doctor`:
  - Records compact commit-indexed telemetry snapshots in `.git/smells/burn-rate.jsonl`
    (uncommitted local state, strictly read-only display telemetry that never affects
    ratchet gating), scoped per `rule_pack` so multi-language monorepos track independent
    maturation trajectories on the same commit SHA, so `smells check` and pre-commit
    hooks (`smells check --staged --base HEAD`) show lifetime maturation (e.g.
    `Blockers 70 -> 30 (-40, -57%)`, pace/commit, pace/week, and commits to 0) on stdout,
    as a structured `Burn rate | ...` header line in `smells-findings.log` for coding
    agents, and as `burn_rate` in JSON reports.
  - `smells doctor` detects the Git policy-adoption commit (`--diff-filter=A --reverse`)
    only when a policy file is actually committed (never fabricating a fake adoption
    baseline from a repository's pre-adoption root commit), prints
    `Maturation since adoption (<short>)` alongside the recent burndown window
    (`maturation`, `blocking_percent_change`, `review_percent_change` in doctor JSON),
    and backfills `.git/smells/burn-rate.jsonl` on fresh clones using consistent
    comparable review counts (excluding non-blocking CRAP estimates) across both
    `doctor` and `check`.
  - Extends burn-rate pace and runway to review smells when blockers are already steady
    at `0`, adds non-zero percentage deltas to `Trend:` lines (omitting `+0%` and
    rendering sub-0.1 paces as `<0.1`), and avoids saying `hid 0` when no
    0%-coverage CRAP estimates are hidden.
- Add offline one-command setup (`smells init [--path DIR] [--rule-pack rust-v1|python-v1|typescript-v1] [--hook] [--force]`):
  reads `rule_pack` from an existing `quality-policy.json` when present (so
  `smells init --hook` works seamlessly in multi-manifest repos like Rust+Python/npm
  packages), otherwise infers the repository language (or uses `--rule-pack`), writes
  a starter `quality-policy.json` from the embedded templates, adds `smells-findings.log`,
  `smells-report.json`, and `lcov.info` to `.gitignore`, and with `--hook`
  installs a `.git/hooks/pre-commit` hook that runs `smells check --staged --base HEAD`
  (passing `--policy <subproject>/quality-policy.json` for monorepo subprojects and
  auto-appending additional subproject gates to an existing smells hook while still
  failing closed if an unrelated hook already exists unless `--force` is given, and
  falling back to `--staged` on an unborn initial commit). Policy version-pin
  mismatches now report both the pinned and running versions with an upgrade hint
  (`smells init --force`), and missing-policy and governance hints now recommend
  `smells init` instead of `curl`.
- Add per-subcommand `--help` (`smells --help`, `smells init --help`,
  `smells doctor --help`, `smells check --help`, `smells policy show --help`,
  `smells contracts validate --help`, `smells rules --help`) with quick-start
  steps, examples, and exit codes.
- Improve `smells check` terminal readability while keeping `smells-findings.log`
  100% lossless for coding agents: stdout prints a plain-English verdict line
  (highlighting new vs. legacy blockers under `--base`/`--staged`) and enriches
  each stdout blocker summary with the smell name, symbol, and observed vs.
  threshold values while preserving the greppable `Scan summary | ...` and Issue
  Index prefix.
- Upgrade `smells doctor` for at-a-glance codebase health and smell burn rate:
  - Adds a `By Category (applicable smells)` scorecard across all 5 smell
    categories showing active vs. clean smells (`categories` in doctor JSON).
  - Adds a 1-line `Score formula` breakdown and clarifies `CRAP` as complex
    untested functions.
  - Ranks production files ahead of test files in `Top Hotspot Files`, tagging
    test files as `(test)` (`is_test` in doctor JSON).
  - Adds a `Trend` and burn-rate summary (`Improving` / `Holding steady` /
    `Growing debt`, blockers burned/added per commit and per week, plus paydown
    runway to 0 blockers; `commits_elapsed`, `days_elapsed`,
    `historical_checkpoint`, and `trend` in doctor JSON), automatically falling
    back to a recent historical checkpoint (up to `HEAD~10`) on clean default
    branches so `smells doctor` on `main` shows live recent burn rate.
  - Includes `--coverage <file>` in `doctor`'s suggested `smells check --base`
    next step when LCOV coverage was loaded so `doctor` and `check --base`
    reconcile exact measured-CRAP counts.
- Make scan output easier to read. Policy evaluations in the Finding Log and
  table output read as prose (`82% (41/50), tokens 120`, `minimum similarity
  82%`) instead of raw JSON; the JSON report is unchanged. The Finding Log
  states the reference-research requirement once in its header instead of
  repeating it in every entry, while each JSON finding still carries it in
  `diagnostic.review`.
- In `--base` and `--staged` runs, the Finding Log lists only the review
  findings the change introduced, names how many legacy blocking and review
  findings it omitted, and the ratchet note adds `legacy_review: N`. Gating is
  unchanged.
- `smells doctor` counts the 0%-coverage CRAP estimates it hides in its summary
  line, so its review count reconciles with `smells check`, and reports
  `X/Y applicable smells matched (N not applicable)` when the language pack
  cannot express some smells. The JSON report summary adds
  `not_applicable_smell_patterns` and doctor JSON adds `not_applicable_smells`.
- `smells doctor` warns when `smells-findings.log` or `smells-report.json` is
  not gitignored and when no pre-commit hook or `.pre-commit-config.yaml` runs
  smells.
- Add `--no-prompt` to `check` and `doctor`, and `SMELLS_NO_PROMPT`, to skip the
  coverage offer. Declining the offer is remembered per repository, so `check`
  no longer asks again right after `doctor`.
- Fix detector false positives and misses found by planted-smell corpora:
  - Divergent Change no longer counts the file's own module as a
    responsibility, and identical co-change sets from repeated commits are one
    change pattern, so a file only swept up by the same multi-module change
    is not divergent. Evidence lists `cochange_patterns`.
  - Rust Dead Code (`rust.unused_code`) now measures `pub(crate)`,
    `pub(super)` and `pub(in path)` items, which cannot be used outside the
    crate.
  - Python and TypeScript class bases drop generic arguments, type-parameter
    constraints and Python keyword arguments such as `metaclass=`, and read
    TypeScript `implements` clauses, so `class A<T> extends Base<T>` extends
    `Base`. Heritage keywords match whole words, so a base named
    `implementsBase` is still read.
  - Parallel Inheritance matches TypeScript subclass roles when the base name
    is neither a prefix nor a suffix, such as `ShapeRenderer` for `Shape`.
  - Python Large Class (`python.class_fields`) no longer measures enumeration
    subclasses, whose members are values, not fields.
  - Lazy Class skips types declared in Rust test-only code, Python and
    TypeScript exception classes, Python `Protocol` classes, and bases that at
    least two scanned classes extend.
  - Python and TypeScript Switch Statements (`repeated_dispatch`) count an
    `if`/`elif` or `if`/`else if` ladder that compares one subject for
    equality against literals as a dispatch site, with the same labels a
    `match` or `switch` on that subject would have.
  - Message Chains (`navigation_chains`) follow a local bound in the same
    function to one whole dotted expression, so a chain split across
    temporaries is measured end to end and reported once, at the line that
    continues it. Evidence lists `through_temporaries`.
- Fix parser and detector false positives found by dogfooding unseen open-source
  repositories (`fd`, `reqwest`, `bat`, `requests`, `jinja`, `typer`, `ky`,
  `zustand`, `typeorm`):
  - TypeScript parser compatibility now inserts missing call-signature
    separators inside `object_type` and `interface_body` nodes when a
    newline-separated call signature returning a function type (`() => void`) is
    followed by a generic call signature (`<U>(...)`).
  - `typescript.port_conformance` no longer requires optional interface methods
    (`afterLoad?(...): void`), and both TypeScript and Python
    `port_conformance` count concrete methods inherited from authored
    superclasses (`class A extends Base implements Port`).
  - `python.port_conformance` skips sub-protocols extending a `Protocol` with
    only `...` stub methods and intermediate `ABC` bases extended by other
    authored classes.
  - `python.unused_code` recognizes forward-reference type annotations in string
    literals (`client: "_MemcachedClient"`) and skips `self`/`cls` overrides on
    subclasses of external base classes (`class TextWrapper(textwrap.TextWrapper)`).
  - `python.library_capabilities` excludes module attribute writes targeting an
    imported module of the project itself (`typer.main.HAS_RICH = False`).
- Fix heavy-repository stress blockers, performance bottlenecks, and All-23-Smells
  calibration gaps (`clap`, `sqlx`, `nushell`, `pytest`, `django-rest-framework`,
  `sqlalchemy`, `vue`, `react-router`, `drizzle-orm`, and adversarial all-23 corpora):
  - Rust module graph resolution strips `r#` raw-identifier prefixes when resolving
    out-of-line module files (`mod r#type;` -> `type.rs` / `type/mod.rs`).
  - `rust.port_conformance` excludes bare trait names imported from external crates
    in addition to `std`, `core`, and `alloc`, identifying authored crate roots from
    workspace directories enclosing `src/`.
  - `rust.unused_code` recognizes `#[apply(...)]` (`rstest_reuse`) as a test harness
    entry point, and `python.unused_code` recognizes SQLAlchemy `@event.listens_for`
    and `@compiles` framework decorators.
  - `python.unused_code` no longer misclassifies public Python functions whose first
    body comment contains the word `"private "` as private dead code; `private`
    accessibility checks now inspect the TypeScript `accessibility_modifier` AST node.
  - `python.repeated_dispatch` excludes Python's wildcard `case _:` from label sets so
    a `match` statement with a fallback arm groups with an `if`/`elif` ladder over the
    same labels.
  - `typescript.library_capabilities` detects prototype patches through parenthesized
    type casts such as `(Array as any).prototype.firstItem = ...`.
  - TypeScript parser compatibility handles contextual `using` identifiers, newline-
    separated `in*` interface/type properties (`in?:`, `in2?:`), escaped backticks
    inside `template_literal_type`, and bare `&` characters in JSX attribute strings.
  - Speed up `unused_code` scanning across large corpora with a single parallel
    word-token count pass and parallelize Rust source-model extraction with Rayon.
  - Rust module graph and item extraction now resolve bare function-pointer `impl`
    targets (`impl Trait for fn(...) -> R`), keep built-in primitives (`str`, etc.)
    from being shadowed by same-named module imports (`use crate::types::str;`),
    resolve rooted `crate::` paths through crate-root glob re-exports without
    looping on cyclic or nested submodule globs, and accept attributed bodyless
    `static` declarations (`#[linkme::distributed_slice] pub static ...;`) while
    keeping other `Item::Verbatim` syntax fail-closed.
- Make the first run shorter. `smells check` scans the current directory when
  neither `--path` nor `--staged` is given, and without `--log` or `--format` it
  prints a short summary that names the first three errors or blocking findings
  and writes the complete Finding Log to `smells-findings.log`; `--format table`
  still prints every finding. A missing `quality-policy.json` still exits `2`,
  and the error now names the exact `curl` command for the matching starter
  policy. `smells doctor` ends with numbered next steps (`next_steps` in JSON),
  which ask for errors to be fixed before suggesting a check and, in a monorepo
  with no root manifest, name each subproject to run doctor on. Doctor finds
  `AGENTS.md` and `CLAUDE.md` in the nearest folder up to the Git root, and reads
  CODEOWNERS at the Git root against the repository-relative policy path, and
  warns when the policy lies outside the repository. The commands it prints
  quote paths that contain spaces or shell characters, and its `smells check`
  step passes `--policy` when the policy is not `quality-policy.json`. Its
  matched-smell count equals the rows its smell table shows. Its health score
  counts findings per scanned file, so codebases of different sizes compare
  fairly, and its JSON `status` is `checks_passed` or `checks_failed`. `smells
  check --staged` reads the default policy from the index. `--help` works after
  any command, except as the value of an option such as `--path -h`.

- Scan every Rust configuration variant instead of exiting `2` on conditional
  alternatives. Same-named `cfg` modules, `#[cfg_attr(…, path = "…")]` children
  and repeated type declarations each become a variant reported at its own file
  and line, so crates such as tokio and serde now scan. A name resolves when any
  variant defines it. Item macros whose body parses as items (`cfg_rt! { … }`,
  `pin_project! { … }`) are expanded. A `mod` path that crosses a directory
  symlink whose target stays inside the scanned root resolves to the captured
  target file, which is scanned once; links that leave the root still exit `2`.
  `impl` blocks for `dyn Trait` and `!` have no owner. A file loaded by several
  crates, such as a shared `tests/common` module, is reported once.
- Cut detector false positives found by scanning Smells with itself. The
  observable contract of each changed rule moves to version `2`, so policies must
  pin the new versions:
  - `data_clumps` (all languages) reports one finding per closed group, meaning
    the slots shared by every supporter, instead of one finding per k-subset.
  - `foreign_accesses` (all languages) measures each method that has an owned
    receiver instead of the whole file. Free functions and static methods are no
    longer observed.
  - `navigation_chains` (all languages) counts the longest run of field reads
    and zero-argument calls. Calls with arguments start a new run. Standard
    adapters such as `iter`, `clone`, `unwrap` and `toString` are transparent.
    The first hop from `self`, `this` or `Self` is not counted.
  - `rust.lazy_class` excludes enums.
  - `rust.unused_code` treats crate-level `main`, `#[test]` and `#[bench]`
    functions, and names referenced as path strings in attributes (such as
    `#[serde(default = "name")]`) as reachable.
- Add `--coverage FILE` to `check` and `doctor`. It reads an LCOV artifact and
  replaces the zero-coverage CRAP upper bound with the exact score from measured
  line coverage (`lcov_line_coverage_crap_v1`). Functions with no executable
  line in the artifact keep the bound. A missing, malformed, unmatched or stale
  artifact (one recording lines past the end of a scanned file) exits `2`.
- Make `smells doctor` precise by default. It auto-discovers `lcov.info`,
  `coverage/lcov.info` or `target/llvm-cov/lcov.info`. Without coverage it hides
  non-blocking CRAP estimates that assume 0% coverage, reports how many it hid
  in a `coverage` check (and `estimated_crap_hidden` in JSON), and prints the
  command that produces LCOV for the project's language. Blocking findings are
  never hidden. The burndown compares both sides without non-blocking CRAP so
  that adding coverage does not read as a regression.
- Find and measure coverage without `--coverage`. `smells check` on a working
  tree without `--base` reads the same `lcov.info`, `coverage/lcov.info` or
  `target/llvm-cov/lcov.info` as doctor and names the file on stderr; staged and
  `--base` scans still read coverage only from `--coverage`, because the
  reference has none. With no file, `doctor` and `check` at a terminal offer to
  measure it: they print the install step when the tool is missing
  (`cargo-llvm-cov`, `pytest-cov`, or `@vitest/coverage-v8` matching the
  installed vitest) and the test run (`cargo llvm-cov`, `pytest --cov` through
  `uv` or the project virtualenv, `vitest run --coverage` or `jest --coverage`
  through the lockfile's package manager), and run nothing unless the answer is
  `y`. A spinner shows the elapsed time, test output goes to a log file, and a
  failed run names the log and continues on the 0%-coverage estimates. No offer
  appears when `CI` is set, with `--format json`, or when stdin or stderr is not
  a terminal. The policy's language picks the tool, so a Rust crate packaged
  with maturin gets `cargo llvm-cov`; manifests decide only without a readable
  policy. With coverage, doctor's `coverage` check also counts the CRAP
  estimates it still hides in scanned files the LCOV omits, such as Rust
  integration tests, which `check` reports.
- Count cyclomatic complexity on the syntax tree in every language. The old lexical count read keywords inside
  strings and comments, missed Rust `?`, and counted closure `||` and `=>`.
  Rust now uses cargo-crap's decision points (each `?` and match arm, `if`,
  `for`, `while`, `loop`, `&&`, `||`) and agrees with cargo-crap on every
  function of Smells' own source. Python follows radon (`assert`, loop and
  `try` `else`, and every `match` `case` except a wildcard or bare capture count)
  and agrees on 99.6% of 4,120 functions. TypeScript follows ESLint's
  `complexity` rule (optional chaining, default values and logical assignment
  count; `default` does not) and agrees on 16,741 of 16,744 functions. Closures,
  lambdas and nested items are their own scope.
- Score `function_crap` in bands and move it to version `3` in every language,
  with parameters `warning_maximum` (5) and `maximum` (10). A score of 5 or less
  is not a finding. A score above 5 is a finding, and it blocks only when the
  rule is `required`, the score is above 10 and it was measured from supplied
  LCOV coverage. Every other match is a non-blocking warning whose explanation
  says why. A zero-coverage upper bound never blocks. The starter policies make
  `function_crap` `required`, so a measured score above 10 now fails the check.
- Calibrate detectors against seeded Python, TypeScript and Rust fixture
  projects. Rule versions are unchanged, so existing policies keep working:
  - `divergent_change` and `shotgun_surgery` (all languages) take a file's owner
    from the first module below its implementation root, after a leading `src`
    or `lib` and a top-level Python package. Before, every file under `src/` had
    the same owner, so neither rule could match. Both skip the repository's
    initial commit, which is an import rather than a change.
  - `temporary_fields` (Python and TypeScript) does not count `__init__` or
    `constructor` as a use, since constructors initialize every field.
  - `library_capabilities` (Python and TypeScript) counts assignments only, so
    a comparison such as `this.cart.lines.length === 0` is no longer a
    workaround.
  - `rust.port_conformance` does not require trait methods that have a default
    body.
- Measure CRAP coverage over the function body, not the declaration line.
  Python and JavaScript coverage mark a `def` or `function` line as run when the
  module loads, which gave never-called functions coverage credit.
- Lower the refused-bequest `minimum_unused_percent` default from 80 to 67 in
  the Python and TypeScript registries and starter policies, so a subclass that
  refuses 3 of 4 inherited methods matches.
- Move `rust.dependency_contract` to version `2`. A private field is visible in
  its own module and every descendant module, so only matching accesses from
  descendant module files of the owner's module count; accesses elsewhere cannot
  compile and are name collisions.
- Raise the `duplicate_functions` `minimum_tokens` from 20 to 40 in the Rust,
  Python and TypeScript starter policies. Shorter pairs were mostly visitor and
  helper boilerplate. Exclude `fixtures` from the repository's own scan.
- Make `--policy` optional for `check`, `policy show`, and `contracts validate`:
  it defaults to `quality-policy.json` in the `--path` directory (or the current
  directory); a missing default still exits `2` and names the expected file.
- Update `rustix` from 1.1.5 to 1.1.6 to resolve RUSTSEC-2026-0486.
- Fail closed when a shallow Git clone truncates the 200-commit history window:
  history rules now exit `2` with an actionable `fetch-depth: 0` error, and
  `history_scope.shallow` plus the
  `git_history_truncated_by_shallow_clone_fetch_full_history` limitation disclose
  the cause instead of reporting truncated history as clean.
- Add native in-memory Git-reference Debt Envelope ratcheting (`--base <REF>`)
  for both `--staged` and `--path` scans, enforcing implementation-scoped
  non-regression without committed baseline files, and print the ratchet
  burndown summary (`base`, `legacy`, `delta`, `new_ignores`, and
  `weakened_rules`) in table stdout, compact `--log` stdout, the Finding Log,
  and JSON reports.
- Add default-on anti-gaming guardrails and run-completeness attestation
  (`attestation` on every report; burndown lock, suppression-growth blocking,
  and required-rule policy-weakening detection under `--base <REF>`).
- Add `test_suite` support to `source_roles` (`pytest`, `unittest`, `vitest`,
  `jest`, `playwright`, and `cargo_test`): canonical test cases and test blocks
  exceeding `function_lines` are surfaced as auditable `reported_by_role` review
  signals. Test helpers and other rules' findings in test code are non-blocking
  indicators (see the calibration entry below).
- Fix `--base` so diverging one copy of a Duplicate Code pair no longer counts
  as a regression. A duplicate pair's burden is now its shared token count
  (`intersection`) instead of `intersection + union`. Enable
  `duplicate_functions` and `unused_code` as `required` by default in the Rust,
  Python, and TypeScript starter policies, and document their burden semantics
  in `docs/report-interface.md`.
- Add fail-closed CI gate templates in `examples/ci/` (GitHub Actions and Azure
  Pipelines with full history, a pinned release, `--base`, and always-uploaded
  artifacts), a governance CODEOWNERS snippet, and a branch-protection
  checklist. `tests/ci_templates.rs` keeps the template pin equal to the crate
  version.
- Add `smells doctor [--policy FILE] [--path DIR] [--base REF] [--format table|json]`, a
  zero-flag integration preflight, colored 0–100 codebase health scorecard, and
  burndown audit. When `--policy` or `--base` is omitted, it auto-discovers a
  single policy file (or falls back with a warning to the built-in Rust/Python/
  TypeScript starter) and compares against `origin/main` or `origin/master`
  when present; checks policy validity and scanner pin, Git history
  completeness, suppression health, `AGENTS.md`/`CLAUDE.md` wiring, and
  CODEOWNERS coverage; summarizes all 23 smells (`blocking` vs. `ignored` vs.
  `review`) plus the top 5 hotspot files. Broken prerequisites or scan errors
  exit `2`; governance gaps and diagnostic smell summaries exit `0`.
- Parse TypeScript tagged templates with type arguments, such as
  ``sql<Row>`SELECT 1` ``. Tree-sitter-typescript 0.23.2, the latest release,
  recovers them with a zero-width `!`, and the scan exited `2` with a parse
  error. That inserted `!` is no longer a syntax error; every other error or
  missing node still exits `2`.
- Parse TypeScript import types that tree-sitter-typescript 0.23.2 rejects:
  `import("m").T<U>`, `import("m").T[K]`, and `import("m")` or
  `typeof import("m").f` inside call type arguments. When a file fails its first
  parse, Smells reparses a same-length copy with these import types blanked.
  Dynamic `import("m")` calls are left as they are, and any error that remains
  still exits `2`.
- Parse invalid `\u` and `\x` escapes in tagged templates, such as
  ``String.raw`C:\Users\alice\user.ts` ``. ECMAScript allows them because the
  tag receives the raw text, but tree-sitter rejects them. The reparse turns
  each into the same-length `\q`. The same escapes in an untagged template or a
  string are real syntax errors and still exit `2`. This also covers a template
  that opens on such an escape, as in ``String.raw`\u-1` ``, where tree-sitter
  loses the template node. A template whose `${}` substitution holds a string,
  comment, regex or nested template is not rewritten, so it still exits `2`.
- Parse TypeScript `in` and `out` variance annotations on type parameters, such
  as `class Declaration<out Handler>`, which tree-sitter-typescript 0.23.2
  rejects. The reparse blanks the modifiers in type parameter lists that failed
  to parse; any error that remains still exits `2`.
- Key the portable fact cache on the TypeScript compatibility parser as well.
  Before this, a change to which files parse could still serve a cached parse
  error from an earlier build for files whose content had not changed.
- Calibrate against twelve production codebases (axum, ripgrep, tokio, serde,
  httpx, rich, flask, fastapi, zod, hono, vite and typescript-eslint). Rule
  versions are unchanged:
  - Test code never blocks. A finding whose every location is test code (a
    conventional test path, a Cargo `tests`, `examples` or `benches` target root,
    a Rust `#[cfg(test)]` module, or a `#[test]` or `#[rstest]` function) is an
    `indicator` whose explanation says so. `unused_code` reports test
    declarations as a separate `<path>::unused-test-declarations` finding, so a
    production declaration in the same file still blocks.
  - `duplicate_functions` joins passing pairs into connected families and
    reports one finding per family, with the other members as related symbols.
    Rust bodies with the same qualified symbol, which are mutually exclusive cfg
    alternatives such as `#[cfg(unix)]` and `#[cfg(windows)]` versions of one
    function, are not compared.
  - `unused_code` treats Rust `_` names, items under `#[allow]` or `#[expect]`
    naming `dead_code` or `unused`, exported TypeScript `_` declarations and
    single-underscore Python protocol hooks such as `_missing_` as reachable.
  - `python.function_arguments` no longer counts keyword-only parameters that
    have a default. Keyword-only parameters without a default still count.
  - `data_clumps` counts each distinct slot population once, so repeated
    identical signatures no longer exhaust `maximum_group_combinations`.
- Recalibrate against the same twelve codebases until at least 90% of sampled
  findings were true positives or defensible, with no rule holding two false
  positives in one language (315 of 322, 97.8%; see
  `docs/calibration/v0.7.0.md`). Each changed rule's version moves:
  - `foreign_accesses` and `navigation_chains` move to `3` in every language.
    Locals bound from owned state, Rust pattern bindings from `self`, and
    dotted chains rooted in owned names are owned; navigation runs stop at
    calls with arguments and skip standard conversions.
  - `alternative_interfaces`, `divergent_change`, `shotgun_surgery`,
    `port_conformance`, `nominal_slot_contract` and `library_capabilities`
    move to `2` in every language. The history rules count only production
    responsibilities, so test, docs, example, script and config files are not
    owners, and skip mechanical sweeps (formatting, lint, typing, whitespace,
    `doc:`, dependency bumps) and reverts. `port_conformance` no longer reports
    trait default methods, cfg-gated twin declarations, macro-generated
    methods, ABC concrete methods or type-parameter constraints.
    `library_capabilities` counts a TypeScript assignment only when its target
    chain is rooted in an import or a host global, and ignores type
    annotations and `setattr` on the own receiver.
  - Python and TypeScript `alternative_interfaces` compare ordered 4-token
    shingles, and the default `minimum_similarity_basis_points` moves from
    `8200` to `6200`. Rust keeps `8200`.
  - `function_arguments`, `repeated_dispatch`, `parallel_inheritance` and
    `dependency_contract` move to `2` in Python and TypeScript;
    `python.unused_code`, `typescript.primitive_slots` and
    `typescript.temporary_fields` move to `2`; `rust.unused_code` moves to
    `3`.
- Fix the remaining calibration false positives without changing any rule
  version, threshold or policy mode. All 316 sampled findings the final scan
  still reports are true positives or defensible:
  - The history rules (`divergent_change`, `shotgun_surgery`) do not count a
    file change whose only edit adds, removes or moves lint, formatter,
    type-checker or coverage suppressions (`eslint-disable`, `@ts-expect-error`,
    `noqa`, `type: ignore`, Rust `#[allow]`/`#[expect]` lines). Patches are read
    without fetching missing objects; in a blobless partial clone every changed
    file still counts.
  - `rust.alternative_interfaces` reads the owner's own unqualified type name
    as `Self`, so constructors returning `Result<Owner>` in different owners share one
    interface.
  - Python and TypeScript `alternative_interfaces` compare effective method
    sets that include methods inherited from authored bases.
  - Python and TypeScript `dependency_contract` treat members the enclosing
    class declares or uses on its own receiver as owned; TypeScript `#private`
    members never count.
  - `python.library_capabilities` does not count assignments to an attribute an
    authored class declares as assignable (an annotated field or an
    `@name.setter` property).
- Run a fourth calibration round on a fresh scan of eleven of the twelve
  codebases (fastapi was skipped) and fix the false positives it found, without
  changing any rule version, threshold or policy mode. 26 of 248 sampled
  findings were false positives; all 26 are fixed:
  - The history rules do not count a file whose only change is a move with
    unchanged content, or whose only edit replaces string literals assigned to
    `version`, `VERSION` or `__version__`. Commit subjects that add, fix, drop
    or update type hints, type annotations, Python support or Python versions
    are sweeps; a subject that only mentions them, such as a bug fix, is not.
  - TypeScript class properties holding an arrow function or function
    expression are methods, not fields. Overload signatures and their
    implementation count as one method. `comment_share` excludes directive
    comments such as `@ts-expect-error`, `noqa` and `type: ignore`, and Python
    `#:` attribute doc comments.
  - Python field sets exclude dunder class attributes and `@name.setter`
    properties, `data_class` skips `Enum` subclasses, `dependency_contract`
    treats sunder names such as `_value_` as public, and
    `library_capabilities` does not count writes to authored classes or their
    methods.
  - `typescript.library_capabilities` treats `process.env` writes as ordinary
    use.
  - `typescript.foreign_accesses` treats a local closure's parameter as owned
    when every call passes it owned state. `rust.foreign_accesses` treats
    bindings from `match *self` arms as owned.
  - `rust.data_clumps` does not count constructors of the struct that declares
    the group as supporters. `rust.unused_type_parameters` does not count a
    marker trait's type parameters, or a trait type parameter that some impl
    header gives a concrete argument or omits for its default. `rust.unused_code` treats functions nested in
    an item under `#[allow(dead_code)]` as allowed. `rust.navigation_chains`
    treats `into_owned`, `to_str`, `to_string_lossy`, `as_path` and
    `to_path_buf` as transparent conversions.
- Fix detector bugs found in code review, without changing any rule version,
  threshold or policy mode:
  - The history rules' suppression-only check counts unchanged context lines on
    both sides of a hunk, so a change next to an added suppression still counts.
    A reordered line is a change, and a move counts as move-only only when a
    deleted file's lines reappear in a newly created file. Git's `a/` and `b/`
    patch prefixes are forced, so `diff.noprefix` or `diff.mnemonicPrefix` in the
    user's Git config cannot change the result.
  - `python.library_capabilities` counts an assignment through an imported name,
    such as `requests.Session.headers = ...`, even when an authored class has a
    field of that name. Writes through a `@property` or `@cached_property`
    reached from `self` or `cls` count, and `Class.method.attr = ...` is excluded
    only when that class declares the method.
  - `typescript.foreign_accesses` treats a closure parameter as owned only when
    every use of the closure is a direct call. A closure called inside another
    call, such as `if (visit(other.root))`, or passed as a callback, such as
    `forEach(visit)`, binds nothing.
  - A TypeScript property holding a generator function is a method only, not a
    field as well.
  - `library_capabilities` treats a relative import, or a Python import of the
    project's own top-level package or module, as project code rather than a
    library, so `flask.session.permanent = True` inside flask and writes to
    zod's own `core.globalConfig` no longer count. A Python mutation through an
    imported name, such as `monkeypatch.setattr(FormData, ...)` on starlette's
    `FormData`, counts even when an authored class shares the name.
- When a `--base` ratchet run has several blockers of one rule with equal
  burden, mark the ones already in the base as legacy and report the newly added
  one as the regression. Before, the tie went to path order, so adding a copy of
  flask's `send_file` in `src/flask/attachments.py` was reported as
  `helpers.py:417` and `testing.py:49`. The number of regressions is unchanged.
- Resolve `mod` declarations in Cargo target roots other than `lib.rs` and
  `main.rs` (files directly in `tests/`, `examples/` and `benches/`,
  `src/bin/*.rs` and `build.rs`) next to the root file. Before, the scan exited
  `2` with a missing module source.
- Accept two imports that bind one name, such as axum's `FromRef` trait and
  derive macro, unless a path resolves through that name.
- Name the line and column in every parse error:
  `parse error in <path>:<line>:<column>: <reason>`.
- Parse TypeScript overloaded call signatures, `export type * from`, and
  members named `abstract`, which tree-sitter-typescript 0.23.2 rejects.
- Grade a `smells doctor` scan with errors as `Incomplete` instead of a score,
  because the skipped code cannot be vouched for.

## 0.6.0 - 2026-10-14

- Classify high-confidence Python, TypeScript, and Rust database migration source
  roles without removing migration code from the measured corpus, and report exact
  canonical entrypoint findings as visible nonblocking review signals.
- Inventory recognized Drizzle, Prisma, SQLx, Diesel, and Refinery SQL migration
  artifacts as `migration_body_not_analyzed`, with staged/working parity and
  source-first budget enforcement.
- Advance the report contract from schema 7 to schema 11, adding versioned
  migration detectors, exact declaration provenance, unresolved artifact
  candidates, and SQLx integrity metadata; introduce rule version 2 for the line
  metrics whose applicability recognizes exact migration declaration roles.
- Identify the embedded concept-catalog and source-manifest versions directly in
  every JSON report while retaining `implementation_sha256` for exact artifact
  identity.
- Preserve each external registry's Trusted Publisher identity by dispatching PyPI,
  npmjs.com, and crates.io as top-level workflows, while validating the originating
  owner-approved Release run and waiting for every publication result.

## 0.5.0 - 2026-09-25

- Embed one versioned `when_to_ignore` record for each of the 23 canonical smells,
  inherited by all 28 rules and available offline through policy, table, log, and
  JSON interfaces.
- Add strict source-local `smells: ignore[exact-rule-id] -- reason` directives for
  the next declaration, with fail-closed validation and fully visible ignored
  findings.
- Introduce report schema 7 with compact measurements, matched findings, stable
  finding IDs, normalized guidance, and suppression audit records.
- Add the complete numbered Finding Log with an error/blocking/ignored/review
  Issue Index and exact detail-line pointers, while keeping hook stdout compact.
- Precompute alternative-interface features and charge pair budgets only for
  candidates that survive deterministic exact filters.
- Add offline cross-language suppression tests and an opt-in live freshness check
  for attributed Refactoring.Guru guidance.
- Report pair-budget failures against the exact incomplete rule with charged and
  configured comparison counts, and retain its suppressions as
  `unverified_due_to_incomplete_rule` instead of falsely declaring them unused.

## 0.4.0 - 2026-09-21

- Run all 28 rules and report all 23 canonical smells by default without requiring
  consuming repositories to generate provider-evidence bundles.
- Add built-in Rust, Python, and TypeScript collectors for type-shape, CRAP risk,
  dead code, architecture, inheritance, delegation, and coupling indicators.
- Capture up to 200 Git commits automatically for divergent-change and
  shotgun-surgery indicators, binding the captured history into `input_sha256`;
  selected history rules are explicitly incomplete when Git is unavailable.
- Keep `--evidence` as an optional per-rule higher-fidelity override.
- Report only scanner-owned inputs as required; compiler, coverage, type, test,
  and project-contract bundles are optional overrides.
- Preserve non-negotiable Refactoring.Guru research: an agent must open and read
  the exact emitted URL before review or remediation, or stop as incomplete.

## 0.3.0 - 2026-09-20

- Prepare the prebuilt scanner wheels as the `smells` PyPI tool package.
- Add `@mindful-time/smells` plus five exact-version native npm packages without
  install scripts or runtime downloads, published identically to npmjs.com and
  GitHub Packages.
- Prepare the verified Rust source package as `smells` on crates.io.
- Bootstrap the first npm release interactively from the immutable GitHub Release;
  subsequent npm releases use tokenless Trusted Publishing.
- Verify every registry by installing the released version after publication.

## 0.2.1 - 2026-09-20

- License the project under the OSI-approved MIT License.
- Embed `LICENSE` in standalone archives and binary Python wheels.

## 0.2.0 - 2026-09-20

- Activate all 28 policy rules by default for Rust, Python, and TypeScript.
- Add deterministic uv-style policy group selection and resolved-policy reporting.
- Add prebuilt standalone archives and binary Python wheels for five host targets.
- Add fork-only pull-request CI, release checksums, CycloneDX/SPDX SBOMs, and
  signed immutable GitHub Release attestations.

## 0.1.0 - 2026-09-19

- Initial deterministic multi-language scanner and self-hosted quality gates.
