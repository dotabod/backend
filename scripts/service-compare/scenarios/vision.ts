// Vision keeps one queue for everyone and its idle workers sleep for up to a minute, so most
// scenarios have a service of their own, compare no times, and wait until the queue is empty.
import { setTimeout as sleep } from 'node:timers/promises'

import { z } from 'zod'

import type { Fakes } from '../fakes/index.js'
import type { Clip } from '../fakes/vision.js'
import { asText } from '../json.js'
import type { Json, Row } from '../json.js'
import type { Postgres } from '../postgres.js'
import type { Scenario, Snapshot, Stage } from '../stage.js'
import { until } from '../world.js'
import type { World } from '../world.js'
import { inTurn } from './dota-stage.js'
import type { Suite } from './index.js'

const PORT = 5000
const KEY = 'vision-key'
const DETECT = '/detect'
const DRAFT = '/detect_draft'
const IN_GAME = '/detect_in_game'
const STREAM = '/detect-stream'
const DEBUG_QUEUE = '/queue/debug'
const HEALTH = '/health'
const CANARY = '/health/twitch_gql'
const HEADERS = [
  'allow',
  'cache-control',
  'content-security-policy',
  'content-type',
  'pragma',
  'x-content-type-options',
]
const TIMINGS = new Set([
  'completed_at',
  'created_at',
  'estimated_completion_time',
  'processing_time',
  'started_at',
  'total_execution_time',
])
/** Names of temporary files. */
const PATHS = new Set(['best_frame_path', 'frame_path'])
/** What `/metrics` reports about the process itself. */
const PROCESS = new Set(['cpu_percent', 'memory_mb', 'num_threads'])

const database = ({ postgres }: World): Postgres => {
  if (postgres === null) {
    throw new Error('Vision runs without a database')
  }
  return postgres
}

interface Shown {
  /** Whether waits for the queue are compared. They follow from how long clips took. */
  estimates?: boolean
  host: string
}

/** Leaves out what differs between two runs of the same version. */
const normalize = (value: Json, shown: Shown): Json => {
  if (Array.isArray(value)) {
    return value.map((item) => normalize(item, shown))
  }
  if (value instanceof Object) {
    return Object.fromEntries(
      Object.entries(value).map(([key, item]): [string, Json] => {
        if (item !== null && TIMINGS.has(key)) {
          return [key, '<time>']
        }
        if (item !== null && PATHS.has(key)) {
          return [key, '<path>']
        }
        if (item !== null && key === 'trace') {
          return [key, '<trace>']
        }
        if (key === 'estimated_wait_seconds' && shown.estimates !== true) {
          return [key, '<estimate>']
        }
        if (PROCESS.has(key) && z.number().safeParse(item).success) {
          return [key, '<number>']
        }
        return [key, normalize(item, shown)]
      })
    )
  }
  const text = z.string().safeParse(value)
  return text.success ? text.data.replaceAll(shown.host, '<service>') : value
}

/** The size of a JPEG, from its frame header. */
const describeImage = (bytes: Buffer): Json => {
  let at = 2
  while (at + 9 < bytes.length && bytes[at] === 0xff) {
    const marker = bytes[at + 1]
    if (marker >= 0xc0 && marker <= 0xc3) {
      const height = bytes.readUInt16BE(at + 5)
      const width = bytes.readUInt16BE(at + 7)
      return { height, kilobytes: Math.round(bytes.length / 1024), width }
    }
    at += 2 + bytes.readUInt16BE(at + 2)
  }
  return { start: bytes.subarray(0, 4).toString('hex') }
}

const parseBody = (bytes: Buffer, type: string): Json => {
  if (type.startsWith('image/')) {
    return describeImage(bytes)
  }
  const text = bytes.toString()
  return type.startsWith('application/json') && text !== ''
    ? z.json().parse(JSON.parse(text))
    : text
}

interface Ask {
  estimates?: boolean
  key?: string | null
  method?: string
}

/** Sends a request, records the reply and returns its body. */
const ask = async (
  stage: Stage,
  path: string,
  { estimates, key = KEY, method = 'GET' }: Ask = {}
): Promise<Row> => {
  const host = stage.world.address
  const name = `${method} ${path.split('?')[0].replaceAll(/[\da-f-]{36}/gu, '<id>')}`
  const headers: Record<string, string> = key === null ? {} : { 'X-API-Key': key }
  const response = await fetch(`http://${host}${path}`, { headers, method })
  const bytes = Buffer.from(await response.arrayBuffer())
  const body = parseBody(bytes, response.headers.get('content-type') ?? '')
  stage.record('http', name, {
    body: normalize(body, { estimates, host }),
    headers: Object.fromEntries(
      HEADERS.map((header) => {
        const value = response.headers.get(header)
        // Flask lists the methods in an order that changes with every start.
        const methods = header === 'allow' ? value?.split(', ').toSorted().join(', ') : value
        return [header, methods ?? null]
      })
    ),
    status: response.status,
  })
  return z.record(z.string(), z.json()).safeParse(body).data ?? {}
}

