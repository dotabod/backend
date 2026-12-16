import assert from 'node:assert/strict'

import { io as connect } from 'socket.io-client'

import { begin, isolate, measure, report } from '../../../../.github/scripts/resource-sample.js'

isolate(import.meta.resolve('@dotabod/shared-utils'))
const { setupSocketServer } = await import('../utils/socket-manager.js')
const { handleChatMessage } = await import('../handle-chat.js')
setupSocketServer((connection) => {
  assert.ok(connection.connected)
}, 15_005)
const socket = connect('http://127.0.0.1:15005', { transports: ['websocket'] })
const ready = Promise.withResolvers<boolean>()
socket.once('connect', () => {
  ready.resolve(true)
})
socket.once('connect_error', ready.reject)
await ready.promise
let seen = 0
let delivered = Promise.withResolvers<number>()
interface Metadata {
  userInfo: { isMod: boolean; isSubscriber: boolean }
}
socket.on('msg', (_channel: string, _login: string, text: string, metadata: Metadata) => {
  assert.equal(text, seen % 2 === 1 ? '!mmr' : 'ordinary message')
  assert.equal(metadata.userInfo.isMod, true)
  assert.equal(metadata.userInfo.isSubscriber, true)
  seen += 1
  if (seen % 100 === 0) {
    delivered.resolve(seen)
  }
})

const send = async function send(index: number): Promise<void> {
  await handleChatMessage({
    payload: {
      event: {
        badges: [{ set_id: 'subscriber' }, { set_id: 'lead_moderator' }],
        broadcaster_user_id: '1',
        broadcaster_user_login: 'channel',
        chatter_user_id: '2',
        chatter_user_login: 'viewer',
        message: { text: index % 2 === 1 ? '@channel !mmr' : 'ordinary message' },
        message_id: String(index),
        source_message_id: null,
      },
      subscription: {},
    },
  })
}

const sendBatch = async function sendBatch(batch: number): Promise<void> {
  if (batch === 11) {
    begin()
  }
  delivered = Promise.withResolvers<number>()
  await Promise.all(
    Array.from({ length: 100 }, async (_, i) => {
      await send(i)
    })
  )
  await delivered.promise
  if (batch < 110) {
    await sendBatch(batch + 1)
  }
}

await sendBatch(0)
assert.equal(seen, 11_100)
report(measure(10_000, seen - 1100))
