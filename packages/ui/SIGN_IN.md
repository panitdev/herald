# Herald sign-in

Herald uses `@panit/surge-client` 0.3 and the headless flow controller and React
parts from `@panit/surge-auth-react`. The identifier is submitted once to
`/v1/flows/{id}/identify`; password, passphrase, registration and TOTP requests
use the resulting flow binding. Expired flows restart at the identifier step.

`AUTH_MODE` (or `VITE_AUTH_MODE` for static builds) selects the experience:

- `inline` is the self-hosted default. Herald renders the shared sign-in parts.
- `redirect` sends the browser through the API's `/v1/login` to the configured
  Surge Auth UI and back to Herald. Panit's production build uses this mode;
  set `VITE_AUTH_MODE=redirect` in its Compose environment as well.

The profile menu's **Switch account** action enters Surge's account chooser with
`intent=add_account`. Surge selects the account and directory. Herald has no
workspace picker, workspace membership or workspace creation UI. Settings use
the session's canonical address and directory ID; mail units are read-only until
Surge directory roles are available. Operators provision units as described in
the operator mail-unit documentation (`internal-docs/email-units.md`).

## Self-hosted inline setup

Set `VITE_API_URL` to Herald's browser-facing API origin and `CORS_ORIGIN` on the
API to Herald's UI origin (for example `http://localhost:3000`). The first
`CORS_ORIGIN` is also the credential-entry origin of the browser perimeter Herald
mounts at `/v1`. Use a single UI origin for inline sign-in: adding an origin only
to the session-management CORS zone does not authorize credential entry.

For remote Surge, its upstream browser perimeter must allow Herald's UI origin
in the credential-entry zone (`SURGE_AUTH_UI_ORIGIN`), authorize the Herald return
origin, and enable `SURGE_ALLOW_SERVED_INLINE=true`. Session-read CORS alone is
insufficient. Herald's remote service token also needs `browser_proxy`. For a
multi-app deployment with a hosted Auth UI, use redirect mode instead of changing
the credential-entry origin for other applications.

The 0.3 identify response does not expose directory capabilities. Optional inline
methods are therefore hidden unless the operator supplies explicit policy:

- `AUTH_REGISTRATION_DOMAIN` / `VITE_AUTH_REGISTRATION_DOMAIN`: a verified domain
  of an **open, self-service** directory. After identifying an address in that
  domain, the user can choose Create account. Leave unset for managed directories.
- `AUTH_PASSPHRASE_DOMAINS` / `VITE_AUTH_PASSPHRASE_DOMAINS`: comma-separated domains
  whose directory policy permits passphrase sign-in and recovery.

These settings only control presentation; Surge authorizes every submission.
The UI applies the same domain policy to known and unknown accounts. No addresses
are composed from usernames or a deployment mail domain.

## Package patch

`surge-auth-react` 0.1.0's npm tarball exports uncompiled TSX with `npm:` React
imports and lacks React declarations. The root Bun patch supplies the compiled
React module and declarations and corrects the exports. Keep `patches/` in Docker's
build context before `bun install --frozen-lockfile`. Remove the patch once a
published upstream release includes these npm artifacts.
