// Centralized public env config. Vite inlines `import.meta.env.VITE_*` at
// build time, while the server injects `window.__ENV__` at request time for
// Docker/runtime configuration.

declare global {
  interface Window {
    __ENV__?: PublicEnv
  }
}

export type AuthMode = "inline" | "redirect"

export type PublicEnv = {
  apiUrl?: string
  authRegistrationDomain?: string
  authPassphraseDomains?: string
  authMode?: AuthMode
}

function trimTrailingSlash(value: string): string {
  return value.replace(/\/$/, "")
}

function readRuntimeEnv(): PublicEnv {
  if (typeof window !== "undefined") {
    return window.__ENV__ ?? {}
  }

  const env = (
    globalThis as { process?: { env?: Record<string, string | undefined> } }
  ).process?.env

  return {
    apiUrl: env?.VITE_API_URL ?? env?.API_URL,
    authRegistrationDomain: env?.VITE_AUTH_REGISTRATION_DOMAIN ?? env?.AUTH_REGISTRATION_DOMAIN,
    authPassphraseDomains: env?.VITE_AUTH_PASSPHRASE_DOMAINS ?? env?.AUTH_PASSPHRASE_DOMAINS,
    authMode: (env?.VITE_AUTH_MODE ?? env?.AUTH_MODE) as AuthMode | undefined,
  }
}

const runtimeEnv = readRuntimeEnv()

export const API_URL = trimTrailingSlash(
  runtimeEnv.apiUrl ??
    import.meta.env.VITE_API_URL ??
    "https://herald-api.panit.dev"
)

export const AUTH_REGISTRATION_DOMAIN = runtimeEnv.authRegistrationDomain ?? import.meta.env.VITE_AUTH_REGISTRATION_DOMAIN
export const AUTH_PASSPHRASE_DOMAINS = (runtimeEnv.authPassphraseDomains ?? import.meta.env.VITE_AUTH_PASSPHRASE_DOMAINS ?? "").split(",").filter(Boolean)

export const AUTH_MODE: AuthMode =
  runtimeEnv.authMode ??
  (import.meta.env.VITE_AUTH_MODE as AuthMode | undefined) ??
  "inline"
