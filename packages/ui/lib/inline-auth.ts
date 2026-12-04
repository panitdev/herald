import type { AuthOptions } from "@panit/surge-auth-react"

/** Explicit deployment policy; never infer optional methods from account existence. */
export function inlineAuthOptions(registrationDomain?: string, passphraseDomains: string[] = []): Pick<AuthOptions, "registrationDomain" | "capabilities"> {
  const registration = registrationDomain?.trim().toLowerCase() || undefined
  const passphrase = new Set(passphraseDomains.map((domain) => domain.trim().toLowerCase()))
  return {
    registrationDomain: registration,
    capabilities: ({ identifier_display }) => {
      const domain = identifier_display.split("@")[1]?.toLowerCase()
      return {
        registration: Boolean(domain && domain === registration),
        passphrase: Boolean(domain && passphrase.has(domain)),
      }
    },
  }
}
