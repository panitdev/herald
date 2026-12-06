import type { RegistrationInfo } from "@panit/surge-client"
import type { AuthOptions } from "@panit/surge-auth-react"

/**
 * Explicit deployment policy; never infer optional methods from account existence.
 * Create account is offered for addresses in the domain Surge reports from
 * GET /v1/registration while signup is open; `registration` returns that answer,
 * or null until it has been read.
 */
export function inlineAuthOptions(
  registration: () => RegistrationInfo | null = () => null,
  passphraseDomains: string[] = [],
): Pick<AuthOptions, "capabilities"> {
  const passphrase = new Set(passphraseDomains.map((domain) => domain.trim().toLowerCase()))
  return {
    capabilities: ({ identifier_display }) => {
      const domain = identifier_display.split("@")[1]?.toLowerCase()
      const info = registration()
      const open = info?.enabled ? info.domain?.toLowerCase() : undefined
      return {
        registration: Boolean(domain && domain === open),
        passphrase: Boolean(domain && passphrase.has(domain)),
      }
    },
  }
}
