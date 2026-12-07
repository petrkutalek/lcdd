# Rules for work in this repository

These rules apply to every task.

- Write every artifact in English: code, comments, commit messages, branch names, PR titles and descriptions, documentation.
- Never change the version yourself: `Cargo.toml` `version`, `Cargo.lock`, version headings in `CHANGELOG.md`, `.TH` lines in the man pages. New entries go under `## Unreleased`.
- Make each change on its own new branch, started from the latest `origin/main`. Open a **draft** pull request for it and assign it to `petrkutalek`. Do not merge it and do not mark it ready for review. With the GitHub REST API: `POST repos/{owner}/{repo}/pulls` with `draft=true`, then `POST repos/{owner}/{repo}/issues/{number}/assignees` with `assignees[]=petrkutalek`.
- Any test or tool that makes HTTP calls must reuse one persistent connection (HTTP/1.1 keep-alive):
  - Python: one `http.client.HTTPConnection`, or one session object inside a `with` block, for all requests. Never open a new connection per request.
  - Shell: `curl` keeps the connection only within one invocation, so make several requests in one call (several URLs, or `--next`) instead of one `curl` per request.
- Python: comments in English on the line above the statement, never inline after it; use context managers (`with`); scripts must run with `uv run` (PEP 723 inline metadata if they need dependencies); standard library only unless there is no alternative.
- Before you push, run the checks of `.github/workflows/ci.yml`:

  ```bash
  cargo fmt --check
  cargo clippy --locked --all-targets --features hw-tests -- -D warnings
  cargo test --locked --release
  mandoc -T lint -W warning contrib/man/lcdd.8 contrib/man/lcdd-mcp.1
  bash tests/completion.sh
  cargo build --locked --release
  uv run tests/e2e.py target/release/lcdd
  ```

## Task instructions

- Pre-release consistency pass: [`.github/prompts/pre-release-cleanup.md`](.github/prompts/pre-release-cleanup.md)