const QUEUE = `SELECT request_id, request_type, status, clip_id, clip_url, stream_username,
  num_frames, debug, force, include_image, match_id, only_draft, position, retry_count,
  failure_reason, result_id, started_at IS NOT NULL AS started,
  completed_at IS NOT NULL AS completed,
  CASE WHEN not_before IS NULL THEN NULL
    WHEN not_before > LOCALTIMESTAMP + interval '5 seconds' THEN 'later' ELSE 'due'
  END AS not_before
  FROM processing_queue ORDER BY id`
const RESULTS = `SELECT clip_id, clip_url, match_id, results,
  processing_time_seconds IS NOT NULL AS timed FROM clip_results ORDER BY clip_id`

const snapshot: Snapshot = async (world) => {
  const db = database(world)
  const [queue, results] = await Promise.all([db.query(QUEUE), db.query(RESULTS)])
  const shown = { host: world.address }
  return { queue: normalize(queue, shown), results: normalize(results, shown) }
}

const BUSY = `SELECT count(*)::int AS rows FROM processing_queue WHERE status = 'processing'
  OR (status = 'pending' AND (not_before IS NULL OR not_before <= LOCALTIMESTAMP))`
const PROCESSING = `SELECT count(*)::int AS rows FROM processing_queue WHERE status = 'processing'`

const count = async (world: World, query: string): Promise<number> => {
  const [{ rows }] = await database(world).query(query)
  return Number(rows)
}

/** Waits until the workers have nothing left to do now. */
const drain = async (stage: Stage, seconds = 120): Promise<void> => {
  const settings = { every: 250, timeout: seconds * 1000 }
  await until(
    'the queue to empty',
    async () => ((await count(stage.world, BUSY)) === 0 ? true : null),
    settings
  )
}

const waitForWorker = async (stage: Stage): Promise<void> => {
  await until(
    'a worker to start',
    async () => ((await count(stage.world, PROCESSING)) > 0 ? true : null),
    { every: 250, timeout: 90_000 }
  )
}

const matchPath = (match: number | string): string => `/match/${match}`

/** A match that is asked about together with a clip that answers it. */
const withClip = (match: number, slug: string): string => {
  const address = encodeURIComponent(`https://clips.twitch.tv/${slug}`)
  return `${matchPath(match)}?clip_url=${address}`
}

/** Asks one after the other, because the order is part of what is compared. */
const askEach = async (stage: Stage, asked: [string, Ask][]): Promise<void> => {
  await inTurn(
    asked.map(
      ([path, options]) =>
        async () =>
          await ask(stage, path, options)
    )
  )
}

const askAll = async (stage: Stage, paths: string[]): Promise<void> => {
  await askEach(
    stage,
    paths.map((path) => [path, {}])
  )
}

/** A step without compared times, because versions work at different speeds. */
const step = async (stage: Stage, name: string, act: () => Promise<void>): Promise<void> => {
  await stage.step(name, act, { isTimed: false })
}

const recordSchema = async (stage: Stage): Promise<void> => {
  const db = database(stage.world)
  const columns = await db.query(`SELECT table_name, column_name, data_type, is_nullable,
    column_default FROM information_schema.columns WHERE table_schema = 'public'
    ORDER BY table_name, column_name`)
  const indexes = await db.query(`SELECT indexdef FROM pg_indexes WHERE schemaname = 'public'
    ORDER BY indexname`)
  const migrations = await db.query('SELECT name FROM migrations ORDER BY id')
  stage.record('database', 'schema', { columns, indexes, migrations })
}

/** Records how long the service waited between its lookups of a clip, in seconds. */
const recordWaits = (stage: Stage, slug: string): void => {
  const lookups = stage.fakes.recorder.entries.filter(
    ({ channel, data }) =>
      channel === 'gql' && z.object({ slug: z.string() }).safeParse(data).data?.slug === slug
  )
  const waits = lookups.slice(1).map(({ at }, index) => ({
    waitSeconds: Math.round((at - lookups[index].at) / 1000),
  }))
  stage.record('waits', 'between lookups', waits)
}

/** Makes Twitch know these clips, and gives this scenario what Vision does with them. */
const clips =
  (known: Record<string, Clip | string>, channels: Record<string, string> = {}) =>
  (fakes: Fakes, owner: string): void => {
    for (const [slug, clip] of Object.entries(known)) {
      fakes.vision.addClip(slug, clip)
    }
    for (const [channel, stream] of Object.entries(channels)) {
      fakes.vision.channels.set(channel, stream)
    }
    fakes.recorder.own(owner, [...Object.keys(known), ...Object.keys(channels)])
  }

const own = (
  name: string,
  run: (stage: Stage) => Promise<void>,
  more: Partial<Scenario> = {}
): Scenario => ({ alone: true, name, run, ...more })

const detect = (route: string, clip: string, match: number, more = ''): string =>
  `${route}?clip_id=${clip}&match_id=${match}${more}`

