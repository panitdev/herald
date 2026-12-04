# Project Instructions for AI Agents

This file provides instructions and context for AI coding agents working on this project.

<!-- BEGIN BEADS INTEGRATION v:1 profile:minimal hash:1105d646 -->
## Beads Issue Tracker

This project uses **bd (beads)** for issue tracking. Run `bd prime` to see full workflow context and commands.

### Quick Reference

```bash
bd ready              # Find available work
bd show <id>          # View issue details
bd update <id> --claim  # Claim work
bd close <id>         # Complete work
```

### Rules

- Use `bd` for ALL task tracking — do NOT use TodoWrite, TaskCreate, or markdown TODO lists
- Run `bd prime` for detailed command reference and session close protocol
- Use `bd remember` for persistent knowledge — do NOT use MEMORY.md files

**Architecture in one line:** issues live in a local Dolt DB; sync uses `refs/dolt/data` on your git remote; `.beads/issues.jsonl` is a passive export. See https://github.com/gastownhall/beads/blob/main/docs/core-concepts/sync-concepts.md for details and anti-patterns.

## Agent Context Profiles

The managed Beads block is task-tracking guidance, not permission to override repository, user, or orchestrator instructions.

- **Conservative (default)**: Use `bd` for task tracking. Do not run git commits, git pushes, or Dolt remote sync unless explicitly asked. At handoff, report changed files, validation, and suggested next commands.
- **Minimal**: Keep tool instruction files as pointers to `bd prime`; use the same conservative git policy unless active instructions say otherwise.
- **Team-maintainer**: Only when the repository explicitly opts in, agents may close beads, run quality gates, commit, and push as part of session close. A current "do not commit" or "do not push" instruction still wins.

## Session Completion

This protocol applies when ending a Beads implementation workflow. It is subordinate to explicit user, repository, and orchestrator instructions.

1. **File issues for remaining work** - Create beads for anything that needs follow-up
2. **Run quality gates** (if code changed) - Tests, linters, builds
3. **Update issue status** - Close finished work, update in-progress items
4. **Handle git/sync by active profile**:
   ```bash
   # Conservative/minimal/default: report status and proposed commands; wait for approval.
   git status

   # Team-maintainer opt-in only, unless current instructions forbid it:
   git pull --rebase
   git push
   git status
   ```
5. **Hand off** - Summarize changes, validation, issue status, and any blocked sync/commit/push step

**Critical rules:**
- Explicit user or orchestrator instructions override this Beads block.
- Do not commit or push without clear authority from the active profile or the current user request.
- If a required sync or push is blocked, stop and report the exact command and error.
<!-- END BEADS INTEGRATION -->


## Build & Test

The `herald-api` binary takes a subcommand, like `surge-server`; with none it
prints help and exits. Admin commands live in `crates/api/src/cli/`, one module
each, and set up only what they need, never the server's full state.

```bash
cargo run -p herald-api -- serve     # run the API (bun dev:api); the image's default
cargo run -p herald-api -- migrate   # apply migrations and exit (bun db:migrate)
cargo run -p herald-api -- --help    # list every subcommand
docker compose -f infra/compose.yml run --rm api migrate   # from the image

# Tests; the ignored ones need DATABASE_URL (see .env)
cargo test -p herald-api --features test-provider -- --include-ignored
cargo test -p herald-api -- --include-ignored
cargo clippy -p herald-api --all-targets --features test-provider
```

Browser testing: run the API in Surge test mode (`SURGE_TEST_PROVIDER=true` plus
`cargo run -p herald-api --features test-provider -- serve`).

## Architecture Overview

_Add a brief overview of your project architecture_

## Conventions & Patterns

_Add your project-specific conventions here_

## Email unit ownership

Receivers and senders belong to a **Surge directory**. A user may use only
units in their own directory; operators administer units until Surge directory
roles are available. The bundled worker authenticates as the deployment's system
receiver, provisioned on startup from `HERALD_INTERNAL_SECRET`,
`SYSTEM_RECEIVER_DOMAIN`, and `SYSTEM_DIRECTORY_ID` (default: Surge's default
directory UUID). Startup requires Surge to report the domain verified for that
directory; remote service tokens need `domain_read`. Existing receivers are
suspended (not live) on verification failure so their staged mail can still be
recovered. A directory has at most one receiver and one sender, and they serve
the directory's single Surge-verified domain; units store no domain. Liveness
is computed, never stored: a receiver is live while `enabled` (the operator's
switch) and Surge, as cached in `mail_domains`, verifies its directory's
domain; a sender also needs SPF, DKIM and DMARC to pass. MX is diagnostic only.
One reconciliation job refreshes the cached Surge status per directory and the
mail DNS every three minutes and never writes units; a failed Surge read or DNS
lookup keeps the last result. Mail paths never call Surge. See
`internal-docs/email-units.md`.
