import { getHeapSpaceStatistics } from 'node:v8'

import { logger } from '@dotabod/shared-utils'

import type { SocketClient } from '../types'
import {
  draftStartByMatchId,
  gameInProgressClipByMatchId,
  gsiHandlers,
  lookingupToken,
  pendingCheckAuth,
  twitchIdToToken,
  twitchNameToToken,
} from './lib/consts'
import { isGsiFresh } from './lib/get-current-match-id'
import { gsiIngressHealth } from './lib/gsi-ingress-health.js'

export const RETENTION_TELEMETRY_INTERVAL_MS = 5 * 60 * 1000

type RetentionClient = Pick<
  SocketClient,
  'gsi' | 'gsiUpdatedAt' | 'pendingGsi' | 'pendingGsiUpdatedAt' | 'stream_online'
>

interface RetentionRegistrySizes {
  // Both are cleared in `finally` blocks, so a steady-state value above roughly the
  // in-flight request count means lookups are wedged rather than merely busy.
  lookingUpToken: number
  pendingCheckAuth: number
  twitchIdToToken: number
  twitchNameToToken: number
}

interface RetentionTelemetrySources {
  activeResources: readonly string[]
  heapSpaces: readonly {
    space_name: string
    space_size: number
    space_used_size: number
  }[]
  clients: Iterable<RetentionClient>
  draftStartMatches: number
  gameInProgressClipMatches: number
  gsiPosts: number
  memoryUsage: NodeJS.MemoryUsage
  now: number
  processCpuMicros: number
  registries: RetentionRegistrySizes
  seenEventKeys: number
  uptimeSeconds: number
}

export interface DotaRetentionTelemetry {
  activeResources: {
    tcpSockets: number
    timeouts: number
  }
  gsiHandlers: {
    freshHandlers: number
    handlersWithoutPackets: number
    livePackets: number
    offline: number
    online: number
    pendingPackets: number
    seenEventKeys: number
    staleHandlers: number
    total: number
  }
  gsiPosts: number
  matchMaps: {
    draftStart: number
    gameInProgressClip: number
  }
  memory: {
    arrayBuffersBytes: number
    externalBytes: number
    heapTotalBytes: number
    heapUsedBytes: number
    codeSpaceUsedBytes: number | null
    largeObjectSpaceUsedBytes: number | null
    newSpaceBytes: number | null
    newSpaceUsedBytes: number | null
    oldSpaceUsedBytes: number | null
    rssBytes: number
  }
  processCpuMicros: number
  registries: RetentionRegistrySizes
  uptimeSeconds: number
}

interface RetentionTelemetryRuntime {
  collect: () => DotaRetentionTelemetry
  log: (message: string, telemetry: DotaRetentionTelemetry) => void
}

const summarizeMemory = function summarizeMemory(
  memoryUsage: NodeJS.MemoryUsage,
  heapSpaces: RetentionTelemetrySources['heapSpaces']
): DotaRetentionTelemetry['memory'] {
  // V8 can change the order or availability of spaces. Keep missing values
  // distinct from an empty space and report used bytes separately from capacity.
  const spaces = new Map(heapSpaces.map((space) => [space.space_name, space]))
  return {
    arrayBuffersBytes: memoryUsage.arrayBuffers,
    codeSpaceUsedBytes: spaces.get('code_space')?.space_used_size ?? null,
    externalBytes: memoryUsage.external,
    heapTotalBytes: memoryUsage.heapTotal,
    heapUsedBytes: memoryUsage.heapUsed,
    largeObjectSpaceUsedBytes: spaces.get('large_object_space')?.space_used_size ?? null,
    newSpaceBytes: spaces.get('new_space')?.space_size ?? null,
    newSpaceUsedBytes: spaces.get('new_space')?.space_used_size ?? null,
    oldSpaceUsedBytes: spaces.get('old_space')?.space_used_size ?? null,
    rssBytes: memoryUsage.rss,
  }
}

