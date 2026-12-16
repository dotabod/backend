const response = function response(
  data: { error: string } | { message: string } | { status: string }
) {
  const body = JSON.stringify(data)
  return {
    body,
    headers: {
      'Content-Length': Buffer.byteLength(body),
      'Content-Type': 'application/json; charset=utf-8',
      Vary: 'Origin',
    },
  }
}

// Precompute the wire format once. Express still sets any CORS headers for
// browser requests, and GET routes keep their normal ETag handling.
const replies = {
  invalid: response({ error: 'Invalid token, skipping auth check' }),
  malformed: response({ message: 'Body Parser failed to parse request --> invalid JSON' }),
  missing: response({ error: 'Invalid request! No token provided.' }),
  offline: response({ error: 'Stream offline' }),
  ok: response({ status: 'ok' }),
  pending: response({ error: 'Still validating token, skipping requests until auth' }),
}

export interface GsiResponse {
  end: (body: string) => void
  writeHead: (code: number, headers: Record<string, string | number>) => void
}

export const replyGsi = function replyGsi(res: GsiResponse, reply: keyof typeof replies): void {
  const { body, headers } = replies[reply]
  res.writeHead(reply === 'malformed' ? 400 : 200, headers)
  res.end(body)
}
