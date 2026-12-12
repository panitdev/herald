import { PyratiteClient } from "@pyratite/client"
import { API_URL } from "./env"

/**
 * Herald's binding to the generic auth stack: one client pointed at the `/v1`
 * perimeter Herald's API mounts (Pyratite's `browser_router`, embedded or
 * proxied). Everything else — session state, the dialog, the gate — lives in
 * `components/ui/pyratite-auth` and `@pyratite/auth-react` and knows
 * nothing about Herald.
 */
let pyratiteClientSingleton: PyratiteClient | null = null

export function getPyratiteClient(): PyratiteClient {
  if (!pyratiteClientSingleton) {
    pyratiteClientSingleton = new PyratiteClient({ baseUrl: API_URL })
  }
  return pyratiteClientSingleton
}
