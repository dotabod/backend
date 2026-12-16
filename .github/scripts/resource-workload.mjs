// Copied into one service package per experiment on the hosted runner.
// Do not import service entry points. No live credentials or connections.
import assert from 'node:assert/strict'
import { once } from 'node:events'
import { createServer } from 'node:http'
import { mock } from 'node:test'

const service = process.argv[2]
const noop = () => {}
mock.module('@dotabod/shared-utils', {
  namedExports: {
    checkBotStatus: () => Promise.resolve(false),
    getTwitchHeaders: () => Promise.resolve({}),
    logger: { debug: noop, error: noop, info: noop, warn: noop },
    supabase: { from: () => ({ upsert: () => Promise.resolve({ error: null }) }) },
  },
})
globalThis.fetch = () => {
  throw new Error('Unexpected outbound request')
}

let start
let idle
function begin() {
  globalThis.gc()
  idle = process.memoryUsage().heapUsed
  start = process.cpuUsage()
}

function measure(count, output) {
  const cpu = process.cpuUsage(start)
  const rss = process.memoryUsage().rss
  globalThis.gc()
  const heap = process.memoryUsage().heapUsed
  return { cpu: (cpu.user + cpu.system) / count, heap, idle, output, rss }
}

function report(result) {
  process.stdout.write(JSON.stringify(result) + '\n', () => process.exit(0))
}

async function dota() {
  const { Server } = await import('socket.io')
  const { createGsiListener } = await import('./src/dota/gsi-ingress.ts')
  const { validateTokenRequest } = await import('./src/dota/validate-token.ts')
  const { gsiHandlers, invalidTokens } = await import('./src/dota/lib/consts.ts')
  const { events, processLivePacket } = await import('./src/dota/global-event-emitter.ts')
  for (let i = 0; i < 500; i += 1) {
    const token = String(i)
    if (i >= 400) {
      invalidTokens.hydrate(token)
    } else {
      gsiHandlers.set(token, { client: { stream_online: i < 145, token } })
    }
  }
  let result
  let calls = 0
  let changes = 0
  events.on('hero:alive', () => {
    changes += 1
  })
  events.on('newdata', () => {
    calls += 1
    assert.equal(changes, calls)
  })
  const packet = async (req, res, body) => {
    if (await validateTokenRequest({ body, headers: req.headers, socket: req.socket }, res)) {
      await processLivePacket(body, res)
    }
  }
  const server = createServer(
    createGsiListener((req, res) => {
      res.setHeader('Content-Length', 2)
      if (req.url === '/start') {
        calls = 0
        changes = 0
        begin()
      } else if (req.url === '/stop') {
        assert.equal(calls, 6000)
        result = measure(calls, changes)
        calls = 0
        changes = 0
      } else if (req.url === '/pending') {
        let pending = 0
        for (const { client } of gsiHandlers.values()) {
          if (client.pendingGsi) {
            pending += 1
          }
        }
        assert.equal(pending, 255)
        assert.equal(calls, 145)
        globalThis.gc()
        result.pending = process.memoryUsage().heapUsed - result.heap
      } else if (req.url === '/finish') {
        if (result.pending !== undefined) {
          globalThis.gc()
          result.drained = process.memoryUsage().heapUsed - result.heap
          assert.equal(gsiHandlers.get('145').client.pendingGsi.auth.token, '145')
        }
        res.end('ok', () => report(result))
        return
      } else {
        assert.fail('Unexpected fallback')
      }
      res.end('ok')
    }, packet)
  )
  new Server(server)
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  process.stdout.write(String(server.address().port) + '\n')
}