const SYNC = '&queue=false'

/** Inserts queue rows. Ages are in minutes. */
const queueRow = (
  requestId: string,
  { age = 0, clip = requestId, match = '1', reason = '', retries = 0, started = '', status = '' }
): string => {
  const failure = reason === '' ? 'NULL' : `'${reason}'`
  return `INSERT INTO processing_queue (request_id, clip_id, clip_url, request_type, status, created_at,
    started_at, completed_at, position, match_id, only_draft, retry_count, failure_reason)
  VALUES ('${requestId}', '${clip}', 'https://clips.twitch.tv/${clip}', 'clip', '${status}',
    LOCALTIMESTAMP - interval '${age} minutes', ${started === '' ? 'NULL' : started},
    ${status === 'failed' ? 'LOCALTIMESTAMP' : 'NULL'}, 1, '${match}', FALSE, ${retries},
    ${failure});`
}

const resultRow = (clip: string, match: string, results: Json, seconds = 2): string =>
  `INSERT INTO clip_results (clip_id, clip_url, results, processing_time_seconds, match_id)
  VALUES ('${clip}', 'https://clips.twitch.tv/${clip}', '${JSON.stringify(results)}', ${seconds},
    '${match}');`

const storedHero = (
  team: string,
  position: number,
  heroId: number,
  score: number,
  more: Row = {}
): Row => ({
  hero_id: heroId,
  hero_localized_name: `Hero ${heroId}`,
  match_score: score,
  position,
  team,
  ...more,
})

/** Three results for one match, which differ in what each of them knows. */
const STORED_MERGE = [
  resultRow('merge-strategy', '77', {
    detection_source: 'strategy',
    heroes: [
      storedHero('Radiant', 0, 1, 0.9, { player_name: 'First', rank: 10 }),
      storedHero('Radiant', 1, 2, 0.8, { player_name: 'Second' }),
      storedHero('Dire', 0, 3, 0.7, { low_confidence: true, rank: 5 }),
    ],
    is_draft: false,
    saved_image_path: '__HOST_URL__/images/merge-strategy.jpg',
  }),
  resultRow('merge-ingame', '77', {
    detection_source: 'in_game',
    heroes: [
      storedHero('Radiant', 1, 4, 0.8),
      storedHero('Dire', 0, 5, 0.95),
      storedHero('Dire', 4, 6, 0.4),
    ],
    is_draft: false,
  }),
  resultRow('merge-draft', '77', {
    captains: { Dire: 'Second', Radiant: 'First' },
    draft_lane_names: ['Third'],
    draft_player_order: ['First', 'Second', 'Third'],
    is_draft: true,
  }),
  resultRow('only-draft', '78', { draft_player_order: ['Alone'], is_draft: true }),
].join('\n')

const startup: Scenario[] = [
  own('startup with an empty database', async (stage) => {
    await step(stage, 'start', async () => {
      await recordSchema(stage)
      await ask(stage, HEALTH, { key: null })
      await ask(stage, DEBUG_QUEUE)
    })
  }),
  own(
    'startup with an older database',
    async (stage) => {
      await step(stage, 'start', async () => {
        await recordSchema(stage)
        await ask(stage, matchPath(77))
        await ask(stage, detect(DETECT, 'merge-strategy', 77))
        await ask(stage, '/queue/status/old-request')
      })
    },
    {
      // The tables of a release before retries, drafts and matches.
      prepare: async (world) => {
        await database(world).execute(`
          CREATE TABLE migrations (id SERIAL PRIMARY KEY, name VARCHAR(255) NOT NULL,
            applied_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP);
          INSERT INTO migrations (name) VALUES ('001_initial_schema.sql');
          CREATE TABLE clip_results (id SERIAL PRIMARY KEY, clip_id TEXT UNIQUE NOT NULL,
            clip_url TEXT NOT NULL, results JSONB NOT NULL,
            processed_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
            processing_time_seconds FLOAT);
          CREATE TABLE processing_queue (id SERIAL PRIMARY KEY, request_id TEXT UNIQUE NOT NULL,
            clip_id TEXT, clip_url TEXT, stream_username TEXT, num_frames INTEGER DEFAULT 3,
            debug BOOLEAN DEFAULT FALSE, force BOOLEAN DEFAULT FALSE,
            include_image BOOLEAN DEFAULT TRUE, request_type TEXT NOT NULL, status TEXT NOT NULL,
            created_at TIMESTAMP NOT NULL, started_at TIMESTAMP, completed_at TIMESTAMP,
            position INTEGER, estimated_completion_time TIMESTAMP,
            estimated_wait_seconds INTEGER, result_id TEXT);
          INSERT INTO clip_results (clip_id, clip_url, results) VALUES ('merge-strategy',
            'https://clips.twitch.tv/merge-strategy', '{"players": [], "heroes": []}');
          INSERT INTO processing_queue (request_id, clip_id, request_type, status, created_at,
            completed_at, result_id) VALUES ('old-request', 'merge-strategy', 'clip', 'completed',
            LOCALTIMESTAMP, LOCALTIMESTAMP, 'merge-strategy');`)
      },
    }
  ),
  own(
    'restart with downloaded portraits',
    async (stage) => {
      await step(stage, 'clip', async () => {
        await ask(stage, detect(DETECT, 'kept', 1, SYNC))
      })
      await step(stage, 'restart', async () => {
        await stage.world.restart(async () => {
          const response = await fetch(`http://${stage.world.address}/health`)
          return response.ok
        })
        await ask(stage, detect(DETECT, 'kept', 1))
        await ask(stage, matchPath(1))
        await ask(stage, '/images/kept.jpg')
        await ask(stage, detect(DETECT, 'after', 2, SYNC))
      })
    },
    { seed: clips({ after: 'strategy', kept: 'strategy' }) }
  ),
  ...(['valve', 'odota'] as const).map((source) =>
    own(
      `heroes without the ${source} list`,
      async (stage) => {
        await step(stage, 'clip', async () => {
          await ask(stage, detect(DETECT, 'listed', 1, SYNC))
        })
      },
      {
        seed: (fakes, owner) => {
          fakes.vision.brokenSources.add(source)
          if (source === 'odota') {
            fakes.vision.brokenSources.add('valve')
          }
          clips({ listed: 'strategy' })(fakes, owner)
        },
      }
    )
  ),
]

