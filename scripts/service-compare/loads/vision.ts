// Vision takes seconds for a clip, so it is measured clip by clip and then with a full queue.
// For each match of an eligible streamer dota sends one clip of each kind: the draft, the
// strategy screen and the running game.
import { readFileSync } from 'node:fs'
import { setTimeout as sleep } from 'node:timers/promises'

import { z } from 'zod'

import { containerState } from '../docker.js'
import type { Fakes } from '../fakes/index.js'
import { until } from '../world.js'
import type { World } from '../world.js'
import { measureCpu, median } from './load.js'
import type { Plan } from './load.js'

/** Clips of each kind that are measured one at a time, after one that is not. */
const SAMPLES = 5
/** Matches whose three clips are all queued at once. */
const MATCHES = 8
const IDLE_SECONDS = 60
/** Python remembers the names of its last eight frames, so drafts take turns. */
const DRAFTS = 10

const KINDS = [
  {
    file: (index: number) => `bench_draft${index % DRAFTS}`,
    kind: 'draft',
    route: '/detect_draft',
  },
  { file: () => 'bench_strategy', kind: 'strategy', route: '/detect' },
  { file: () => 'bench_ingame', kind: 'ingame', route: '/detect_in_game' },
] as const
type Kind = (typeof KINDS)[number]

/** Every clip has a name of its own, because Vision keeps the result of each. */
const slug = ({ kind }: Kind, index: number): string => `bench-${kind}-${index}`

const seed = (fakes: Fakes): void => {
  for (const kind of KINDS) {
    for (let index = 0; index <= SAMPLES + MATCHES; index += 1) {
      fakes.vision.addClip(slug(kind, index), { duration: 60, files: { 1080: kind.file(index) } })
    }
  }
}

const replySchema = z.object({
  draft_player_order: z.array(z.string().nullable()).optional(),
  heroes: z.array(z.json()).optional(),
  queued: z.boolean().optional(),
})

/** Asks for one clip, and fails unless Vision did what a real request wants. */
const ask = async (world: World, kind: Kind, index: number, queue: boolean): Promise<void> => {
  const clip = slug(kind, index)
  const query = `clip_id=${clip}&match_id=${KINDS.indexOf(kind) * 1000 + index}&queue=${queue}`
  const response = await fetch(`http://${world.address}${kind.route}?${query}`, {
    headers: { 'X-API-Key': 'vision-key' },
  })
  const reply = replySchema.parse(await response.json())
  const names = reply.draft_player_order?.filter(Boolean) ?? []
  const isRead = kind.kind === 'draft' ? names.length >= 8 : reply.heroes?.length === 10
  if (queue ? reply.queued !== true : !isRead) {
    throw new Error(`Vision did not read ${clip}: ${JSON.stringify(reply)}`)
  }
}

interface Memory {
  anonymous: number
  pss: number
}

/** MiB of every process in the container, with shared pages split between those who share. */
const readMemory = (pid: number): Memory => {
  const processes = readFileSync(`/proc/${pid}/root/sys/fs/cgroup/cgroup.procs`, 'utf-8')
  const total = { anonymous: 0, pss: 0 }
  for (const id of processes.split('\n').filter(Boolean)) {
    try {
      const text = readFileSync(`/proc/${id}/smaps_rollup`, 'utf-8')
      const read = (field: string): number =>
        Number(new RegExp(`^${field}:\\s+(?<kib>\\d+)`, 'mu').exec(text)?.groups?.kib ?? 0) / 1024
      total.anonymous += read('Pss_Anon')
      total.pss += read('Pss')
    } catch {
      // A child that has just ended.
    }
  }
  return total
}

/** The highest memory use while something runs. */
const measurePeak = async <T>(pid: number, act: () => Promise<T>) => {
  let peak = readMemory(pid)
  const sample = setInterval(() => {
    const now = readMemory(pid)
    peak = { anonymous: Math.max(peak.anonymous, now.anonymous), pss: Math.max(peak.pss, now.pss) }
  }, 25)
  try {
    const result = await act()
    return { peak, result }
  } finally {
    clearInterval(sample)
  }
}

const count = async (world: World, status: string): Promise<number> => {
  const query = `SELECT count(*)::int AS rows FROM processing_queue WHERE status = '${status}'`
  const [{ rows }] = (await world.postgres?.query(query)) ?? []
  return Number(rows)
}

