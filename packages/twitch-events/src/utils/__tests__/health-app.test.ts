import { once } from 'node:events'

import { describe, expect, it } from 'vitest'
import { z } from 'zod'

import { createHealthApp } from '../health-app.ts'

const healthResponseSchema = z.object({
  eventsConnected: z.boolean(),
  status: z.literal('ok'),
})

describe(createHealthApp, () => {
  it('reports live socket state and only serves the health route', async () => {
    let connected = true
    const app = createHealthApp(() => connected)
    const server = app.listen(0, '127.0.0.1')
    await once(server, 'listening')

    try {
      const address = server.address()
      if (!(address instanceof Object) || !('port' in address)) {
        throw new Error('Expected the health server to listen on a TCP port')
      }

      const response = await fetch(`http://127.0.0.1:${address.port}/webhook`)
      const body = healthResponseSchema.parse(await response.json())

      expect({
        body,
        status: response.status,
        xPoweredBy: response.headers.get('x-powered-by'),
      }).toStrictEqual({
        body: { eventsConnected: true, status: 'ok' },
        status: 200,
        xPoweredBy: null,
      })
      connected = false
      const url = new URL(response.url)
      const offline = await fetch(new URL('/WEBHOOK/?probe=1', url))
      const head = await fetch(url, { method: 'HEAD' })
      const other = await fetch(new URL('/webhook/other', url))
      const post = await fetch(url, { method: 'POST' })
      const options = await fetch(url, { method: 'OPTIONS' })
      expect({
        allow: options.headers.get('allow'),
        body: healthResponseSchema.parse(await offline.json()),
        headBody: await head.text(),
        headLength: head.headers.get('content-length'),
        headStatus: head.status,
        other: other.status,
        post: post.status,
      }).toStrictEqual({
        allow: 'GET,HEAD',
        body: { eventsConnected: false, status: 'ok' },
        headBody: '',
        headLength: offline.headers.get('content-length'),
        headStatus: 200,
        other: 404,
        post: 404,
      })
    } finally {
      const closed = once(server, 'close')
      server.close()
      await closed
    }
  })
})