const ROUTES = [
  `${DETECT}?clip_id=a&match_id=1`,
  `${DRAFT}?clip_id=a&match_id=1`,
  `${IN_GAME}?clip_id=a&match_id=1`,
  `${STREAM}?username=a`,
  '/queue/status/a',
  DEBUG_QUEUE,
  matchPath(1),
  '/images/a.jpg',
  '/metrics',
]

const BAD_MATCHES = ['', 'abc', '1.5', '-4', '%2012%20', '%2B12', '1_000', '0x10', '00012']

const BAD_PARAMETERS = [
  ...[DETECT, DRAFT, IN_GAME].flatMap((route) => [
    route,
    `${route}?match_id=5`,
    `${route}?clip_id=a`,
    `${route}?clip_id=a&match_id=x&debug=1`,
  ]),
  ...BAD_MATCHES.map((match) => `${DETECT}?match_id=${match}`),
  ...['abc', '1.5', '-4', '123456789012345678901234567890'].map(matchPath),
  ...['nonsense', 'https%3A%2F%2F', 'clips.twitch.tv%2Fa'].map(
    (url) => `${DETECT}?match_id=5&url=${url}`
  ),
  STREAM,
  `${STREAM}?username=`,
  ...['0', '11', '-1', 'x', '2.5'].map((frames) => `${STREAM}?username=a&frames=${frames}`),
]

const OTHER_PATHS = ['/', '/nothing', '/match', '/match/', '/images/', '/health/', '/detect/']

const IMAGE_NAMES = ['a.txt', 'a', '..jpg', '..%2Fa.jpg', 'a%5Cb.jpg', 'none.JPG', 'a.jpeg']

const WRONG_KEYS = ROUTES.flatMap((route) =>
  [null, 'wrong', ''].map((key): [string, Ask] => [route, { key }])
)

const OTHER_METHODS = ['POST', 'PUT', 'DELETE', 'OPTIONS', 'HEAD'].flatMap((method) =>
  [`${DETECT}?clip_id=a&match_id=1`, HEALTH].map((path): [string, Ask] => [path, { method }])
)

const requests: Scenario[] = [
  {
    isStateless: true,
    name: 'API keys',
    run: async (stage) => {
      await step(stage, 'keys', async () => {
        await askEach(stage, WRONG_KEYS)
        await ask(stage, HEALTH, { key: null })
        await ask(stage, CANARY, { key: null })
        await ask(stage, '/metrics')
      })
    },
  },
  {
    isStateless: true,
    name: 'bad input',
    run: async (stage) => {
      await step(stage, 'parameters', async () => {
        await askAll(stage, BAD_PARAMETERS)
      })
      await step(stage, 'routes and methods', async () => {
        await askEach(stage, OTHER_METHODS)
        await askAll(stage, OTHER_PATHS)
      })
      await step(stage, 'images', async () => {
        await askAll(
          stage,
          IMAGE_NAMES.map((name) => `/images/${name}`)
        )
      })
    },
  },
  {
    isStateless: true,
    name: 'empty queue',
    run: async (stage) => {
      await step(stage, 'questions', async () => {
        await ask(stage, '/queue/status/none')
        await ask(stage, '/queue/debug?restart=true&reset_stuck=1')
        await ask(stage, '/queue/debug?restart=no&reset_stuck=perhaps')
        await ask(stage, matchPath(404_404))
      })
    },
  },
  own(
    'canary clip that works',
    async (stage) => {
      await step(stage, 'canary', async () => {
        await ask(stage, CANARY, { key: null })
      })
    },
    { env: { VISION_CANARY_CLIP_SLUG: 'canary' }, seed: clips({ canary: 'strategy' }) }
  ),
  own(
    'canary clip that Twitch does not know',
    async (stage) => {
      await step(stage, 'canary', async () => {
        await ask(stage, CANARY, { key: null })
        recordWaits(stage, 'missing')
      })
    },
    {
      env: { VISION_CANARY_CLIP_SLUG: 'missing' },
      seed: clips({ missing: { files: {}, unknown: 9 } }),
    }
  ),
]

