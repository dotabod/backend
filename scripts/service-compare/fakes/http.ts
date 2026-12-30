import { createServer } from 'node:http'
import type { IncomingMessage, Server } from 'node:http'
import { text } from 'node:stream/consumers'
import { setTimeout as sleep } from 'node:timers/promises'

import type { Json } from '../json.js'

export interface Call {
  body: string
  headers: IncomingMessage['headers']
  method: string
  path: string
  query: URLSearchParams
}

export interface Reply {
  body?: Json
  /** A file, sent in place of a JSON body. */
  bytes?: Buffer
  /** Milliseconds to wait before answering. */
  delay?: number
  headers?: Record<string, string>
  status: number
  /** Sent as it is, in place of a JSON body. */
  text?: string
}

/** Serves JSON replies. A handler that returns null leaves the request unanswered. */
export const serveJson = (
  handle: (call: Call) => Promise<Reply | null> | Reply | null,
  onFailure: (failure: string) => void = console.error
): Server =>
  createServer((request, response) => {
    const answer = async (): Promise<void> => {
      try {
        const url = new URL(request.url ?? '/', 'http://localhost')
        const reply = await handle({
          body: await text(request),
          headers: request.headers,
          method: request.method ?? 'GET',
          path: url.pathname,
          query: url.searchParams,
        })
        if (reply === null) {
          return
        }
        await sleep(reply.delay ?? 0)
        const json = reply.body === undefined ? '' : JSON.stringify(reply.body)
        const body = reply.bytes ?? reply.text ?? json
        response.writeHead(reply.status, {
          'Content-Type': 'application/json; charset=utf-8',
          ...reply.headers,
        })
        response.end(request.method === 'HEAD' ? undefined : body)
      } catch (error) {
        onFailure(`A fake failed to answer ${request.method} ${request.url}: ${String(error)}`)
        response.writeHead(500).end()
      }
    }
    void answer()
  })
