import { once } from 'node:events'
import { setTimeout as sleep } from 'node:timers/promises'

import type { Fakes } from '../fakes/index.js'
import type { Row } from '../json.js'
import { WebSocket } from '../packages.js'
import { seedBot, seedChannel } from '../scenarios/accounts.js'
import { seedSteam } from '../scenarios/steam.js'
import { BOT_ID, until } from '../world.js'
import { keepBusy, pace } from './load.js'
import type { Driver, Load, Work } from './load.js'

const CHANNELS = 4400
const AT_ONCE = 200
const SUBSCRIPTIONS = [
  'channel.chat.message',
  'stream.offline',
  'stream.online',
  'user.update',
  'channel.prediction.begin',
  'channel.prediction.progress',
  'channel.prediction.lock',
  'channel.prediction.end',
  'channel.poll.begin',
  'channel.poll.progress',
  'channel.poll.end',
]
const TEXTS = [
  'nice play',
  '!np',
  'Kappa Kappa Kappa',
  'what a game this is going to be a long one I think',
  '@streamer !mmr',
  'привет всем',
  'LUL',
  'who is the best carry in this patch?',
]

/** Connects a Socket.IO client that only looks for IDs in what it receives, to stay cheap. */
const connectRaw = async (
  address: string,
  onMessage: (text: string) => void
): Promise<InstanceType<typeof WebSocket>> => {
  const socket = new WebSocket(`ws://${address}/socket.io/?EIO=4&transport=websocket`)
  const { promise, resolve } = Promise.withResolvers<null>()
  socket.on('message', (data: Buffer) => {
    const text = data.toString()
    if (text === '2') {
      socket.send('3')
    } else if (text.startsWith('0')) {
      socket.send('40')
    } else if (text.startsWith('40')) {
      resolve(null)
    } else {
      onMessage(text)
    }
  })
  await once(socket, 'open')
  await promise
  return socket
}

/** Measures units that are finished when their number comes back. */
const track = () => {
  const started = new Map<number, { at: number; done: () => void }>()
  let latencies: number[] = []
  let next = 0

  const begin = async (send: (id: number) => void): Promise<void> => {
    next += 1
    const { promise, resolve } = Promise.withResolvers<null>()
    started.set(next, {
      at: performance.now(),
      done: () => {
        resolve(null)
      },
    })
    send(next)
    await promise
  }
  /** Fails if a unit is never finished, which would otherwise only show as a shorter list. */
  const take = async (): Promise<Work> => {
    await until('every unit to be finished', () => (started.size === 0 ? true : null))
    const work = { latencies, units: latencies.length }
    latencies = []
    return work
  }

  return {
    drive: (send: (id: number) => void, close: () => void): Driver => ({
      close,
      pace: async (rate, seconds) => {
        await pace(rate, seconds, () => {
          void begin(send)
        })
        return await take()
      },
      saturate: async (seconds) => {
        const working = keepBusy(AT_ONCE, seconds, async () => {
          await begin(send)
        })
        await Promise.race([working, sleep(seconds * 1000)])
        return await take()
      },
    }),
    finish: (id: number): void => {
      const unit = started.get(id)
      if (unit !== undefined) {
        started.delete(id)
        latencies.push(performance.now() - unit.at)
        unit.done()
      }
    },
  }
}

const seedChannels = (fakes: Fakes) => {
  seedBot(fakes)
  return Array.from({ length: CHANNELS }, (_, index) => seedChannel(fakes, `load ${index}`))
}

