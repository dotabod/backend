// What Vision asks outside: Twitch GQL for clips and streams, the clip files, the live stream that
// streamlink opens, and the hero lists with their portraits. The clips and pictures come from the
// image that vision/Dockerfile builds.
import { z } from 'zod'

import { readImageFiles } from '../docker.js'
import { asText } from '../json.js'
import type { Json } from '../json.js'
import type { Recorder } from '../recorder.js'
import type { Call, Reply } from './http.js'

const MEDIA_IMAGE = 'dotabod-compare/vision-media'

let media: Promise<Map<string, Buffer>> | null = null
/** The files of the media image, read once for all worlds. */
export const readMedia = async (): Promise<Map<string, Buffer>> => {
  media ??= readImageFiles(MEDIA_IMAGE, '/media')
  return await media
}

export interface Clip {
  /** The file behind each quality, highest first. A quality with null is listed but missing. */
  files: Record<string, string | null>
  /** Twitch does not know the clip for this many lookups. */
  unknown?: number
  /** Twitch has no playback token for the clip for this many lookups. */
  unfinished?: number
  /** Every file of the clip is missing for this many requests. */
  missing?: number
  /** The file server waits this long, so that a request stays in work. */
  holdMs?: number
  /** The file server sends everything, whatever range was asked for. */
  ignoresRanges?: boolean
  duration?: number
}

interface Hero {
  alticons: string[]
  files: string[]
  id: number
  name: string
  tag: string
}

const heroesSchema = z.array(
  z.object({
    alticons: z.array(z.string()),
    files: z.array(z.string()),
    id: z.number(),
    name: z.string(),
    tag: z.string(),
  })
)

const gqlSchema = z.object({
  operationName: z.string(),
  query: z.string().optional(),
  variables: z.record(z.string(), z.json()),
})

const ok = (body: Json): Reply => ({ body, status: 200 })
const file = (bytes: Buffer, type: string, status = 200): Reply => ({
  bytes,
  headers: { 'Content-Length': String(bytes.length), 'Content-Type': type },
  status,
})
const notFound: Reply = { status: 404, text: 'Not found' }

/** Answers with the part of a file that was asked for. */
const sendRange = (bytes: Buffer, range: string | undefined, type: string): Reply => {
  const wanted = /^bytes=(?<from>\d+)-(?<to>\d*)$/u.exec(range ?? '')?.groups
  if (wanted === undefined) {
    return file(bytes, type)
  }
  const from = Number(wanted.from)
  const to = wanted.to === '' ? bytes.length - 1 : Math.min(Number(wanted.to), bytes.length - 1)
  if (from > to) {
    return { headers: { 'Content-Range': `bytes */${bytes.length}` }, status: 416 }
  }
  const part = file(bytes.subarray(from, to + 1), type, 206)
  return {
    ...part,
    headers: { ...part.headers, 'Content-Range': `bytes ${from}-${to}/${bytes.length}` },
  }
}

/** The name of a hero in the game files. */
const internal = (hero: Hero): string => `npc_dota_hero_${hero.tag}`

export class VisionUpstreams {
  private readonly recorder: Recorder
  private readonly clips = new Map<string, Clip>()
  private readonly watched = new Set<string>()
  /** Which live stream each channel shows: the name of a `.ts` file. Others are offline. */
  readonly channels = new Map<string, string>()
  /** Hero list sources that answer with an error. */
  readonly brokenSources = new Set<string>()
  media = new Map<string, Buffer>()

  constructor(recorder: Recorder) {
    this.recorder = recorder
  }

  /** Makes Twitch know a clip. By default it has one quality, 1080p. */
  addClip(slug: string, clip: Clip | string): void {
    const full = clip instanceof Object ? clip : { files: { 1080: clip } }
    this.clips.set(slug, { ...full })
  }

