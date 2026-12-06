import { Hono } from 'hono'
import { bearerAuth } from 'hono/bearer-auth'
import type { Context } from 'hono'

type WorkerBindings = {
  R2: R2Bucket
  HERALD_API_URL: string
  // The receiver's one token, used in both directions: this worker presents
  // it to herald's /internal/mail/inbound (identifying which receiver, and so
  // which directory, is delivering), and herald presents it to this worker's
  // /internal/* staging endpoints. Issued by `herald-api receiver create` or
  // `rotate-token`.
  HERALD_RECEIVER_TOKEN: string
}

// Carries the SMTP envelope recipient (`message.to`) to herald's inbound
// endpoint. Read by crates/api/src/routes/internal.rs.
const ENVELOPE_TO_HEADER = 'X-Herald-Envelope-To'

type AppEnv = { Bindings: WorkerBindings }
type AppContext = Context<AppEnv>

const app = new Hono<AppEnv>()

app.get('/health', async (c) => {
  return c.json({
    status: "ok"
  })
})

// All /internal/* endpoints require the receiver token
app.use('/internal/*', async (c, next) => {
  const middleware = bearerAuth<AppEnv>({ token: c.env.HERALD_RECEIVER_TOKEN })
  return middleware(c, next)
})

// List unprocessed mail (first page, up to 1000 objects).
// Response shape matches Axum's UnprocessedItem { key: string }.
app.get('/internal/unprocessed', async (c) => {
  const key = c.req.query('key')
  if (key) return getUnprocessedObject(c, key)

  // R2 lists custom metadata only when asked. It carries the envelope
  // recipient (`to`) for replay and the `receiver` marker Herald uses to skip
  // objects another receiver's worker staged.
  const list = await c.env.R2.list({ prefix: 'inbound/', include: ['customMetadata'] })
  const items = list.objects.map((obj) => ({
    key: obj.key,
    size: obj.size,
    uploadedAt: obj.uploaded.toISOString(),
    metadata: obj.customMetadata ?? {},
  }))
  return c.json(items)
})

app.delete('/internal/unprocessed', async (c) => {
  const key = c.req.query('key')
  if (!key) return c.notFound()
  return deleteUnprocessedObject(c, key)
})

// Backward compatibility for older API builds that pass the R2 key in the path.
app.get('/internal/unprocessed/*', async (c) => {
  return getUnprocessedObject(c, keyFromPath(c))
})

// Move message from inbound/ to processed/ (mark as processed).
// R2 has no rename — copy then delete.
app.delete('/internal/unprocessed/*', async (c) => {
  return deleteUnprocessedObject(c, keyFromPath(c))
})

function keyFromPath(c: AppContext): string {
  return c.req.path.slice('/internal/unprocessed/'.length)
}

async function getUnprocessedObject(c: AppContext, key: string): Promise<Response> {
  if (!key.startsWith('inbound/')) return c.notFound()

  const object = await c.env.R2.get(key)
  if (!object) return c.notFound()

  return new Response(object.body, {
    headers: { 'Content-Type': 'message/rfc822' },
  })
}

async function deleteUnprocessedObject(
  c: AppContext,
  key: string,
): Promise<Response> {
  if (!key.startsWith('inbound/')) return c.notFound()

  const object = await c.env.R2.get(key)
  if (!object) return c.notFound()

  const processedKey = 'processed/' + key.slice('inbound/'.length)
  await c.env.R2.put(processedKey, object.body, {
    httpMetadata: object.httpMetadata,
    customMetadata: object.customMetadata ?? undefined,
  })
  await c.env.R2.delete(key)

  return c.json({ ok: true, processedKey })
}

// Marks staged mail with the receiver that staged it: the hex SHA-256 of its
// token, the digest Herald stores as the receiver's `inbound_token_hash`. Each
// receiver's worker should stage into its own bucket; if two ever share one,
// Herald's recovery skips objects marked with another receiver's token.
async function receiverMarker(token: string): Promise<string> {
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(token))
  return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, '0')).join('')
}

export default {
  async email(message: ForwardableEmailMessage, env: WorkerBindings, _ctx: ExecutionContext) {
    // message.raw is a ReadableStream — wrap in Response to get arrayBuffer
    const raw = await new Response(message.raw).arrayBuffer()
    let failure = 'Axum inbound failed'

    try {
      const res = await fetch(`${env.HERALD_API_URL}/internal/mail/inbound`, {
        method: 'POST',
        headers: {
          'Content-Type': 'message/rfc822',
          Authorization: `Bearer ${env.HERALD_RECEIVER_TOKEN}`,
          // The SMTP envelope recipient. Herald delivers by it, not by the
          // To/Cc/Bcc headers, which miss Bcc and mailing-list recipients.
          [ENVELOPE_TO_HEADER]: message.to,
        },
        body: raw,
      })

      if (res.ok) {
        return
      }

      failure = `Axum rejected inbound mail (${res.status})`
    } catch (error) {
      failure = error instanceof Error
        ? `Axum inbound request failed: ${error.message}`
        : 'Axum inbound request failed'
    }

    const key = `inbound/${Date.now()}-${message.headers.get('message-id') ?? crypto.randomUUID()}.eml`

    // Fallback to R2 only when the Axum ingest request fails.
    await env.R2.put(key, raw, {
      httpMetadata: { contentType: 'message/rfc822' },
      customMetadata: {
        from: message.from,
        // The envelope recipient; Herald's recovery scan reads it from the
        // listing's metadata and delivers the replayed mail by it.
        to: message.to,
        receivedAt: new Date().toISOString(),
        receiver: await receiverMarker(env.HERALD_RECEIVER_TOKEN),
      },
    })

    // Throw so Workers Email can retry/bounce, while Axum recovery can replay from R2.
    throw new Error(`${failure}; staged in R2 as ${key}`)
  },

  fetch: app.fetch,
}