const connectChat: Load['connect'] = async ({ address, fakes }) => {
  const { drive, finish } = track()
  const send = (id: number): void => {
    const channel = 100_001 + (id % CHANNELS)
    const event: Row = {
      badges: id % 5 === 0 ? [{ id: '1', info: '', set_id: 'subscriber' }] : [],
      broadcaster_user_id: String(channel),
      broadcaster_user_login: `load_${id % CHANNELS}`,
      broadcaster_user_name: `Load_${id % CHANNELS}`,
      chatter_user_id: '555',
      chatter_user_login: 'viewer',
      chatter_user_name: 'Viewer',
      color: '#00FF7F',
      message: { fragments: [], text: TEXTS[id % TEXTS.length] },
      message_id: `unit-${id}-`,
      message_type: 'text',
      reply: null,
      source_message_id: null,
    }
    const condition = { broadcaster_user_id: String(channel), user_id: BOT_ID }
    fakes.eventsub.notify('channel.chat.message', condition, event)
  }
  const socket = await connectRaw(address, (text) => {
    finish(Number(/unit-(?<id>\d+)-/u.exec(text)?.groups?.id))
  })
  return drive(send, () => {
    socket.close()
  })
}

/** Chat of all live channels. The rate is an estimate, because production does not log it. */
export const chatLoad: Load = {
  connect: connectChat,
  rate: 50,
  seed: (fakes) => {
    seedChannels(fakes)
  },
  unit: 'chat message',
}

const connectEvents: Load['connect'] = async ({ address, fakes }) => {
  const { database, twitch } = fakes
  const ids = new Map<string, number>()
  const { drive, finish } = track()
  const send = (id: number): void => {
    // A channel whose last unit is still open would hide that unit.
    let index = id % CHANNELS
    while (ids.has(String(100_001 + index))) {
      index = (index + 1) % CHANNELS
    }
    ids.set(String(100_001 + index), id)
    const [row] = database.find('users', 'id', `user-load ${index}`)
    // Most changes of a user need no work. Every tenth is a new name, which is looked up.
    for (let count = 1; count < 10; count += 1) {
      database.update('users', row, { mmr: id * 10 + count })
    }
    database.update('users', row, { displayName: `Name ${id}` })
  }
  twitch.onCall = (route, channel) => {
    const id = ids.get(channel)
    if (route === 'GET users' && id !== undefined) {
      ids.delete(channel)
      finish(id)
    }
  }
  const socket = await connectRaw(address.replace('5011', '5015'), () => {
    // The chat service only listens here.
  })
  return drive(send, () => {
    socket.close()
  })
}

/** Database changes. The rate is an estimate. At startup it reads every subscription. */
export const eventsLoad: Load = {
  connect: connectEvents,
  rate: 2,
  seed: (fakes) => {
    for (const { id } of seedChannels(fakes)) {
      for (const type of SUBSCRIPTIONS) {
        fakes.twitch.subscriptions.push({
          condition: type === 'user.update' ? { user_id: id } : { broadcaster_user_id: id },
          cost: 0,
          created_at: '2026-12-01T00:00:00Z',
          id: `${type}-${id}`,
          status: 'enabled',
          transport: { conduit_id: 'conduit-000000000001', method: 'conduit' },
          type,
          version: '1',
        })
      }
    }
  },
  unit: 'renamed user with nine other changes',
}

const connectSteam: Load['connect'] = async ({ address }) => {
  const { drive, finish } = track()
  let isConnected = false
  const socket = await connectRaw(address, (text) => {
    isConnected ||= text.startsWith('430[null')
    finish(Number(/^43(?<id>\d+)/u.exec(text)?.groups?.id))
  })
  await until(
    'the Steam connection',
    () => {
      socket.send('420["getPlayerSummaries",[]]')
      return isConnected ? true : null
    },
    { every: 200 }
  )
  const send = (id: number): void => {
    // Socket.IO acknowledges with the number after the packet type.
    const player = 1000 + (id % 500)
    const call = id % 10 === 0 ? ['getPlayerSummaries', [player]] : ['getCard', player]
    socket.send(`42${id}${JSON.stringify(call)}`)
  }
  return drive(send, () => {
    socket.close()
  })
}

/** Calls by dota, next to the poll for live games every thirty seconds. The rate is an estimate. */
export const steamLoad: Load = {
  connect: connectSteam,
  rate: 5,
  seed: (fakes) => {
    seedSteam(fakes, 'load')
  },
  unit: 'socket call',
}
