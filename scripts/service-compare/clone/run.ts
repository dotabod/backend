// Replays packets into one version of all services, on its own copy of the production databases,
// and writes everything the services did to a file for diff.ts.
import { writeFileSync } from 'node:fs'
import { setTimeout as sleep } from 'node:timers/promises'
import { parseArgs } from 'node:util'

import type { Json } from '../json.js'
import type { Socket } from '../library-types.js'
import { connectSocket } from '../packages.js'
import { closeWorldsOnExit, until } from '../world.js'
import { DATA, readPackets } from './data.js'
import type { Packet, Period } from './data.js'
import { readEvents } from './events.js'
import type { Act } from './events.js'
import { saveRecording } from './record.js'
import { SERVICES, startStack } from './stack.js'
import type { Stack } from './stack.js'
import { readSteps } from './steps.js'
import { loadStreamers } from './streamers.js'
import type { Streamers } from './streamers.js'
import { answerAsValve } from './valve.js'

const SETTLE_MS = 20_000
const HEARTBEAT_MS = 60_000

const { positionals, values } = parseArgs({
  allowPositionals: true,
  options: {
    /** Steps besides the packets, from make.ts. */
    acts: { type: 'string' },
    /** Second since 1970 at which the replayed part of the recording begins. */
    from: { type: 'string' },
    /** Messages between the services, recorded with the packets. */
    internal: { type: 'string' },
    /** Starts dota this many milliseconds later, which moves its timers. */
    late: { default: '0', type: 'string' },
    minutes: { default: '5', type: 'string' },
    packets: { default: 'packets.jsonl.zst', type: 'string' },
    /** Second since 1970 at which to begin, so that several runs keep step. */
    start: { type: 'string' },
    /** Changes all services to another version during the replay, as `rust@60` for second 60. */
    switch: { type: 'string' },
  },
})
const [name, version] = positionals
const from = Number(values.from)
const period: Period = { from, until: from + Number(values.minutes) * 60 }
const begin = Number(values.start) * 1000
/** Milliseconds from the clock of the recording to that of the replay. */
const shift = begin - from * 1000
const say = (text: string): void => {
  console.log(`${new Date().toISOString().slice(11, 19)} ${name}: ${text}`)
}
const saveLog = (service: string, log: string): void => {
  writeFileSync(`${DATA}/out/${name}-${service}.log`, log)
}

const waitForDota = async ({ container }: Stack): Promise<void> => {
  const answers = async (): Promise<true | null> => {
    try {
      const reply = await fetch(`http://${container('dota')}:5120/`)
      return reply.ok ? true : null
    } catch {
      return null
    }
  }
  await until('dota', answers, { timeout: 90_000 })
}

const startServices = async (stack: Stack): Promise<void> => {
  const [dota, ...others] = SERVICES
  await Promise.all(
    others.map(async (service) => {
      await stack.startService(service)
    })
  )
  await sleep(Number(values.late))
  await stack.startService(dota)
  await waitForDota(stack)
  const isConnected = () => (stack.fakes.eventsub.connected() ? true : null)
  await until('EventSub', isConnected, { timeout: 60_000 })
}

/** Connects the overlays of all live streamers who send packets, as their browsers would. */
const connectOverlays = async ({ container, fakes }: Stack, streamers: Streamers) => {
  const playing = new Set<string>()
  for await (const [, token] of readPackets(values.packets, period)) {
    playing.add(token ?? '')
  }
  // The bot refuses some accounts, such as those with a revoked login.
  const refused = new Set<Socket>()
  const watched = [...streamers.values()].filter(
    ({ isLive, token }) => isLive && playing.has(token)
  )
  const sockets = watched.map(({ token }) => {
    const options = { auth: { token }, forceNew: true, transports: ['websocket'] }
    const socket = connectSocket(`http://${container('dota')}:5120`, options)
    socket.onAny((event: string, ...args: Json[]) => {
      fakes.recorder.addFor(token, 'overlay', event, args)
    })
    for (const event of ['connect_error', 'disconnect']) {
      socket.on(event, (reason: Error | string) => {
        fakes.recorder.addFor(token, 'overlay', event, String(reason))
        refused.add(socket)
      })
    }
    return socket
  })
  const areReady = () =>
    sockets.every((socket) => socket.connected || refused.has(socket)) ? true : null
  await until('the overlays', areReady, { timeout: 60_000 })
  say(`${sockets.length - refused.size} overlays connected, ${refused.size} refused`)
  return sockets
}

/** Stops each service and starts the other version in its place, as a release does. */
const changeVersion = async (stack: Stack, other: string): Promise<void> => {
  const startedAt = Date.now()
  await Promise.all(
    SERVICES.map(async (service) => {
      // The two versions of a service must never run together.
      saveLog(`${service}-before`, await stack.stopService(service))
      await stack.startService(service, other)
    })
  )
  await waitForDota(stack)
  say(`changed to ${other}, dota was away for ${Date.now() - startedAt} ms`)
}

/** Reads up to the first packet, and gives all of them back. */
const openPackets = async (): Promise<AsyncIterable<Packet>> => {
  const packets = readPackets(values.packets, period)
  const first = await packets.next()
  const all = async function* all(): AsyncGenerator<Packet> {
    if (first.done !== true) {
      yield first.value
      yield* packets
    }
  }
  return all()
}