  /** Returns null if the request is not for Vision. */
  answer(call: Call, address: string): Reply | null {
    const [, service, ...rest] = call.path.split('/')
    switch (service) {
      case 'gql': {
        return this.answerGql(call, address)
      }
      case 'cdn': {
        return this.answerFile(call, rest)
      }
      case 'usher': {
        return this.answerUsher(rest, address)
      }
      case 'live': {
        return this.answerLive(call, rest)
      }
      case 'heroes': {
        return this.answerHeroes(rest)
      }
      default: {
        return null
      }
    }
  }

  private heroes(): Hero[] {
    return heroesSchema.parse(JSON.parse(this.read('heroes.json').toString()))
  }

  private read(name: string): Buffer {
    const bytes = this.media.get(name)
    if (bytes === undefined) {
      throw new Error(`The media image has no file named ${name}`)
    }
    return bytes
  }

  private answerGql(call: Call, address: string): Reply | null {
    const parsed = gqlSchema.safeParse(JSON.parse(call.body || 'null'))
    if (!parsed.success) {
      return null
    }
    const { operationName, query, variables } = parsed.data
    const clientId = call.headers['client-id'] ?? null
    if (operationName === 'VideoAccessToken_Clip') {
      const slug = asText(variables.slug)
      const text = query?.replaceAll(/\s+/gu, ' ') ?? null
      this.recorder.add('gql', operationName, { clientId, query: text, slug }, [slug])
      return ok({ data: { clip: this.clipData(slug, address) } })
    }
    if (operationName === 'PlaybackAccessToken') {
      const channel = asText(variables.login)
      this.recorder.add('gql', operationName, { clientId, variables }, [channel])
      if (!this.channels.has(channel)) {
        return ok({ data: { streamPlaybackAccessToken: null } })
      }
      const value = JSON.stringify({
        adblock: false,
        channel,
        chansub: { restricted_bitrates: [] },
        geoblock_reason: '',
        hide_ads: false,
        server_ads: false,
        show_ads: false,
      })
      return ok({ data: { streamPlaybackAccessToken: { signature: 'stream-signature', value } } })
    }
    return null
  }

  private clipData(slug: string, address: string): Json {
    const clip = this.clips.get(slug)
    if (clip === undefined) {
      return null
    }
    if ((clip.unknown ?? 0) > 0) {
      clip.unknown = (clip.unknown ?? 0) - 1
      return null
    }
    const about = {
      broadcaster: { displayName: 'Streamer' },
      createdAt: '2026-12-01T00:00:00Z',
      durationSeconds: clip.duration ?? 8,
      id: slug,
      title: 'A clip',
    }
    if ((clip.unfinished ?? 0) > 0) {
      clip.unfinished = (clip.unfinished ?? 0) - 1
      return { ...about, playbackAccessToken: null, videoQualities: [] }
    }
    const qualities = Object.keys(clip.files).toSorted(
      (left, right) => Number(right) - Number(left)
    )
    const fallback = `${address}/cdn/${slug}/fallback/${qualities.at(-1)}/index.mp4`
    const value = JSON.stringify({ clip_uri: fallback, slug })
    return {
      ...about,
      playbackAccessToken: { signature: `signature-${slug}`, value },
      videoQualities: qualities.map((quality) => ({
        frameRate: 60,
        quality,
        sourceURL: `${address}/cdn/${slug}/${quality}.mp4`,
      })),
    }
  }

  private answerFile(call: Call, [slug, ...path]: string[]): Reply {
    const clip = this.clips.get(slug)
    const isFallback = path[0] === 'fallback'
    const quality = isFallback ? path[1] : path[0].replace('.mp4', '')
    const { range } = call.headers
    const signed =
      call.query.get('sig') === `signature-${slug}` && (call.query.get('token') ?? '') !== ''
    const name = signed ? clip?.files[quality] : null
    let reply = notFound
    if (clip !== undefined && (clip.missing ?? 0) > 0) {
      clip.missing = (clip.missing ?? 0) - 1
    } else if (name !== null && name !== undefined) {
      const asked = clip?.ignoresRanges === true ? undefined : range
      reply = sendRange(this.read(`${name}.mp4`), asked, 'video/mp4')
      // Not the small probe, which gives up after ten seconds.
      if (range !== 'bytes=0-0') {
        reply.delay = clip?.holdMs
      }
    }
    const data = { path: path.join('/'), range: range ?? null, signed, status: reply.status }
    this.recorder.add('cdn', `${call.method} clip`, { ...data, slug }, [slug])
    return reply
  }