/** Asks for a clip to be processed at once, and then for its match. */
const readNow = async (stage: Stage, route: string, slug: string, match: number): Promise<void> => {
  await step(stage, slug, async () => {
    await ask(stage, detect(route, slug, match, SYNC))
    await ask(stage, matchPath(match))
  })
}

/** Processes each of these clips at once, for a match of its own. */
const atOnce = (name: string, route: string, known: Record<string, Clip | string>): Scenario =>
  own(
    name,
    async (stage) => {
      await inTurn(
        Object.keys(known).map((slug, index) => async () => {
          await readNow(stage, route, slug, 100 + index)
        })
      )
    },
    { seed: clips(known) }
  )

const recognition: Scenario[] = [
  atOnce('strategy clips', DETECT, {
    'blank-slots': 'blank',
    duplicates: 'duplicate',
    hd: 'strategy',
    'hd-720': { files: { 720: 'strategy720' } },
    'late-panel': 'late',
    'not-dota': 'other',
    'pick-screen': 'allpick',
    'rescanned-slots': 'covered',
    russian: 'russian',
    'too-few-heroes': 'weak',
  }),
  atOnce('draft clips', DRAFT, {
    cards: 'draft',
    'cards-russian': 'draft_ru',
    'dark-as-draft': 'dark',
    'other-as-draft': 'other',
    'strategy-as-draft': 'strategy',
    'top-bar': 'allpick',
  }),
  atOnce('in-game clips', IN_GAME, {
    bar: 'ingame',
    'bar-720': { files: { 720: 'ingame720' } },
    'bar-covered': 'ingame_covered',
    'no-bar': 'other',
  }),
  own(
    'debug replies',
    async (stage) => {
      await step(stage, 'debug', async () => {
        await ask(stage, detect(DETECT, 'traced', 1, `${SYNC}&debug=1`))
        await ask(stage, detect(DETECT, 'unknown', 2, `${SYNC}&debug=1&force=yes`))
      })
    },
    {
      // Twitch does not know the other clip, which is looked up for two minutes.
      seed: clips({ traced: 'strategy' }),
      slow: true,
    }
  ),
]

const caching: Scenario[] = [
  own(
    'cached and forced results',
    async (stage) => {
      await step(stage, 'first', async () => {
        await ask(stage, detect(DETECT, 'seen', 1, SYNC))
        await ask(stage, '/images/seen.jpg')
      })
      await step(stage, 'same match', async () => {
        await ask(stage, detect(DETECT, 'seen', 1))
        await ask(stage, detect(DETECT, 'another', 1))
      })
      await step(stage, 'same clip for another match', async () => {
        await ask(stage, detect(DETECT, 'seen', 2))
        await ask(stage, detect(IN_GAME, 'seen', 3))
      })
      await step(stage, 'forced', async () => {
        await ask(stage, detect(DETECT, 'seen', 1, `${SYNC}&force=true&include_image=0`))
      })
      await step(stage, 'draft of a cached clip', async () => {
        await ask(stage, detect(DRAFT, 'seen', 4, SYNC))
        await ask(stage, detect(DRAFT, 'named', 5, SYNC))
        await ask(stage, detect(DRAFT, 'named', 5))
        await ask(stage, detect(DRAFT, 'another', 5))
        await ask(stage, detect(DETECT, 'named', 6))
      })
      await step(stage, 'the same clip after its draft', async () => {
        await ask(stage, detect(DETECT, 'named', 5, `${SYNC}&force=1`))
      })
    },
    { seed: clips({ another: 'strategy', named: 'draft', seen: 'strategy' }) }
  ),
  own(
    'clips by their address',
    async (stage) => {
      await step(stage, 'addresses', async () => {
        const addresses = [
          'https://clips.twitch.tv/Plain-Slug_1',
          'https://www.twitch.tv/streamer/clip/Plain-Slug_1',
          'https://clips.twitch.tv/embed?clip=Plain-Slug_1',
          'https://example.com/video/Plain-Slug_1',
        ]
        await askAll(
          stage,
          addresses.map((url) => `${DETECT}?match_id=9&url=${encodeURIComponent(url)}${SYNC}`)
        )
      })
    },
    { seed: clips({ 'Plain-Slug_1': 'strategy' }) }
  ),
  own('merged results', async (stage) => {
    await step(stage, 'merge', async () => {
      await database(stage.world).execute(STORED_MERGE)
      await ask(stage, matchPath(77))
      await ask(stage, matchPath(78))
      await ask(stage, matchPath('078'))
      await ask(stage, detect(DETECT, 'x', 77))
      await ask(stage, detect(DRAFT, 'x', 77))
      await ask(stage, detect(DRAFT, 'x', 78))
      await ask(stage, detect(DETECT, 'merge-ingame', 90))
      await ask(stage, detect(IN_GAME, 'merge-draft', 91))
    })
  }),
  own(
    'images',
    async (stage) => {
      await step(stage, 'clip', async () => {
        await ask(stage, detect(DETECT, 'pictured', 1, SYNC))
        await ask(stage, '/images/pictured.jpg')
        await ask(stage, '/images/pictured.jpg', { method: 'HEAD' })
        await ask(stage, detect(DETECT, 'bare', 2, `${SYNC}&include_image=false`))
        await ask(stage, '/images/bare.jpg')
      })
    },
    { seed: clips({ bare: 'strategy', pictured: 'strategy' }) }
  ),
  own(
    'temporary files expire',
    async (stage) => {
      await step(stage, 'clip', async () => {
        await ask(stage, detect(DETECT, 'brief', 1, SYNC))
        await ask(stage, '/images/brief.jpg')
      })
      await step(stage, 'later', async () => {
        await sleep(8000)
        await ask(stage, '/images/brief.jpg')
        await ask(stage, detect(DETECT, 'brief', 1, `${SYNC}&force=1`))
      })
    },
    {
      env: { VISION_TEMP_CLEANUP_INTERVAL_S: '1', VISION_TEMP_FILE_TTL_S: '4' },
      seed: clips({ brief: 'strategy' }),
    }
  ),
]