/** Measures the clips of one kind, one at a time. */
const measureKind = async (
  world: World,
  pid: number,
  kind: Kind
): Promise<Record<string, number>> => {
  await ask(world, kind, 0, false)
  const cpu: number[] = []
  const peaks: number[] = []
  const seconds: number[] = []
  for (let index = 1; index <= SAMPLES; index += 1) {
    // oxlint-disable-next-line no-await-in-loop -- One clip at a time.
    const measured = await measurePeak(
      pid,
      async () =>
        await measureCpu(world, async () => {
          await ask(world, kind, index, false)
        })
    )
    cpu.push(measured.result.micros / 1e6)
    peaks.push(measured.peak.pss)
    seconds.push(measured.result.seconds)
  }
  return {
    [`${kind.kind}Cpu`]: median(cpu),
    [`${kind.kind}Peak`]: median(peaks),
    [`${kind.kind}Seconds`]: median(seconds),
  }
}

/** Queues all clips of several matches and lets the workers get through them. */
const measureQueue = async (world: World, pid: number): Promise<Record<string, number>> => {
  for (let index = SAMPLES + 1; index <= SAMPLES + MATCHES; index += 1) {
    for (const kind of KINDS) {
      // oxlint-disable-next-line no-await-in-loop -- The queue keeps the order of arrival.
      await ask(world, kind, index, true)
    }
  }
  // Idle workers sleep for up to a minute, which is not part of the work.
  await until(
    'a worker to start',
    async () => ((await count(world, 'pending')) < MATCHES * KINDS.length ? true : null),
    { every: 100, timeout: 90_000 }
  )
  const drain = async (): Promise<void> => {
    await until(
      'the queue to empty',
      async () => {
        const waiting = (await count(world, 'pending')) + (await count(world, 'processing'))
        return waiting === 0 ? true : null
      },
      { every: 500, timeout: 1_800_000 }
    )
  }
  const { peak, result } = await measurePeak(pid, async () => await measureCpu(world, drain))
  const failed = await count(world, 'failed')
  if (failed > 0) {
    throw new Error(`${failed} of the queued clips failed\n${await world.logs()}`)
  }
  const [{ seconds }] =
    (await world.postgres?.query(`SELECT extract(epoch FROM max(completed_at) - min(started_at))
      AS seconds FROM processing_queue`)) ?? []
  return {
    busyCpu: result.percent,
    busyPeak: peak.pss,
    clipsPerHour: ((MATCHES * KINDS.length) / Number(seconds)) * 3600,
  }
}

const measure = async (world: World, startMs: number): Promise<Record<string, number>> => {
  const { Pid } = await containerState(world.name)
  await sleep(10_000)
  const start = readMemory(Pid)
  const idle = await measureCpu(world, async () => {
    await sleep(IDLE_SECONDS * 1000)
  })
  const [draftClip, strategyClip, inGameClip] = KINDS
  const draft = await measureKind(world, Pid, draftClip)
  const strategy = await measureKind(world, Pid, strategyClip)
  const inGame = await measureKind(world, Pid, inGameClip)
  const queue = await measureQueue(world, Pid)
  await sleep(5000)
  const after = readMemory(Pid)
  return {
    ...draft,
    ...inGame,
    ...queue,
    ...strategy,
    afterAnonymous: after.anonymous,
    afterPss: after.pss,
    idleCpu: idle.percent,
    startAnonymous: start.anonymous,
    startMs,
    startPss: start.pss,
  }
}

export const visionPlan: Plan = {
  about:
    'Each clip is measured alone, then the three clips of ' +
    `${MATCHES} matches are queued at once. Memory is the PSS of all processes, tesseract too.`,
  limits: { cpus: 1, memoryMb: 2048 },
  measure,
  rows: [
    ['startMs', 'Start until it answers, ms', 0],
    ['idleCpu', 'Idle CPU, % of a core', 2],
    ['draftCpu', 'CPU for a draft clip, s', 2],
    ['strategyCpu', 'CPU for a strategy clip, s', 2],
    ['ingameCpu', 'CPU for an in-game clip, s', 2],
    ['draftSeconds', 'Time for a draft clip, s', 2],
    ['strategySeconds', 'Time for a strategy clip, s', 2],
    ['ingameSeconds', 'Time for an in-game clip, s', 2],
    ['clipsPerHour', 'Clips in an hour from a full queue', 0],
    ['busyCpu', 'CPU while the queue is full, % of a core', 0],
    ['startPss', 'Memory after start, MiB', 1],
    ['startAnonymous', 'Memory after start, anonymous MiB', 1],
    ['draftPeak', 'Peak memory for a draft clip, MiB', 0],
    ['strategyPeak', 'Peak memory for a strategy clip, MiB', 0],
    ['ingamePeak', 'Peak memory for an in-game clip, MiB', 0],
    ['busyPeak', 'Peak memory while the queue is full, MiB', 0],
    ['afterPss', 'Memory after the queue, MiB', 1],
    ['afterAnonymous', 'Memory after the queue, anonymous MiB', 1],
  ],
  seed,
  throughput: 'clipsPerHour',
}
