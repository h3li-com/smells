# smells

[![CI](https://github.com/mindful-time/smells/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/mindful-time/smells/actions/workflows/ci.yml)
[![PyPI](https://img.shields.io/pypi/v/smells)](https://pypi.org/project/smells/)
[![PyPI downloads/month](https://api.pepy.tech/personalized-badge/smells?period=month&units=none&left_color=grey&right_color=green&left_text=PyPI%20downloads%2Fmonth)](https://pepy.tech/projects/smells)
[![npm](https://img.shields.io/npm/v/%40mindful-time%2Fsmells)](https://www.npmjs.com/package/@mindful-time/smells)
[![npm downloads/month](https://img.shields.io/npm/dm/%40mindful-time%2Fsmells?label=npm%20downloads)](https://www.npmjs.com/package/@mindful-time/smells)
[![crates.io](https://img.shields.io/crates/v/smells)](https://crates.io/crates/smells)
[![crates.io downloads (90d)](https://img.shields.io/crates/dr/smells?label=crates.io%20downloads%20%2890d%29)](https://crates.io/crates/smells)
[![License](https://img.shields.io/github/license/mindful-time/smells)](LICENSE)

**Stop code smells and AI slop before they reach `main`.**

`smells` scans **Rust, Python, and TypeScript** for **23 classic code smells** (28 rules grounded in Fowler & Beck's *Refactoring*, Mäntylä & Lassenius's taxonomy, and Refactoring.Guru, plus CRAP risk scores). It is one fast native binary, gives the exact same result every run, and never executes your code. Point it at `main` with `--base` and it blocks only smells your branch adds or makes worse—no baseline file to maintain, so legacy debt never blocks a commit.

## 1. Install

Pick one channel—every one ships the same native binary:

```sh
uv tool install smells==0.7.0                                    # Python
npm install --save-dev --save-exact @mindful-time/smells@0.7.0   # Node
cargo install --locked --version 0.7.0 smells                    # Rust
```

Standalone binaries for macOS, Linux, and Windows are on the [v0.7.0 release page](https://github.com/mindful-time/smells/releases/tag/v0.7.0).

## 2. Try it in 10 seconds (zero config)

Run `smells doctor` in any Rust, Python, or TypeScript repo—no flags or policy file needed:

```sh
smells doctor
```

```text
Codebase Health
  ██████████████████░░  90/100  Great
  1 files · 1 blocking · 0 ignored · 0 review warnings · 1/23 smells matched
  Score formula: 100 base - 10 blocking - 0 review (75+ Great, 50-74 Needs work, <50 Critical)

By Category (applicable smells)
  Bloaters           1/5 active   clean: Data Clumps, Large Class, Long Method, Primitive Obsession
  OO Abusers         0/4 active   all clean
  Change Preventers  0/3 active   all clean
  Dispensables       0/6 active   all clean
  Couplers           0/5 active   all clean

Smells (hard blockers first)
  Smell                Category  Blocking  Ignored  Review
  Long Parameter List  bloaters         1        0       0

Next steps
  1. smells init
  2. smells check
```

`smells doctor` checks your setup (policy, Git history, coverage, `AGENTS.md`, `CODEOWNERS`, `.gitignore` for scan output, and a pre-commit hook), prints your 0–100 health score with its formula, shows active vs. clean smells across all 5 categories, ranks production hotspots first, computes both recent burndown (`--base` / `origin/main` / `HEAD~10`) and lifetime **Maturation since adoption**, and tells you the exact next step. If it can't find LCOV coverage, it offers to run your coverage tool so CRAP (`complex untested functions`) scores use real numbers (skip with `--no-prompt`; a decline is remembered).

## 3. Set up & gate your branch (one offline command)

Run `smells init --hook` to write a starter `quality-policy.json` from the embedded rule packs ([Python](examples/python-quality-policy.json), [TypeScript](examples/typescript-quality-policy.json), or [Rust](examples/quality-policy.json)), ignore generated scan artifacts in `.gitignore`, and install a pre-commit hook that gates only newly introduced smells:

```sh
smells init --hook
smells check --base origin/main
```

```text
✗ Blocked: 1 new or worsened blocking smell(s) since origin/main (0 legacy blocking smell(s) unchanged; 1 review, 0 ignored).

Lifetime burn rate (since adoption 56e1659, across 12 commits (33d))
  • Blockers 70 -> 30 (-40, -57%)
  • Review   1 -> 1 (+0)
  • Trend    Improving · ~3.3 blockers burned/commit (~8.5/week) · ~9 commits to 0 blockers at this pace

Blocking findings (showing 1 of 1)
  F000001  orders.py:1:1  Long Parameter List (`publish`)
           blocking · python.function_arguments · parameter count 8, matches > 7

Summary: 1 blocking · 1 review · 0 ignored · 0 errors · base origin/main (0 legacy unchanged, delta +1)
Next: fix and re-stage, or check valid ignore rules with `smells policy show`.
Finding Log: smells-findings.log
Start at the Issue Index, then read every referenced detail.
```

- Terminal output gives a colored, spaced verdict, multi-line lifetime repo-maturation burn rate (backed by an uncommitted local ledger in `.git/smells/burn-rate.jsonl`, read-only telemetry that never weakens gating), 2-line finding cards, and a direct `Next:` hint on blockers (pass `--no-color` or set `NO_COLOR=1` for plain text; piped output keeps greppable single-line rows).
- Scope any command (`doctor`, `check`, `policy show`, or `init --hook`) to specific categories or smells using `--bloaters`, `--oo-abusers`, `--change-preventers`, `--dispensables`, `--couplers`, `--category=NAME`, or `--smell=NAME` (e.g. `smells doctor --bloaters`, `smells check --smell=long-method`, `smells init --hook --bloaters`). All value flags accept `--flag=value` syntax.
- `smells-findings.log` remains a complete, lossless log for coding agents—including a structured `Burn rate | ...` header line alongside raw evidence, contracts, source excerpts, and ignore guidance.
- Leave off `--base` to check the whole repository. Without `--base`, `smells check` exits 1 on every blocking finding, including old ones; `smells doctor` reports the same findings but exits 0 because it is a health report, not the gate, and its next steps say so. `smells init` adds `smells-findings.log`, `smells-report.json`, and `lcov.info` to `.gitignore` automatically.

## How blocking works

| Exit | Meaning |
| ---: | --- |
| `0` | Clean (no new or worse blocking smells; review warnings may still be in the log) |
| `1` | A blocking smell was added or got worse—fix it |
| `2` | The scan couldn't finish (bad policy, parse error, shallow clone, unused ignore…). Never clean |

- **Hard blockers vs. review warnings:** Starter policies block on **Long Method**, **Long Parameter List**, **Large Class**, **Duplicate Code**, and **Dead Code** (`"mode": "required"`). All other smells still run as non-blocking review signals (`"mode": "report"`). Flip any rule to `"required"` in `quality-policy.json` whenever you want it to block.
- **Ignoring intentional code:** Only when a finding's `when_to_ignore` guidance genuinely applies, place a comment right above the declaration with the exact rule ID and reason (`//` in Rust and TypeScript):

```python
# smells: ignore[python.function_arguments] -- stable external API
def publish(a, b, c, d, e, f, g, h):
    ...
```

Ignored findings stay visible in reports. Unknown, malformed, or unused ignores exit `2`.

## Automate (pre-commit, CI, coding agents)

### Pre-commit

Run `smells init --hook` to install a `.git/hooks/pre-commit` script automatically (safe for unborn initial commits and existing repos). `--staged` scans the exact Git index snapshot you are about to commit. Or with [`pre-commit`](https://pre-commit.com/):

```yaml
repos:
  - repo: local
    hooks:
      - id: smells
        name: smells
        language: system
        entry: uvx --from smells==0.7.0 smells check --staged --base HEAD
        pass_filenames: false
```

Node projects can use `npx --no-install smells check --staged --base HEAD`; Rust projects can call `smells check --staged --base HEAD` directly. Commits that stage nothing the scan reads (no scanned source, manifest, migration file, symbolic link, or policy change, such as docs or CI edits) skip the scan and pass instantly; every other commit is fully scanned. A commit that adds a new `smells: ignore` blocks by default so every suppression gets reviewed (commit with `--no-verify` once approved).

### CI

Copy a fail-closed template from [`examples/ci/`](examples/ci/): [GitHub Actions](examples/ci/github-actions-smells.yml), [Azure Pipelines](examples/ci/azure-pipelines-smells.yml), and [`CODEOWNERS`](examples/ci/CODEOWNERS). Always fetch full history (`fetch-depth: 0`)—shallow clones exit `2` instead of reporting history rules clean. See [CI setup](docs/project-integration.md#ci-gate-templates).

### Coding agents

No MCP server or plugin needed—works with Claude Code, Codex, Pi, and any agent that runs CLI commands. Add this to `AGENTS.md` (and `@AGENTS.md` to `CLAUDE.md` for Claude Code):

```md
## Smell review

- Run `smells check --base origin/main --report smells-report.json` before reviewing or refactoring code smells.
- Treat exit code `2` as an incomplete scan, never as clean.
- Open `smells-findings.log`, start at the Issue Index, and fix every `scanner_error` and `blocking` finding first.
- Before fixing or ignoring a finding, read its reference URL and `when_to_ignore` guidance.
- Add `smells: ignore[exact-rule-id] -- reason` only when that guidance really applies, never just to pass a hook.
- Make small, behavior-preserving edits, then rerun tests and `smells check`.
```

## Languages & smells

| Language | Files | Starter policy |
| --- | --- | --- |
| Rust | `.rs` | [`quality-policy.json`](examples/quality-policy.json) |
| Python | `.py`, `.pyi` | [`python-quality-policy.json`](examples/python-quality-policy.json) |
| TypeScript | `.ts`, `.tsx`, `.mts`, `.cts` | [`typescript-quality-policy.json`](examples/typescript-quality-policy.json) |

<details>
<summary>All 23 smells (28 rules), checked in every language</summary>

| Category | Smells |
| --- | --- |
| **Bloaters** | Long Method, Large Class, Primitive Obsession, Long Parameter List, Data Clumps |
| **OO Abusers** | Alternative Classes with Different Interfaces, Refused Bequest, Switch Statements, Temporary Field |
| **Change Preventers** | Divergent Change, Parallel Inheritance Hierarchies, Shotgun Surgery |
| **Dispensables** | Comments, Duplicate Code, Data Class, Dead Code, Lazy Class, Speculative Generality |
| **Couplers** | Feature Envy, Inappropriate Intimacy, Incomplete Library Class, Message Chains, Middle Man |

Definitions and provenance are embedded in [`rules/sources-v1.json`](rules/sources-v1.json) and [`rules/concept-catalog-v1.json`](rules/concept-catalog-v1.json) (Fowler & Beck 1e/2e, Mäntylä & Lassenius 2006, Refactoring.Guru, plus research candidates from Lanza–Marinescu 2006 and DECOR 2010).

</details>

Not supported yet: Java, Kotlin, JavaScript, and JSX. `smells` complements your compiler, type checker, tests, and security tools—it does not replace them.

## Commands

| Command | What it does |
| --- | --- |
| `smells init` | Offline setup: writes starter `quality-policy.json`, scans with it (sizing `maximum_pairs`, excluding broken fixture folders, naming rules that cannot run yet), updates `.gitignore`, and installs pre-commit hook with `--hook` |
| `smells doctor` | Zero-config health score, 5-category scorecard, smell table, burn rate & trend, setup checks, and next steps |
| `smells check` | Scan the current folder (`--base REF` checks only changes; `--path DIR` scans another folder; filter with `--bloaters`, `--smell=...`, etc.) |
| `smells check --staged --base HEAD` | Scan staged files before committing |
| `smells catalog` | List all 5 smell categories, filter flags, 23 canonical smell IDs, and bundled rule IDs |
| `smells policy show` | Show active rules and thresholds in your policy |
| `smells policy upgrade` | Move your policy to this scanner's rule contracts, keeping your modes and parameter values (`--dry-run` previews) |
| `smells contracts validate` | Validate your policy file |
| `smells rules` | List every rule in a language pack |

Run `smells --help` for every flag.

## Docs & contributing

- [Project integration](docs/project-integration.md): policies, monorepos, test & migration roles, coverage/CRAP, CI
- [Report format & `--base` ratchet](docs/report-interface.md)
- Rule contracts: [Rust](docs/rust-rule-contracts.md) · [Python](docs/python-rule-contracts.md) · [TypeScript](docs/typescript-rule-contracts.md)
- Internals: [Architecture](docs/architecture.md) · [Migration analysis](docs/migration-code-analysis.md) · [Provider evidence](docs/provider-evidence.md) · [Distribution](docs/package-distribution.md) · [Releases](docs/release-process.md) · [Governance](docs/repository-governance.md)

Every package is built from one signed, immutable GitHub Release with checksums and CycloneDX/SPDX SBOMs. Run `make pre-commit-push` before committing or pushing; pull requests come from a fork.

[MIT License](LICENSE)
