import assert from 'node:assert/strict'

import { begin, isolate, measure, report } from '../../../../.github/scripts/resource-sample.js'

isolate(import.meta.resolve('@dotabod/shared-utils'))
// Master stores the ID with its status. The candidate keeps the ID itself.
const readId = (entry: string | { id: string }): string =>
  entry instanceof Object ? entry.id : entry

const { eventSubMap } = await import('../chat-sub-ids.js')
const { fetchExistingSubscriptions } = await import('../fetch-existing-subscriptions.js')
const types = [
  'stream.online',
  'stream.offline',
  'user.update',
  'channel.chat.message',
  'channel.poll.begin',
  'channel.poll.progress',
  'channel.poll.end',
  'channel.prediction.begin',
  'channel.prediction.progress',
  'channel.prediction.lock',
  'channel.prediction.end',
]
let count = 1100
globalThis.fetch = async (url) => {
  const offset = Number(new URL(url instanceof Request ? url.url : url).searchParams.get('after'))
  const data = Array.from({ length: Math.min(100, count - offset) }, (_, index) => {
    const i = offset + index
    return {
      condition: { broadcaster_user_id: String(i % 14_099) },
      id: String(i).padStart(36, '0'),
      status: 'enabled',
      transport: { method: 'conduit' },
      type: types[Math.floor(i / 14_099)],
    }
  })
  return await Promise.resolve(
    Response.json(
      {
        data,
        pagination: offset + 100 < count ? { cursor: String(offset + 100) } : {},
      },
      { headers: { 'Ratelimit-Remaining': '799' } }
    )
  )
}
await fetchExistingSubscriptions()
eventSubMap.clear()
count = 146_419
begin()
await fetchExistingSubscriptions()
assert.equal(eventSubMap.size, 14_099)
const result = measure(count, eventSubMap.size)
// Verify every ID outside the timed section, including the last partial page.
let stored = 0
for (const [broadcaster, subscriptions] of eventSubMap) {
  for (const [type, value] of Object.entries(subscriptions)) {
    const index = types.indexOf(type) * 14_099 + Number(broadcaster)
    assert.ok(index >= 0 && index < count)
    assert.equal(readId(value), String(index).padStart(36, '0'))
    stored += 1
  }
}
assert.equal(stored, count)
report(result)
