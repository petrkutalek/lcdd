# Instructions: pre-release consistency pass for lcdd

Instructions for an LLM agent that prepares the repository for a release.

## General rules (apply to every task in this repository)

- Write every artifact in English: code, comments, commit messages, branch names, PR titles and descriptions, documentation.
- Never change the version yourself: `Cargo.toml` `version`, `Cargo.lock`, version headings in `CHANGELOG.md`, `.TH` lines in the man pages. New entries go under `## Unreleased`.
- Make each change on its own new branch, started from the latest `origin/main`. Open a **draft** pull request for it and assign it to `petrkutalek`. Do not merge it and do not mark it ready for review.
- Any test or tool that makes HTTP calls must reuse one persistent connection (HTTP/1.1 keep-alive):
  - Python: one `http.client.HTTPConnection`, or one session object inside a `with` block, for all requests. Never open a new connection per request.
  - Shell: `curl` keeps the connection only within one invocation, so make several requests in one call (several URLs, or `--next`) instead of one `curl` per request.
- Python: comments in English on the line above the statement, never inline after it; use context managers (`with`); scripts must run with `uv run` (PEP 723 inline metadata if they need dependencies); standard library only unless there is no alternative.

## Task

After many changes the project may be inconsistent. Analyze the state of `main` and prepare **one** draft PR that fixes this. It must not change architecture or behavior. The result should read as if one senior developer wrote all of it in a single session.

### 1. Read the whole project first

Read every file before you edit anything: `src/**`, `src/bin/lcdd-mcp/**`, `build.rs`, `tests/`, `tools/`, `contrib/` (man pages, bash completions, systemd unit), `docs/` (DESIGN.md, API.md, HW-TESTING.md, openapi.yaml, the SVG diagrams), `README.md`, `CHANGELOG.md`, `.github/workflows/`. Build a list of the facts the code defines: CLI options and their defaults, HTTP endpoints, query parameters, status fields, error codes, MCP tools and their parameters, power states, constants, file paths. Every check below compares the documentation against this list.

### 2. Code (style only)

- Clean, consistent, idiomatic Rust: the same naming, error handling, module layout, ordering of items, import style, doc comments (`//!` / `///`) and logging style in every file.
- Safe: no new `unsafe`; no `unwrap`/`expect` on paths that can fail at runtime unless an invariant guarantees success, in which case a comment names the invariant; explicit integer conversions; no silently ignored errors.
- Reasonably minimal: remove dead code, unused items, duplicate helpers, redundant clones and casts, and outdated or wrong comments. Add no dependencies.
- Do not change public behavior: the same CLI, HTTP API, MCP tools, wire protocol, timing and output formats. If a fix would need a behavior change, leave the code as it is and list the issue in the PR description under "Not changed".
- Python in `tests/` and `tools/`, and shell scripts: the same rules, plus the general rules above.

### 3. Documentation consistent with the code

- README, DESIGN, API, HW-TESTING, openapi.yaml, CHANGELOG and the diagrams (`docs/*.svg`) must match the code: names, defaults, endpoints, fields, states and limits. Fix each mismatch on the documentation side.
- Remove outdated content (behavior that no longer exists, closed open points, superseded designs). Before removing a section, grep the code, tests and other documents for references to it (e.g. `DESIGN §3.4`, `HW-TESTING §8.12`) and update or remove each one. If section numbers change, update every cross-reference.
- Diagrams: check every label, state and arrow against the code. Edit the SVG source by hand; keep the existing visual style.
- CHANGELOG: entries under `## Unreleased` must describe the actual changes since the last release precisely. Do not rewrite released sections, except to fix a statement that is factually wrong. Add one `Unreleased` entry for this cleanup.

### 4. Language and style of the documentation

- American English throughout (`behavior`, `initialize`, `color`).
- Clear and concise; each fact stated in one place. Other places link to it instead of repeating it.
- One style: the same terms for the same things (pick one term for e.g. "display" vs. "screen", "device" vs. "module" and use it everywhere), the same heading style, the same formatting of options, endpoints, units and numbers, and the same tense and voice.

### 5. Man pages and bash completion

- `contrib/man/lcdd.8` and `contrib/man/lcdd-mcp.1` must list exactly the options, defaults, value sets, signals, exit statuses, files and environment variables in `src/cli.rs` and `src/bin/lcdd-mcp/`. Do not touch the `.TH` version or date.
- `contrib/bash-completion/lcdd` and `lcdd-mcp` must complete exactly the same options and value sets.
- Extend `tests/completion.sh` if it does not cover every option.

### 6. Verification (all of these must pass before you push)

The same checks as `.github/workflows/ci.yml`:

```bash
cargo fmt --check
cargo clippy --locked --all-targets --features hw-tests -- -D warnings
cargo test --locked --release
mandoc -T lint -W warning contrib/man/lcdd.8 contrib/man/lcdd-mcp.1
bash tests/completion.sh
cargo build --locked --release
uv run tests/e2e.py target/release/lcdd
```

Also compare the `--help` output of both binaries with the man pages and completions.

### 7. Pull request

- Branch: `cleanup/pre-release-<short-topic>` from the latest `origin/main`.
- Split the work into commits by area (code, docs, man/completion), with clear imperative commit messages.
- Open a draft PR assigned to `petrkutalek`. With the GitHub REST API: `POST repos/{owner}/{repo}/pulls` with `draft=true`, then `POST repos/{owner}/{repo}/issues/{number}/assignees` with `assignees[]=petrkutalek`.
- Description:
  - **Summary**: what kind of inconsistencies were fixed.
  - **Changes**: one list per area (code, documentation, diagrams, man pages and completions, tests).
  - **Removed outdated content**: what was removed, and which references in code and docs were updated.
  - **Not changed**: issues found that would change behavior or architecture, each with a file and line.
  - **Verification**: the commands from step 6 and their results.
