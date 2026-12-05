import { describe, expect, test } from 'bun:test'

import worker from './index'

const secret = 'test-secret'

type StoredObject = {
  body: Uint8Array
  httpMetadata: Record<string, unknown>
  customMetadata: Record<string, string>
}

function makeEnv(initial: Record<string, string>) {
  const store = new Map<string, StoredObject>(
    Object.entries(initial).map(([key, value]) => [
      key,
      {
        body: new TextEncoder().encode(value),
        httpMetadata: { contentType: 'message/rfc822' },
        customMetadata: {},
      },
    ]),
  )

  return {
    env: {
      HERALD_API_URL: 'https://api.test',
      HERALD_RECEIVER_TOKEN: secret,
      R2: {
        async list({ prefix }: { prefix: string }) {
          return {
            objects: [...store.entries()]
              .filter(([key]) => key.startsWith(prefix))
              .map(([key, object]) => ({
                key,
                size: object.body.byteLength,
                uploaded: new Date('2026-06-21T00:00:00Z'),
                customMetadata: object.customMetadata,
              })),
          }
        },
        async get(key: string) {
          return store.get(key) ?? null
        },
        async put(key: string, body: Uint8Array, options?: { httpMetadata?: Record<string, unknown>; customMetadata?: Record<string, string> }) {
          store.set(key, {
            body,
            httpMetadata: options?.httpMetadata ?? {},
            customMetadata: options?.customMetadata ?? {},
          })
        },
        async delete(key: string) {
          store.delete(key)
        },
      },
    },
    store,
  }
}

function request(url: string, init?: RequestInit) {
  return new Request(url, {
    ...init,
    headers: {
      Authorization: `Bearer ${secret}`,
      ...init?.headers,
    },
  })
}

describe('unprocessed R2 recovery endpoints', () => {
  test('fetches an object by query key with message-id characters', async () => {
    const key = 'inbound/1781957572049-<CALxcYY914rfKe3Ti+OBHwNhe3PHXZf8_0NxrgjmYznRq73pN+w@mail.gmail.com>.eml'
    const { env } = makeEnv({ [key]: 'raw mime' })

    const res = await worker.fetch(
      request(`https://worker.test/internal/unprocessed?key=${encodeURIComponent(key)}`),
      env,
    )

    expect(res.status).toBe(200)
    expect(await res.text()).toBe('raw mime')
  })

  test('keeps compatibility with older path-key requests', async () => {
    const key = 'inbound/1781966051108-30fc37b3-35c6-4065-86b2-7041ffe9fe13.eml'
    const { env } = makeEnv({ [key]: 'uuid raw mime' })

    const res = await worker.fetch(request(`https://worker.test/internal/unprocessed/${key}`), env)

    expect(res.status).toBe(200)
    expect(await res.text()).toBe('uuid raw mime')
  })

  test('moves fetched mail to processed by query key', async () => {
    const key = 'inbound/1781959047886-<CALxcYY85bFyTWZo76hY4NusiU-PxaPda7vcUW6ax=Yg9xWp-UQ@mail.gmail.com>.eml'
    const { env, store } = makeEnv({ [key]: 'raw mime' })

    const res = await worker.fetch(
      request(`https://worker.test/internal/unprocessed?key=${encodeURIComponent(key)}`, {
        method: 'DELETE',
      }),
      env,
    )

    expect(res.status).toBe(200)
    expect(store.has(key)).toBe(false)
    expect(store.has(`processed/${key.slice('inbound/'.length)}`)).toBe(true)
  })
})

describe('receiver token', () => {
  test('staging endpoints refuse any other token', async () => {
    const { env } = makeEnv({})
    const res = await worker.fetch(
      new Request('https://worker.test/internal/unprocessed', {
        headers: { Authorization: 'Bearer some-other-token' },
      }),
      env,
    )
    expect(res.status).toBe(401)
  })

  test('inbound mail is delivered with the same token', async () => {
    const { env, store } = makeEnv({})
    const calls: { url: string; authorization: string | null }[] = []
    const realFetch = globalThis.fetch
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      calls.push({
        url: String(input),
        authorization: new Headers(init?.headers).get('Authorization'),
      })
      return new Response(null, { status: 200 })
    }) as typeof fetch
    try {
      const message = {
        raw: new Response('raw mime').body,
        from: 'a@example.test',
        to: 'b@example.test',
        headers: new Headers(),
      } as unknown as ForwardableEmailMessage
      await worker.email(message, env as never, {} as ExecutionContext)
    } finally {
      globalThis.fetch = realFetch
    }
    expect(calls).toEqual([
      { url: 'https://api.test/internal/mail/inbound', authorization: `Bearer ${secret}` },
    ])
    expect(store.size).toBe(0)
  })
})