  private answerUsher(path: string[], address: string): Reply {
    const channel = path.at(-1)?.replace('.m3u8', '') ?? ''
    this.recorder.add('usher', 'channel playlist', { channel }, [channel])
    if (!this.channels.has(channel)) {
      return notFound
    }
    const text = [
      '#EXTM3U',
      '#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID="chunked",NAME="1080p60 (source)",AUTOSELECT=YES,DEFAULT=YES',
      '#EXT-X-STREAM-INF:BANDWIDTH=8000000,CODECS="avc1.64002A",RESOLUTION=1920x1080,VIDEO="chunked",FRAME-RATE=60.000',
      `${address}/live/${channel}/index.m3u8`,
      '',
    ].join('\n')
    return { headers: { 'Content-Type': 'application/vnd.apple.mpegurl' }, status: 200, text }
  }

  private answerLive(call: Call, [channel, name]: string[]): Reply {
    const stream = this.channels.get(channel)
    // Players fetch these as often as they like, so only the first time counts.
    if (!this.watched.has(`${channel}/${name}`)) {
      this.watched.add(`${channel}/${name}`)
      this.recorder.add('stream', name, { channel }, [channel])
    }
    if (stream === undefined) {
      return notFound
    }
    if (name === 'index.m3u8') {
      const text = [
        '#EXTM3U',
        '#EXT-X-VERSION:3',
        '#EXT-X-TARGETDURATION:20',
        '#EXT-X-MEDIA-SEQUENCE:0',
        '#EXTINF:20.000,',
        '0.ts',
        '#EXT-X-ENDLIST',
        '',
      ].join('\n')
      return { headers: { 'Content-Type': 'application/vnd.apple.mpegurl' }, status: 200, text }
    }
    return sendRange(this.read(`${stream}.ts`), call.headers.range, 'video/mp2t')
  }

  private answerHeroes([source, name]: string[]): Reply {
    this.recorder.add('assets', source, { name: name ?? null })
    const broken = { status: 500, text: 'Broken' }
    const heroes = this.heroes()
    if (source === 'images' || source === 'portraits') {
      const bytes = this.media.get(`portraits/${name}`)
      // The alternate portraits have a picture in their 404 too.
      return bytes === undefined
        ? file(this.read(`portraits/${heroes[0].tag}.png`), 'image/png', 404)
        : file(bytes, 'image/png')
    }
    if (this.brokenSources.has(source)) {
      return broken
    }
    switch (source) {
      case 'valve': {
        const list = heroes.map((hero) => ({
          id: hero.id,
          name: internal(hero),
          name_english_loc: hero.name,
          name_loc: hero.name,
        }))
        return ok({ result: { data: { heroes: list }, status: 1 } })
      }
      case 'odota': {
        const list = heroes.map((hero): [string, Json] => [
          String(hero.id),
          { id: hero.id, localized_name: hero.name, name: internal(hero) },
        ])
        return ok(Object.fromEntries(list))
      }
      case 'spectral': {
        const list = heroes.map((hero) => ({
          aliases: hero.tag.replaceAll('_', ' '),
          alt_name: '',
          alticons: hero.alticons,
          id: hero.id,
          localized_name: hero.name,
          name: internal(hero),
          tag: hero.tag,
        }))
        return ok({ result: { heroes: list } })
      }
      case 'abilities': {
        const abilities = heroes.map((hero): [string, Json] => [
          internal(hero),
          { abilities: [`${hero.tag}_strike`], talents: [] },
        ])
        return ok(Object.fromEntries(abilities))
      }
      default: {
        return notFound
      }
    }
  }
}
