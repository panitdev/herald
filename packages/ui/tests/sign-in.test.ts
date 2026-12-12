import { expect, test } from "bun:test"
import { PyratiteClient, type Session } from "@pyratite/client"
import { createElement } from "react"
import { renderToStaticMarkup } from "react-dom/server"
import { AuthController, AuthRoot, AuthStage, IdentifierInput, PasswordInput } from "@pyratite/auth-react"
import { inlineAuthOptions } from "../lib/inline-auth"
import { cachedUserMatchesSession, profileUser } from "../lib/auth-user"

const session = {
  id: "session", directory_id: "directory", directory_kind: "managed", username: "unrelated-name",
  address: "jane.doe@tenant.test", address_id: "address",
  identity: { id: "principal", directory_id: "directory", username: "unrelated-name", display_name: "Jane", avatar_url: null, state: "active", created_at: "", updated_at: "" },
  issued_at: "", expires_at: "", authenticated_via: "password",
} satisfies Session
const success = { session, return_to: null, policy: {} }

function transport(replies: unknown[]) {
  const requests: { url: string; body: Record<string, unknown>; credentials?: string }[] = []
  const client = new PyratiteClient({ baseUrl: "https://pyratite.test", fetch: (async (url, init) => {
    requests.push({ url: String(url), body: init?.body ? JSON.parse(String(init.body)) : {}, credentials: init?.credentials })
    const reply = replies.shift()
    if (!reply) throw Error("Unexpected request")
    return reply instanceof Response ? reply : Response.json(reply)
  }) as typeof fetch })
  return { client, requests }
}
const flow = { flow_id: "flow", csrf_token: "csrf", registration_mode: "open" }
const identified = { next: "password", identifier_display: "jane.doe@tenant.test" }

test("inline identifies once, then sends bound password and TOTP credentials", async () => {
  const { client, requests } = transport([flow, identified, { status: "totp_required", return_to: null }, success])
  const auth = new AuthController({ client, ...inlineAuthOptions() })
  await auth.start()
  await auth.identify("jane.doe@tenant.test")
  await auth.submitPassword("test-only-password")
  expect(auth.getSnapshot().stage).toBe("totp")
  await auth.submitTotp("123456")
  expect(auth.getSnapshot().result?.session.address).toBe(session.address)
  expect(requests.map((request) => new URL(request.url).pathname)).toEqual(["/v1/login", "/v1/flows/flow/identify", "/v1/flows/flow/password", "/v1/flows/flow/totp"])
  expect(requests[1]!.body).toEqual({ identifier: "jane.doe@tenant.test", csrf_token: "csrf" })
  expect(requests[2]!.body).toEqual({ password: "test-only-password", csrf_token: "csrf" })
  expect(requests[3]!.body).toEqual({ code: "123456", csrf_token: "csrf" })
  expect(requests.every((request) => request.credentials === "include")).toBe(true)
})

test("redirect uses the login URL and never starts an inline flow", async () => {
  const { client, requests } = transport([])
  let destination = ""
  await new AuthController({ client, mode: "redirect", returnTo: "https://herald.test/inbox", navigate: (url) => { destination = url } }).start()
  const url = new URL(destination)
  expect(url.pathname).toBe("/v1/login")
  expect(url.searchParams.get("return_to")).toBe("https://herald.test/inbox")
  expect(requests).toEqual([])
  expect(new URL(client.loginUrl("https://herald.test/inbox", { intent: "add_account" })).searchParams.get("intent")).toBe("add_account")
})

test("expired credentials discard the binding and return to identifier", async () => {
  const { client } = transport([flow, identified, Response.json({ error: "session_expired" }, { status: 410 }), { ...flow, flow_id: "fresh" }])
  const auth = new AuthController({ client })
  await auth.start()
  await auth.identify("jane.doe@tenant.test")
  await auth.submitPassword("test-only-password")
  expect(auth.getSnapshot().stage).toBe("identifier")
  expect(auth.getSnapshot().identifierDisplay).toBeNull()
  expect(auth.getSnapshot().flow?.id).toBe("fresh")
})

test("optional methods follow domain policy for known and unknown identifiers", () => {
  const { capabilities } = inlineAuthOptions(() => ({ enabled: true, domain: "open.test" }), ["open.test"])
  for (const identifier_display of ["known@open.test", "unknown@open.test"]) {
    expect(capabilities!({ ...identified, next: "password", identifier_display })).toEqual({ registration: true, passphrase: true })
  }
  expect(capabilities!({ ...identified, next: "password" })).toEqual({ registration: false, passphrase: false })
})

test("Create account follows Pyratite's registration answer, not a host domain", () => {
  const open = { next: "password" as const, identifier_display: "jane@open.test" }
  expect(inlineAuthOptions().capabilities!(open).registration).toBe(false)
  expect(inlineAuthOptions(() => null).capabilities!(open).registration).toBe(false)
  expect(inlineAuthOptions(() => ({ enabled: false, domain: "open.test" })).capabilities!(open).registration).toBe(false)
  expect(inlineAuthOptions(() => ({ enabled: true, domain: null })).capabilities!(open).registration).toBe(false)
  expect(inlineAuthOptions(() => ({ enabled: true, domain: "other.test" })).capabilities!(open).registration).toBe(false)
  expect(inlineAuthOptions(() => ({ enabled: true, domain: "Open.Test" })).capabilities!(open).registration).toBe(true)
})

test("registration and recovery submit credentials without resending a username", async () => {
  for (const method of ["register", "recover", "passphrase"] as const) {
    const { client, requests } = transport([flow, identified, success])
    const auth = new AuthController({ client, ...inlineAuthOptions(() => ({ enabled: true, domain: "tenant.test" }), ["tenant.test"]) })
    await auth.start()
    await auth.identify("jane.doe@tenant.test")
    auth.choose(method)
    if (method === "register") await auth.register("test-only-password")
    if (method === "recover") await auth.recoverPassword("test-only-phrase", "test-only-password")
    if (method === "passphrase") await auth.submitPassphrase("test-only-phrase")
    expect(auth.getSnapshot().stage).toBe("complete")
    expect(requests[2]!.body).not.toHaveProperty("username")
    expect(requests[2]!.body).not.toHaveProperty("identifier")
  }
})

test("profile and settings use session address and directory, never the username", () => {
  const user = profileUser({ id: "herald-user", username: "wrong", address: "old@other.test", addresses: [], display_name: "Jane", avatar_url: null }, session, null)
  expect(user.address).toBe("jane.doe@tenant.test")
  expect(user.addresses).toEqual([session.address])
  expect(user.directoryId).toBe("directory")
  expect(cachedUserMatchesSession(user, session)).toBe(true)
  expect(cachedUserMatchesSession(user, { ...session, directory_id: "other-directory" })).toBe(false)
  expect(cachedUserMatchesSession(user, { ...session, identity: { ...session.identity, id: "other-principal" } })).toBe(false)
})

test("published React parts render the active stage with the shared controller", async () => {
  const { client } = transport([flow, identified])
  const controller = new AuthController({ client })
  await controller.start()
  const render = () => renderToStaticMarkup(createElement(AuthRoot, {
    controller,
    children: [
      createElement(AuthStage, { key: "identifier", stage: "identifier", children: createElement(IdentifierInput) }),
      createElement(AuthStage, { key: "password", stage: "password", children: createElement(PasswordInput) }),
    ],
  }))
  expect(render()).toContain('name="identifier"')
  expect(render()).not.toContain('name="password"')
  await controller.identify("jane.doe@tenant.test")
  expect(render()).toContain('name="password"')
  expect(render()).not.toContain('name="identifier"')
})
