import assert from 'node:assert/strict'
import { once } from 'node:events'
import { createServer } from 'node:http'
import type { RequestListener } from 'node:http'

import { Server } from 'socket.io'

import {
  begin,
  collectHeap,
  isolate,
  measure,
  report,
} from '../../../../.github/scripts/resource-sample.js'
import { createGsiHandlerStub, createSocketClientStub } from './shared-mocks.js'

isolate(import.meta.resolve('@dotabod/shared-utils'))
const { handleStreamStatusTransition } = await import('../db/handle-stream-status-transition.js')
const { createGsiListener } = await import('../dota/gsi-ingress.js')
const { validateTokenRequest } = await import('../dota/validate-token.js')
const { gsiHandlers, invalidTokens } = await import('../dota/lib/consts.js')
const { events, processLivePacket } = await import('../dota/global-event-emitter.js')

for (let i = 0; i < 500; i += 1) {
  const token = String(i)
  if (i >= 400) {
    invalidTokens.hydrate(token)
  } else {
    gsiHandlers.set(
      token,
      createGsiHandlerStub(createSocketClientStub({ stream_online: i < 145, token }))
    )
  }
}

let result: ReturnType<typeof measure>
let calls = 0
let changes = 0
events.on('hero:alive', () => {
  changes += 1
})
events.on('newdata', () => {
  calls += 1
  assert.equal(changes, calls)
})

const io = new Server()
const control: RequestListener = (req, res) => {
  res.setHeader('Content-Length', 2)
  switch (req.url ?? '') {
    case '/start': {
      calls = 0
      changes = 0
      begin()
      break
    }
    case '/stop': {
      assert.equal(calls, 6000)
      result = measure(calls, changes)
      calls = 0
      changes = 0
      break
    }
    case '/pending': {
      let pending = 0
      for (const { client } of gsiHandlers.values()) {
        if (client.pendingGsi !== undefined) {
          pending += 1
        }
      }
      assert.equal(pending, 255)
      assert.equal(calls, 145)
      result.pending = collectHeap() - result.heap
      break
    }
    case '/finish': {
      if (result.pending !== undefined) {
        result.drained = collectHeap() - result.heap
        for (let i = 145; i < 400; i += 1) {
          const client = gsiHandlers.get(String(i))?.client
          assert.ok(client)
          client.stream_online = true
          handleStreamStatusTransition({
            client,
            io,
            logger: { error: () => assert.fail('Recovery failed') },
            oldStreamOnline: false,
          })
          assert.partialDeepStrictEqual(client.gsi, {
            auth: { token: String(i) },
            items: { slot14: { cooldown: 14 } },
            map: { clock_time: i },
          })
          assert.equal(client.pendingGsi, undefined)
        }
      }
      res.end('ok', () => {
        report(result)
      })
      return
    }
    default: {
      assert.fail('Unexpected fallback')
    }
  }
  res.end('ok')
}

const server = createServer(
  createGsiListener(control, (req, res, body) => {
    void validateTokenRequest({ body, headers: req.headers, socket: req.socket }, res).then(
      async (live) => {
        if (live) {
          await processLivePacket(body, res)
        }
      }
    )
  })
)
io.listen(server)
server.listen(0, '127.0.0.1')
await once(server, 'listening')
const address = server.address()
assert.ok(address instanceof Object)
assert.equal(io.engine.clientsCount, 0)
process.stdout.write(`${address.port}\n`)