const statusOf = async (stage: Stage, request: Row, estimates = false): Promise<void> => {
  await ask(stage, `/queue/status/${asText(request.request_id ?? '')}`, { estimates })
}

const queue: Scenario[] = [
  own(
    'queued clips of one match',
    async (stage) => {
      let draft: Row = {}
      let strategy: Row = {}
      await step(stage, 'draft while it is read', async () => {
        draft = await ask(stage, detect(DRAFT, 'one-draft', 500))
        await waitForWorker(stage)
        await statusOf(stage, draft)
        await ask(stage, matchPath(500))
      })
      await step(stage, 'after the draft', async () => {
        await drain(stage)
        await statusOf(stage, draft)
        await ask(stage, matchPath(500))
      })
      await step(stage, 'strategy while it is read', async () => {
        strategy = await ask(stage, detect(DETECT, 'one-strategy', 500))
        await waitForWorker(stage)
        await ask(stage, matchPath(500))
      })
      await step(stage, 'after the strategy clip', async () => {
        await drain(stage)
        await statusOf(stage, strategy)
        await ask(stage, matchPath(500))
      })
      await step(stage, 'after the in-game clip', async () => {
        const inGame = await ask(stage, detect(IN_GAME, 'one-ingame', 500))
        await drain(stage)
        await statusOf(stage, inGame)
        await ask(stage, matchPath(500))
        await ask(stage, DEBUG_QUEUE)
      })
      await step(stage, 'asked again', async () => {
        await ask(stage, detect(DETECT, 'one-second', 500))
        await ask(stage, detect(DRAFT, 'one-draft', 500))
        await ask(stage, detect(IN_GAME, 'one-ingame', 500))
        await drain(stage)
        await ask(stage, matchPath(500))
      })
    },
    {
      seed: clips({
        'one-draft': { files: { 1080: 'draft' }, holdMs: 3000 },
        'one-ingame': 'ingame',
        'one-second': 'strategy',
        'one-strategy': { files: { 1080: 'strategy' }, holdMs: 3000 },
      }),
    }
  ),
  own(
    'the same request while it is read',
    async (stage) => {
      await step(stage, 'twice', async () => {
        await ask(stage, detect(DETECT, 'held', 1))
        await waitForWorker(stage)
        await ask(stage, detect(DETECT, 'held', 1))
        await ask(stage, detect(DETECT, 'held', 1, '&force=true'))
        await drain(stage)
        await ask(stage, matchPath(1))
      })
    },
    { seed: clips({ held: { files: { 1080: 'strategy' }, holdMs: 4000 } }) }
  ),
  own(
    'a queue that nobody works on',
    async (stage) => {
      const shown = { estimates: true }
      await step(stage, 'requests', async () => {
        const draft = await ask(stage, detect(DRAFT, 'a', 1), shown)
        const strategy = await ask(stage, detect(DETECT, 'b', 1), shown)
        const inGame = await ask(stage, detect(IN_GAME, 'c', 1), shown)
        const stream = await ask(stage, `${STREAM}?username=somebody&frames=2`, shown)
        await ask(stage, detect(DRAFT, 'a', 1), shown)
        await ask(stage, detect(DRAFT, 'other-draft', 1), shown)
        await ask(stage, detect(DETECT, 'a', 1), shown)
        await ask(stage, detect(DETECT, 'b', 2, '&force=1&debug=on'), shown)
        await ask(stage, `${STREAM}?username=somebody`, shown)
        await inTurn(
          [draft, strategy, inGame, stream].map((request) => async () => {
            await statusOf(stage, request, true)
          })
        )
        await ask(stage, matchPath(1))
        await ask(stage, DEBUG_QUEUE)
      })
    },
    { env: { NUM_WORKER_THREADS: '0' } }
  ),
  own(
    'waits estimated from history',
    async (stage) => {
      const shown = { estimates: true }
      await step(stage, 'requests', async () => {
        await database(stage.world).execute(
          [
            resultRow('past-1', '10', { players: [] }, 40),
            resultRow('past-2', '11', { players: [] }, 20),
            queueRow('waiting', { status: 'pending' }),
          ].join('\n')
        )
        await ask(stage, detect(DETECT, 'a', 1), shown)
        await ask(stage, detect(IN_GAME, 'b', 2), shown)
        await ask(stage, `${STREAM}?username=somebody`, shown)
      })
    },
    { env: { NUM_WORKER_THREADS: '0' } }
  ),
  own(
    'match with a clip address',
    async (stage) => {
      await step(stage, 'new match', async () => {
        await ask(stage, matchPath(600))
        await ask(stage, withClip(600, 'given'))
        await drain(stage)
        await ask(stage, matchPath(600))
      })
      await step(stage, 'forced', async () => {
        await ask(stage, `${withClip(600, 'newer')}&force=true`)
        await drain(stage)
        await ask(stage, matchPath(600))
      })
      await step(stage, 'failed match', async () => {
        await ask(stage, withClip(601, 'wrong'))
        await drain(stage)
        await ask(stage, matchPath(601))
        await ask(stage, withClip(601, 'right'))
        await drain(stage)
        await ask(stage, matchPath(601))
      })
    },
    { seed: clips({ given: 'strategy', newer: 'strategy', right: 'strategy', wrong: 'other' }) }
  ),
  own(
    'failed requests',
    async (stage) => {
      const failures: [string, string, number][] = [
        [DETECT, 'blank-clip', 1],
        [DRAFT, 'not-a-draft', 2],
        [IN_GAME, 'no-bar', 3],
        [DETECT, 'no-file', 4],
      ]
      await inTurn(
        failures.map(([route, slug, match]) => async () => {
          await step(stage, slug, async () => {
            const request = await ask(stage, detect(route, slug, match))
            await drain(stage, 180)
            await statusOf(stage, request)
            await ask(stage, matchPath(match))
          })
        })
      )
    },
    {
      seed: clips({
        'blank-clip': 'other',
        'no-bar': 'other',
        'no-file': { files: { 1080: null } },
        'not-a-draft': 'nameless',
      }),
      slow: true,
    }
  ),
  own(
    'requests that stay failed',
    async (stage) => {
      await step(stage, 'not Dota', async () => {
        const request = await ask(stage, detect(DETECT, 'elsewhere', 1))
        await drain(stage)
        await statusOf(stage, request)
        await ask(stage, matchPath(1))
      })
      await step(stage, 'not a draft', async () => {
        const request = await ask(stage, detect(DRAFT, 'nameless', 2))
        await drain(stage)
        await statusOf(stage, request)
        await ask(stage, '/match/2')
      })
      await step(stage, 'draft, then a failure', async () => {
        await ask(stage, detect(DRAFT, 'named', 3))
        await drain(stage)
        await ask(stage, detect(DETECT, 'elsewhere-too', 3))
        await drain(stage)
        await ask(stage, '/match/3')
      })
    },
    {
      seed: clips({
        elsewhere: 'other',
        'elsewhere-too': 'other',
        named: 'draft',
        nameless: 'nameless',
      }),
    }
  ),
  own(
    'sweep of failed clips',
    async (stage) => {
      await step(stage, 'sweep', async () => {
        const failed = { reason: 'transient', status: 'failed' }
        await database(stage.world).execute(
          [
            queueRow('retried', { ...failed, clip: 'again', match: '1' }),
            queueRow('permanent', { ...failed, match: '2', reason: 'permanent' }),
            queueRow('spent', { ...failed, match: '3', retries: 6 }),
            queueRow('expired', { ...failed, age: 180, match: '4' }),
            queueRow('answered', { ...failed, match: '5' }),
            resultRow('sibling', '5', { players: [] }),
          ].join('\n')
        )
        await until(
          'the sweep',
          async () => {
            const [{ rows }] = await database(stage.world).query(
              `SELECT count(*)::int AS rows FROM processing_queue WHERE status = 'completed'`
            )
            return Number(rows) > 0 ? true : null
          },
          { every: 500, timeout: 90_000 }
        )
        await ask(stage, matchPath(1))
      })
    },
    { env: { VISION_REPLAY_SWEEP_INTERVAL_S: '3' }, seed: clips({ again: 'strategy' }) }
  ),
  own('stuck requests', async (stage) => {
    await step(stage, 'reset', async () => {
      const stuck = { status: 'processing' }
      await database(stage.world).execute(
        [
          queueRow('old', { ...stuck, started: "LOCALTIMESTAMP - interval '10 minutes'" }),
          queueRow('unstarted', { ...stuck, age: 10 }),
          queueRow('fresh', { ...stuck, started: 'LOCALTIMESTAMP' }),
        ].join('\n')
      )
      await ask(stage, '/queue/debug?reset_stuck=true')
    })
  }),
  own(
    'stuck requests found by the monitor',
    async (stage) => {
      await step(stage, 'five minutes', async () => {
        const started = "LOCALTIMESTAMP - interval '10 minutes'"
        await database(stage.world).execute(queueRow('old', { started, status: 'processing' }))
        await sleep(305_000)
      })
    },
    { slow: true }
  ),
]