/** Sends the packets at the pace of the recording, and counts the replies by streamer. */
const sendPackets = async ({ container }: Stack, packets: AsyncIterable<Packet>) => {
  const replies = new Map<string, Map<string, number>>()
  const latencies: number[] = []
  const underWay = new Set<Promise<void>>()
  let [sent, latest] = [0, 0]
  const post = async (token: string, body: string): Promise<void> => {
    const startedAt = performance.now()
    let answer = 'no reply'
    try {
      const headers = { 'Content-Type': 'application/json' }
      const url = `http://${container('dota')}:5120/`
      const reply = await fetch(url, { body, headers, method: 'POST' })
      answer = `${reply.status} ${await reply.text()}`
    } catch {
      // Counted as no reply.
    }
    // Replies to packets that are not used are held back on purpose.
    if (answer.startsWith('200') && !answer.includes('error')) {
      latencies.push(performance.now() - startedAt)
    }
    const counts = replies.get(token) ?? new Map<string, number>()
    replies.set(token, counts.set(answer, (counts.get(answer) ?? 0) + 1))
  }
  const track = async (posting: Promise<void>): Promise<void> => {
    underWay.add(posting)
    await posting
    underWay.delete(posting)
  }
  const waitUntil = async (at: number): Promise<void> => {
    const wait = at * 1000 + shift - Date.now()
    latest = Math.max(latest, -wait)
    if (wait > 2) {
      await sleep(wait)
    }
  }
  for await (const [at, token, body] of packets) {
    await waitUntil(at)
    // Several computers can use one token, so nothing waits for the reply before it.
    void track(post(token ?? '', body))
    sent += 1
    if (sent % 20_000 === 0) {
      say(`${sent} packets sent, at most ${Math.round(latest)} ms late`)
    }
  }
  await Promise.all(underWay)
  latencies.sort((left, right) => left - right)
  const share = (part: number): string =>
    (latencies[Math.floor(latencies.length * part)] ?? 0).toFixed(1)
  say(`${sent} packets sent, at most ${Math.round(latest)} ms late`)
  say(`replies took p50 ${share(0.5)}, p99 ${share(0.99)} and p99.9 ${share(0.999)} ms`)
  return replies
}

/** Does what belongs before the start, such as purchases, and returns the other steps. */
const prepare = async ({ sql }: Stack, acts: Act[]): Promise<Act[]> => {
  const early = acts.filter(({ at }) => at < from)
  const statements = early.flatMap((act) => (act.sql === undefined ? [] : [act.sql]))
  if (statements.length > 0) {
    await sql(statements.join(';\n'))
  }
  for (const act of early) {
    if (act.sql === undefined) {
      act.run()
    }
  }
  return acts.filter(({ at }) => at >= from)
}

const replay = async (stack: Stack): Promise<void> => {
  const { recorder } = stack.fakes
  const streamers = await loadStreamers(stack)
  const results = await answerAsValve(stack, values.internal, shift)
  const recorded =
    values.internal === undefined
      ? []
      : await readEvents(stack, streamers, values.internal, period, shift)
  const made =
    values.acts === undefined ? [] : await readSteps(stack, streamers, values.acts, results)
  const acts = await prepare(stack, [...recorded, ...made])
  say(`${streamers.size} accounts, ${acts.length} chat messages and other events`)
  await startServices(stack)
  const overlays = await connectOverlays(stack, streamers)
  // Finding the first packet takes seconds, which must be over before the start.
  const packets = await openPackets()
  if (Date.now() > begin) {
    throw new Error('The start has passed, so begin later')
  }
  await sleep(begin - Date.now())

  for (const token of ['', ...streamers.keys()]) {
    recorder.beginStep(token, 'replay')
  }
  for (const { at, run } of acts) {
    setTimeout(run, Math.max(1, at * 1000 + shift - Date.now()))
  }
  const heartbeat = setInterval(() => {
    for (const overlay of overlays) {
      overlay.emit('diagnostic-heartbeat')
    }
  }, HEARTBEAT_MS)
  if (values.switch !== undefined) {
    const [other, second] = values.switch.split('@')
    setTimeout(
      () => {
        void changeVersion(stack, other)
      },
      Number(second) * 1000
    )
  }
  const replies = await sendPackets(stack, packets)
  const lastAct = Math.max(from, ...acts.map(({ at }) => at)) * 1000 + shift
  await sleep(Math.max(0, lastAct - Date.now()) + SETTLE_MS)
  clearInterval(heartbeat)
  const count = await saveRecording(stack, streamers, replies, { begin, name })
  const failures = [...new Set(stack.fakes.failures)]
  say(`${count} outputs saved, ${failures.length} requests the fakes could not answer`)
  console.log(failures.slice(0, 5).join('\n'))
}

closeWorldsOnExit()
const stack = await startStack(name, version, { shift, volume: `dotabod-clone-${name}` })
try {
  await replay(stack)
} finally {
  await Promise.allSettled(
    SERVICES.map(async (service) => {
      saveLog(service, await stack.logs(service))
    })
  )
  await stack.close()
}
process.exit()