async function steam() {
  const { Long } = await import('mongodb')
  const { SourceTvPoll, uniqueSourceTvGames } = await import('./src/source-tv-games.ts')
  const poll = new SourceTvPoll()
  let page
  const client = {
    on: (_event, listener) => {
      page = listener
    },
    removeListener: noop,
    requestSourceTVGames: noop,
  }
  const run = async () => {
    const result = poll.fetch(client)
    for (let offset = 0; offset < 100; offset += 10) {
      const games = Array.from({ length: 10 }, (_, index) => ({
        average_mmr: 9000,
        game_mode: 22,
        lobby_id: new Long(offset + index, 42),
        lobby_type: 7,
        match_id: new Long((offset + index) % 90, 2),
        players: Array.from({ length: 10 }, (unused, i) => ({ account_id: i, hero_id: i + 1 })),
        server_steam_id: new Long(1234, 22222222),
        spectators: 10,
      }))
      page({ game_list: games, league_id: 0, start_game: offset })
    }
    const rows = await result
    return uniqueSourceTvGames ? uniqueSourceTvGames(rows) : rows
  }
  for (let i = 0; i < 100; i += 1) {
    await run()
  }
  begin()
  let rows
  for (let i = 0; i < 1000; i += 1) {
    rows = await run()
  }
  assert.equal(rows.length, 90)
  report(measure(1000, rows))
}

async function subscriptions() {
  const { eventSubMap } = await import('./src/chat-sub-ids.ts')
  const { fetchExistingSubscriptions } = await import('./src/fetch-existing-subscriptions.ts')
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
  let count
  globalThis.fetch = (url) => {
    const offset = Number(new URL(url).searchParams.get('after'))
    const data = Array.from({ length: Math.min(100, count - offset) }, (_, index) => {
      const i = offset + index
      return {
        condition: { broadcaster_user_id: String(i % 14099) },
        id: String(i).padStart(36, '0'),
        status: 'enabled',
        transport: { method: 'conduit' },
        type: types[Math.floor(i / 14099)],
      }
    })
    return Promise.resolve(
      Response.json(
        {
          data,
          pagination: offset + 100 < count ? { cursor: String(offset + 100) } : {},
        },
        { headers: { 'Ratelimit-Remaining': '799' } }
      )
    )
  }
  count = 1100
  await fetchExistingSubscriptions()
  eventSubMap.clear()
  count = 146419
  begin()
  await fetchExistingSubscriptions()
  assert.equal(eventSubMap.size, 14099)
  const result = measure(count, eventSubMap.size)
  // Verify every ID outside the timed section, including the last partial page.
  let stored = 0
  for (const [broadcaster, subscriptions] of eventSubMap) {
    for (const [type, value] of Object.entries(subscriptions)) {
      const index = types.indexOf(type) * 14099 + Number(broadcaster)
      assert.ok(index >= 0 && index < count)
      assert.equal(value.id ?? value, String(index).padStart(36, '0'))
      stored += 1
    }
  }
  assert.equal(stored, count)
  report(result)
}

async function chat() {
  const { io: connect } = await import('socket.io-client')
  const { setupSocketServer } = await import('./src/utils/socket-manager.ts')
  const { handleChatMessage } = await import('./src/handle-chat.ts')
  setupSocketServer(noop, 15005)
  const socket = connect('http://127.0.0.1:15005', { transports: ['websocket'] })
  const ready = Promise.withResolvers()
  socket.once('connect', ready.resolve)
  socket.once('connect_error', ready.reject)
  await ready.promise
  let seen = 0
  let done
  socket.on('msg', (_channel, _login, text, metadata) => {
    assert.equal(text, seen % 2 ? '!mmr' : 'ordinary message')
    assert.equal(metadata.userInfo.isMod, true)
    assert.equal(metadata.userInfo.isSubscriber, true)
    seen += 1
    if (seen % 100 === 0) {
      done()
    }
  })
  for (let batch = 0; batch < 111; batch += 1) {
    if (batch === 11) {
      begin()
    }
    const delivered = Promise.withResolvers()
    done = delivered.resolve
    for (let i = 0; i < 100; i += 1) {
      await handleChatMessage({
        payload: {
          subscription: {},
          event: {
            badges: [{ set_id: 'subscriber' }, { set_id: 'lead_moderator' }],
            broadcaster_user_id: '1',
            broadcaster_user_login: 'channel',
            chatter_user_id: '2',
            chatter_user_login: 'viewer',
            message: { text: i % 2 ? '@channel !mmr' : 'ordinary message' },
            message_id: String(i),
            source_message_id: null,
          },
        },
      })
    }
    await delivered.promise
  }
  assert.equal(seen, 11100)
  report(measure(10000, seen - 1100))
}

await { dota, steam, 'twitch-chat': chat, 'twitch-events': subscriptions }[service]()