const twitch: Scenario[] = [
  own(
    'clips that Twitch does not know yet',
    async (stage) => {
      await inTurn(
        ['unknown', 'unfinished', 'unrendered'].map((slug) => async () => {
          await step(stage, slug, async () => {
            await ask(stage, detect(IN_GAME, slug, 1, `${SYNC}&force=1`))
            recordWaits(stage, slug)
          })
        })
      )
    },
    {
      seed: clips({
        unfinished: { files: { 1080: 'ingame' }, unfinished: 2 },
        unknown: { files: { 1080: 'ingame' }, unknown: 2 },
        // The only quality and the address in the token are both missing once.
        unrendered: { files: { 1080: 'ingame' }, missing: 2 },
      }),
    }
  ),
  own(
    'unusual clip files',
    async (stage) => {
      await inTurn(
        ['lower-quality', 'no-ranges', 'index-at-the-end'].map((slug) => async () => {
          await step(stage, slug, async () => {
            await ask(stage, detect(DETECT, slug, 1, `${SYNC}&force=1`))
          })
        })
      )
    },
    {
      seed: clips({
        'index-at-the-end': { duration: 6, files: { 1080: 'index_last' } },
        'lower-quality': { files: { 1080: null, 720: 'strategy720' } },
        'no-ranges': { files: { 1080: 'strategy' }, ignoresRanges: true },
      }),
    }
  ),
  own(
    'a queued clip that Twitch shows after a retry',
    async (stage) => {
      await step(stage, 'first pass', async () => {
        await ask(stage, detect(DETECT, 'slow-clip', 1))
        await drain(stage, 180)
        await ask(stage, matchPath(1))
        recordWaits(stage, 'slow-clip')
      })
      await step(stage, 'second pass', async () => {
        await sleep(65_000)
        await drain(stage, 180)
        await ask(stage, matchPath(1))
      })
    },
    { seed: clips({ 'slow-clip': { files: { 1080: 'strategy' }, unknown: 10 } }), slow: true }
  ),
  own(
    'a clip that Twitch never shows',
    async (stage) => {
      await step(stage, 'at once', async () => {
        await ask(stage, detect(DETECT, 'never', 1, SYNC))
        recordWaits(stage, 'never')
      })
    },
    { seed: clips({}), slow: true }
  ),
]

