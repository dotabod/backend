import { createServer } from 'node:http'
import type { Server } from 'node:http'

// This process has only a liveness endpoint. Keep the original path, case
// insensitivity, optional trailing slash, query strings and HEAD behavior.
export const createHealthApp = function createHealthApp(isEventsConnected: () => boolean): Server {
  return createServer((request, response) => {
    if (!/^\/webhook\/?(?:\?|$)/iu.test(request.url ?? '')) {
      response.writeHead(404).end()
      return
    }
    if (request.method === 'OPTIONS') {
      response.setHeader('Allow', 'GET,HEAD')
      response.end('GET,HEAD')
      return
    }
    if (request.method !== 'GET' && request.method !== 'HEAD') {
      response.writeHead(404).end()
      return
    }
    const body = JSON.stringify({ eventsConnected: isEventsConnected(), status: 'ok' })
    response.setHeader('Content-Type', 'application/json; charset=utf-8')
    response.setHeader('Content-Length', Buffer.byteLength(body))
    response.end(body)
  })
}
