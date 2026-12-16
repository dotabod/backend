// The GSI client only needs an acknowledgement. Serialize these once and skip
// Express's per-request ETag hashing for POST / without changing GET caching.
const replies = {
  invalid: JSON.stringify({ error: 'Invalid token, skipping auth check' }),
  missing: JSON.stringify({ error: 'Invalid request! No token provided.' }),
  offline: JSON.stringify({ error: 'Stream offline' }),
  ok: JSON.stringify({ status: 'ok' }),
  pending: JSON.stringify({ error: 'Still validating token, skipping requests until auth' }),
}

export interface GsiResponse {
  end: (body: string) => void
  setHeader: (name: string, value: string) => void
  status: (code: number) => void
}

export const replyGsi = function replyGsi(res: GsiResponse, reply: keyof typeof replies): void {
  res.status(200)
  res.setHeader('Content-Type', 'application/json; charset=utf-8')
  res.end(replies[reply])
}