const streams: Scenario[] = [
  own(
    'live streams',
    async (stage) => {
      await step(stage, 'live', async () => {
        await ask(stage, `${STREAM}?username=playing&frames=2&queue=false&include_image=1`)
        await ask(stage, '/images/stream_playing.jpg')
      })
      await step(stage, 'offline', async () => {
        await ask(stage, `${STREAM}?username=offline&queue=false`)
      })
      await inTurn(
        ['dark', 'waiting'].map((channel) => async () => {
          await step(stage, channel, async () => {
            await ask(stage, `${STREAM}?username=${channel}&queue=false&frames=1`)
          })
        })
      )
      await step(stage, 'queued', async () => {
        const request = await ask(stage, `${STREAM}?username=playing&frames=1`)
        await drain(stage)
        await statusOf(stage, request)
      })
    },
    { seed: clips({}, { dark: 'live_dark', playing: 'live', waiting: 'live_waiting' }) }
  ),
]

const local: Scenario[] = [
  own(
    'run locally',
    async (stage) => {
      await step(stage, 'no key and no queue', async () => {
        await ask(stage, detect(DETECT, 'here', 1), { key: null })
        await ask(stage, matchPath(1), { key: null })
        await ask(stage, `${STREAM}?username=offline`, { key: null })
      })
    },
    { env: { RUN_LOCALLY: 'true' }, seed: clips({ here: 'strategy' }) }
  ),
]

export const vision: Suite = {
  // Recognition needs much CPU.
  groupsAtOnce: 3,
  isReady: async (host) => {
    const response = await fetch(`http://${host}:${PORT}/health`)
    return response.ok
  },
  isSettled: () => true,
  memoryMb: 2048,
  scenarios: [
    ...startup,
    ...requests,
    ...recognition,
    ...caching,
    ...queue,
    ...twitch,
    ...streams,
    ...local,
  ],
  seed: () => {
    // Each scenario makes its own clips.
  },
  snapshot,
}
