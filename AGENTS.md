# Agents & Conventions

## Conventional Commits

This project follows **Conventional Commits** (<https://www.conventionalcommits.org/>).

Available types: feat, fix, chore, refactor, docs, style, test, ci, perf
Scope must be one of: `api`, `auth`, `db`, `ui`, `mail`, `queue`, `infra`

```
<type>(<optional scope>): <short summary>

[optional body]

[optional footer(s)]
```

## Backend (REST API)

The backend lives in `crates/api/` and is a **Rust** binary built with **axum 0.8**.
It uses **PostgreSQL** (via diesel + diesel-async) for relational data, a local
filesystem blob store for raw email bodies and attachments, and an in-process
`RealtimeHub` that serves WebSocket connections for mailbox events.

The `herald-api` binary takes a subcommand, like `pyratite-server`; with none it
prints help and exits. `serve` runs the server; admin commands live in
`crates/api/src/cli/`, one module each, and set up only what they need (the
database, Pyratite access), never the server's full state.

```
herald-api serve     # run the API (the Docker image's default command)
herald-api migrate   # apply pending migrations and exit; needs only DATABASE_URL
herald-api receiver|sender|mail ...  # a directory's mail units (see below)
herald-api --help    # list every subcommand
```

Run locally with Docker Compose:

```
docker compose -f infra/compose.yml up
```

or with Cargo (`bun dev:api` is `cargo run -p herald-api -- serve`).

Database migrations are embedded in the binary (`diesel_migrations`) and `serve`
applies them on startup. To apply them without starting the server:

```
# local, against DATABASE_URL from .env
bun db:migrate

# a deployed database, from the image
docker compose -f infra/compose.yml run --rm api migrate
```

## Email Receiver (Cloudflare Workers)

The inbound email entry point lives in `packages/workers-receiver/` and runs as a
**Cloudflare Worker** (Hono). It receives raw RFC 822 messages and POSTs them to
the Rust API at `/internal/mail/inbound`. On failure it stages the raw email in
**R2** under `inbound/`; the Rust API replays these on startup via a recovery scan.
Each receiver has its own worker deployment and its own bucket: the top level of
`wrangler.jsonc` is the default directory's (`herald-inbound`), and every other
receiver is a named Wrangler environment with its own bucket (`--env <name>`).

Receivers and senders belong to a **Pyratite directory**. A user may use only
units in their own directory; operators administer units with the
`herald-api receiver|sender|mail` commands until Pyratite directory roles are
available. The commands are thin wrappers over `crates/api/src/units/`, the
service layer the directory-admin UI will reuse. They take a directory ID,
never a domain: the domain is the one Pyratite reports verified for the directory
(remote service tokens need `domain_read`), and creating a receiver or setting
a sender is refused without one. Secrets come from stdin, never argv. Nothing
is configured from the environment: there is no system receiver, no env
sender, and no `HERALD_INTERNAL_SECRET`. A receiver has one token, used in both
directions; the worker holds it as `HERALD_RECEIVER_TOKEN`. A directory has at
most one receiver and one sender, and they serve the directory's single
Pyratite-verified domain; units store no domain. Liveness is computed, never
stored: a receiver is live while `enabled` (the operator's switch) and Pyratite,
as cached in `mail_domains`, verifies its directory's domain; a sender also
needs SPF, DKIM and DMARC to pass. MX is diagnostic only. One reconciliation
job refreshes the cached Pyratite status per directory and the mail DNS every
three minutes and never writes units; a failed Pyratite read or DNS lookup keeps
the last result. Mail paths never call Pyratite. Pending mail without a receiver
is retained, never delivered elsewhere, and `receiver delete` is refused while
the receiver holds undelivered or staged mail. See
`internal-docs/email-units.md`.

Watershed cutover for the default directory (`D=00000000-0000-0000-0000-000000000001`):
drop the removed env vars (`HERALD_INTERNAL_SECRET`, `HERALD_WORKER_URL`,
`SYSTEM_*`, `RESEND_API_KEY`, `AWS_*`). The migrated deployment receiver keeps
its token and worker URL (check `receiver list --directory $D`); on a fresh
database keep the Cloudflare worker's current token with
`printf %s "$OLD_SECRET" | herald-api receiver create $D --worker-url <url> --token-stdin`.
Store the same value as the worker's `HERALD_RECEIVER_TOKEN` before deploying
it. Then `sender set $D ...`, `mail records set $D ...`, and `mail check $D`.
A receiver in another directory (panit.so) needs its own worker and R2 bucket,
never `herald-inbound` (the worker's top-level, no-`--env` deploy stays
panit.dev's). With `-c packages/workers-receiver/wrangler.jsonc --env panit-so`
on `wrangler deploy` and `secret put`: `wrangler r2 bucket create herald-inbound-panit-so`;
set `HERALD_API_URL` as the existing worker has it; `wrangler deploy`;
`herald-api receiver create <dir> --worker-url <that worker's URL>`; put the
printed token as `wrangler secret put HERALD_RECEIVER_TOKEN`; route panit.so's
Email Routing to `herald-receiver-panit-so` (not `herald-receiver`); then
`mail check <dir>`. See `internal-docs/email-units.md`.

Run locally with:

```
bun dev:receiver
```

## Frontend (UI)

The web frontend lives in `packages/ui/` and is a **React 19** PWA built with
Vite 8, TanStack Router/Query, Radix UI, and Tailwind 4.

Run locally with:

```
bun dev:ui
```

When you have updated routes, have routeTree.gen.ts regenerated and staged before committing.

## Browser interaction

Use `http://localhost:3000` for real browser testing. Run the API in Pyratite test
mode (`PYRATITE_TEST_PROVIDER=true` plus `cargo run -p herald-api --features
test-provider -- serve`); every request is then authenticated as a fixed test identity,
so no login or cookie domain is needed.

## Build & Test

The `herald-api` binary takes a subcommand, like `pyratite-server`; with none it
prints help and exits. Admin commands live in `crates/api/src/cli/`, one module
each, and set up only what they need, never the server's full state.

```bash
cargo run -p herald-api -- serve     # run the API (bun dev:api); the image's default
cargo run -p herald-api -- migrate   # apply migrations and exit (bun db:migrate)
cargo run -p herald-api -- --help    # list every subcommand

# Mail units, per directory (ID from Pyratite); secrets on stdin, JSON on stdout
herald-api receiver create <directory-id> --worker-url <url> [--name <n>] [--token-stdin]
herald-api receiver list|rotate-token|set-worker-url|enable|disable|delete ...
herald-api sender set <directory-id> resend --api-key-stdin
herald-api sender set <directory-id> ses --region <r> --access-key-id <id> --secret-stdin
herald-api sender list|enable|disable|delete ...
herald-api mail records set|show <directory-id> ...
herald-api mail check <directory-id>

docker compose -f infra/compose.yml run --rm api migrate   # from the image
docker compose -f infra/compose.yml run --rm -T api receiver list   # -T to pipe secrets

# Tests; the ignored ones need DATABASE_URL (see .env)
cargo test -p herald-api --features test-provider -- --include-ignored
cargo test -p herald-api -- --include-ignored
cargo clippy -p herald-api --all-targets --features test-provider
bun test:receiver && bun typecheck:receiver   # the Cloudflare worker
```

Browser testing: run the API in Pyratite test mode (`PYRATITE_TEST_PROVIDER=true` plus
`cargo run -p herald-api --features test-provider -- serve`).

<!-- BEGIN BEADS INTEGRATION v:1 profile:minimal hash:46cd31e7 -->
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
   bd dolt push
   git push
   git status
   ```
5. **Hand off** - Summarize changes, validation, issue status, and any blocked sync/commit/push step

**Critical rules:**
- Explicit user or orchestrator instructions override this Beads block.
- Do not commit or push without clear authority from the active profile or the current user request.
- If a required sync or push is blocked, stop and report the exact command and error.
<!-- END BEADS INTEGRATION -->

<!-- BEGIN BEADS CODEX SETUP: generated by bd setup codex -->
## Beads Issue Tracker

Use Beads (`bd`) for durable task tracking in repositories that include it. Use the `beads` skill at `.agents/skills/beads/SKILL.md` (project install) or `~/.agents/skills/beads/SKILL.md` (global install) for Beads workflow guidance, then use the `bd` CLI for issue operations.

### Quick Reference

```bash
bd ready                # Find available work
bd show <id>            # View issue details
bd update <id> --claim  # Claim work
bd close <id>           # Complete work
bd prime                # Refresh Beads context
```

### Rules

- Use `bd` for all task tracking; do not create markdown TODO lists.
- Run `bd prime` when Beads context is missing or stale. Codex 0.129.0+ can load Beads context automatically through native hooks; use `/hooks` to inspect or toggle them.
- Keep persistent project memory in Beads via `bd remember`; do not create ad hoc memory files.

**Architecture in one line:** issues live in a local Dolt DB; sync uses `refs/dolt/data` on your git remote; `.beads/issues.jsonl` is a passive export. See https://github.com/gastownhall/beads/blob/main/docs/core-concepts/sync-concepts.md for details and anti-patterns.
<!-- END BEADS CODEX SETUP -->
