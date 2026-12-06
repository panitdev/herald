import { describe, expect, test } from 'bun:test'

import worker from './index'

const secret = 'test-secret'
// `printf %s test-secret | sha256sum`; Herald's `receivers::hash_token` test
// pins the same value.
const secretMarker = '9caf06bb4436cdbfa20af9121a626bc1093c4f54b31c0fa937957856135345b6'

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
  const listCalls: unknown[] = []

  return {
    env: {
      HERALD_API_URL: 'https://api.test',
      HERALD_RECEIVER_TOKEN: secret,
      R2: {
        // Like R2 (compatibility date 2022-08-04 or later): custom metadata
        // is listed only when `include` asks for it.
        async list(options: { prefix: string; include?: string[] }) {
          listCalls.push(options)
          const { prefix, include } = options
          return {
            objects: [...store.entries()]
              .filter(([key]) => key.startsWith(prefix))
              .map(([key, object]) => ({
                key,
                size: object.body.byteLength,
                uploaded: new Date('2026-06-21T00:00:00Z'),
                customMetadata: include?.includes('customMetadata')
                  ? object.customMetadata
                  : undefined,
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
    listCalls,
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

describe('staging ownership', () => {
  test('lists staged objects with their custom metadata', async () => {
    const key = 'inbound/1-a.eml'
    const { env, store, listCalls } = makeEnv({ [key]: 'raw mime' })
    store.get(key)!.customMetadata = { receiver: secretMarker }

    const res = await worker.fetch(request('https://worker.test/internal/unprocessed'), env)

    expect(res.status).toBe(200)
    // Without `include`, R2 listings carry no customMetadata.
    expect(listCalls).toEqual([{ prefix: 'inbound/', include: ['customMetadata'] }])
    const items = (await res.json()) as { key: string; metadata: Record<string, string> }[]
    expect(items.map((i) => [i.key, i.metadata.receiver])).toEqual([[key, secretMarker]])
  })

  test('staged mail is marked with the hash of the receiver token', async () => {
    const { env, store } = makeEnv({})
    const realFetch = globalThis.fetch
    globalThis.fetch = (async () => new Response(null, { status: 503 })) as unknown as typeof fetch
    try {
      const message = {
        raw: new Response('raw mime').body,
        from: 'a@example.test',
        to: 'b@example.test',
        headers: new Headers({ 'message-id': '<m@example.test>' }),
      } as unknown as ForwardableEmailMessage
      await expect(worker.email(message, env as never, {} as ExecutionContext)).rejects.toThrow(
        'staged in R2',
      )
    } finally {
      globalThis.fetch = realFetch
    }
    const staged = [...store.values()]
    expect(staged.length).toBe(1)
    expect(staged[0].customMetadata.receiver).toBe(secretMarker)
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

describe('envelope recipient', () => {
  async function deliver(env: never, outcome: number | Error) {
    const calls: Headers[] = []
    const realFetch = globalThis.fetch
    globalThis.fetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
      calls.push(new Headers(init?.headers))
      if (outcome instanceof Error) throw outcome
      return new Response(null, { status: outcome })
    }) as typeof fetch
    let thrown: unknown
    try {
      // A Bcc'd copy: the headers name someone else, only the envelope names
      // this recipient.
      const message = {
        raw: new Response('To: someone@elsewhere.test\r\n\r\nbody').body,
        from: 'a@example.test',
        to: 'bcc-recipient@example.test',
        headers: new Headers({ 'message-id': '<m1@example.test>' }),
      } as unknown as ForwardableEmailMessage
      await worker.email(message, env, {} as ExecutionContext)
    } catch (error) {
      thrown = error
    } finally {
      globalThis.fetch = realFetch
    }
    return { calls, thrown }
  }

  test('is forwarded with live delivery', async () => {
    const { env, store } = makeEnv({})
    const { calls, thrown } = await deliver(env as never, 200)
    expect(thrown).toBeUndefined()
    expect(calls).toHaveLength(1)
    expect(calls[0].get('X-Herald-Envelope-To')).toBe('bcc-recipient@example.test')
    expect(store.size).toBe(0)
  })

  for (const [name, outcome] of [
    ['refuses it', 503],
    ['is unreachable', new Error('connection refused')],
  ] as const) {
    test(`is staged with the copy when herald ${name}, and listed for replay`, async () => {
      const { env, store } = makeEnv({})
      const { thrown } = await deliver(env as never, outcome)
      expect(thrown).toBeInstanceOf(Error)
      expect(store.size).toBe(1)
      const [key, staged] = [...store.entries()][0]
      expect(key.startsWith('inbound/')).toBe(true)
      expect(staged.customMetadata.to).toBe('bcc-recipient@example.test')

      const res = await worker.fetch(request('https://worker.test/internal/unprocessed'), env)
      const items = (await res.json()) as { key: string; metadata: Record<string, string> }[]
      expect(items).toHaveLength(1)
      expect(items[0].key).toBe(key)
      expect(items[0].metadata.to).toBe('bcc-recipient@example.test')
    })
  }
})