export const buildDotaRetentionTelemetry = function buildDotaRetentionTelemetry({
  activeResources,
  clients,
  draftStartMatches,
  gameInProgressClipMatches,
  gsiPosts,
  heapSpaces,
  memoryUsage,
  now,
  processCpuMicros,
  registries,
  seenEventKeys,
  uptimeSeconds,
}: RetentionTelemetrySources): DotaRetentionTelemetry {
  let total = 0
  let online = 0
  let livePackets = 0
  let freshHandlers = 0
  let staleHandlers = 0
  let handlersWithoutPackets = 0
  let pendingPackets = 0

  for (const client of clients) {
    total += 1
    online += client.stream_online ? 1 : 0

    if (client.gsi !== undefined) {
      livePackets += 1
    }
    if (client.pendingGsi !== undefined) {
      pendingPackets += 1
    }

    const liveUpdatedAt = client.gsiUpdatedAt ?? 0
    const pendingUpdatedAt = client.pendingGsiUpdatedAt ?? 0
    let retainedPacket = client.gsi
    let retainedUpdatedAt = liveUpdatedAt

    if (
      client.pendingGsi !== undefined &&
      (retainedPacket === undefined || pendingUpdatedAt > retainedUpdatedAt)
    ) {
      retainedPacket = client.pendingGsi
      retainedUpdatedAt = pendingUpdatedAt
    }

    if (retainedPacket === undefined) {
      handlersWithoutPackets += 1
      continue
    }

    const fresh = isGsiFresh({ gsi: retainedPacket, gsiUpdatedAt: retainedUpdatedAt }, now)
    freshHandlers += fresh ? 1 : 0
    staleHandlers += fresh ? 0 : 1
  }

  return {
    activeResources: {
      tcpSockets: activeResources.filter((name) => name === 'TCPSocketWrap').length,
      timeouts: activeResources.filter((name) => name === 'Timeout').length,
    },
    gsiHandlers: {
      freshHandlers,
      handlersWithoutPackets,
      livePackets,
      offline: total - online,
      online,
      pendingPackets,
      seenEventKeys,
      staleHandlers,
      total,
    },
    gsiPosts,
    matchMaps: {
      draftStart: draftStartMatches,
      gameInProgressClip: gameInProgressClipMatches,
    },
    memory: summarizeMemory(memoryUsage, heapSpaces),
    processCpuMicros,
    registries,
    uptimeSeconds,
  }
}

const collectDotaRetentionTelemetry = function collectDotaRetentionTelemetry(
  now = Date.now()
): DotaRetentionTelemetry {
  // Compare deltas across samples to separate changes in load from CPU cost.
  const cpu = process.cpuUsage()
  const clients: RetentionClient[] = []
  let seenEventKeys = 0
  for (const handler of gsiHandlers.values()) {
    clients.push(handler.client)
    seenEventKeys += handler.seenEventKeys.size
  }
  return buildDotaRetentionTelemetry({
    activeResources: process.getActiveResourcesInfo(),
    clients,
    draftStartMatches: draftStartByMatchId.size,
    gameInProgressClipMatches: gameInProgressClipByMatchId.size,
    gsiPosts: gsiIngressHealth.totalPosts(),
    heapSpaces: getHeapSpaceStatistics(),
    memoryUsage: process.memoryUsage(),
    now,
    processCpuMicros: cpu.user + cpu.system,
    registries: {
      lookingUpToken: lookingupToken.size,
      pendingCheckAuth: pendingCheckAuth.size,
      twitchIdToToken: twitchIdToToken.size,
      twitchNameToToken: twitchNameToToken.size,
    },
    seenEventKeys,
    uptimeSeconds: process.uptime(),
  })
}

const defaultRuntime: RetentionTelemetryRuntime = {
  collect: collectDotaRetentionTelemetry,
  log: (message, telemetry) => {
    logger.info(message, telemetry)
  },
}

export const startDotaRetentionTelemetry = function startDotaRetentionTelemetry(
  runtime: RetentionTelemetryRuntime = defaultRuntime
): () => void {
  const timer = setInterval(() => {
    runtime.log('[DOTA] Retention telemetry', runtime.collect())
  }, RETENTION_TELEMETRY_INTERVAL_MS)
  timer.unref()

  return () => {
    clearInterval(timer)
  }
}
