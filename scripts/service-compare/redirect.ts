// Loaded into the Node services with --import. Node has no variables for these addresses, so
// requests to them go to the address in the variable that the other versions read.
import http from 'node:http'
import type { ClientRequest, IncomingMessage } from 'node:http'
import https from 'node:https'
import type { RequestOptions } from 'node:https'
import { syncBuiltinESMExports } from 'node:module'

type OnResponse = (response: IncomingMessage) => void

const { env } = process
const database = env.DB_URL ?? ''
// The database can be a container of its own, beside the fakes.
const hosts = new Set(
  [database, env.TWITCH_API_URL ?? database].map((url) => new URL(url).hostname)
)
const targets = [
  ['https://api.twitch.tv/helix', env.TWITCH_API_URL],
  ['https://id.twitch.tv/oauth2', env.TWITCH_AUTH_URL],
  ['https://gql.twitch.tv/gql', env.TWITCH_GQL_URL],
  ['https://eventsub.wss.twitch.tv/ws', env.EVENTSUB_URL?.replace('ws:', 'http:')],
  ['https://api-free.deepl.com', env.DEEPL_URL],
  ['https://api.deepl.com', env.DEEPL_URL],
  ['https://api.openai.com/v1', env.OPENAI_URL],
  [`https://${env.VISION_API_HOST}`, env.VISION_API_URL],
  ['https://api.steampowered.com', env.STEAM_API_URL],
  ['https://www.dota2.com/datafeed/patchnoteslist?language=english', env.DOTA_PATCH_URL],
  ['https://ws.audioscrobbler.com/2.0/', env.LASTFM_URL],
] as const

const redirect = (address: string): string => {
  if (address.startsWith('http://') && hosts.has(new URL(address).hostname)) {
    return address
  }
  for (const [from, to] of targets) {
    if (to !== undefined && address.startsWith(from)) {
      return to + address.slice(from.length)
    }
  }
  const { host, hostname } = new URL(address)
  if (hosts.has(hostname)) {
    return address.replace(/^https/u, 'http')
  }
  // The network has no way out either. This makes the attempt visible.
  console.error(`Refused a connection to ${host}`)
  throw new Error(`Refused a connection to ${host}`)
}

const realFetch = globalThis.fetch
globalThis.fetch = async (input, init) => {
  if (input instanceof Request) {
    return await realFetch(new Request(redirect(input.url), input), init)
  }
  return await realFetch(redirect(input.toString()), init)
}

const addressOf = ({ host, hostname, path, port }: RequestOptions): string => {
  // axios passes an empty port for the usual one.
  const suffix = [0, 443].includes(Number(port ?? 0)) ? '' : `:${port}`
  return `https://${hostname ?? host}${suffix}${path ?? '/'}`
}

type Request = [RequestOptions | string | URL, (OnResponse | RequestOptions)?, OnResponse?]

const isCallback = (value?: OnResponse | RequestOptions): value is OnResponse =>
  Object.prototype.toString.call(value).endsWith('Function]')

// axios passes options without a prototype, which instanceof would not recognize.
const isOptions = (value: RequestOptions | string | URL): value is RequestOptions =>
  Object(value) === value && !(value instanceof URL)

const plainRequest = (...[input, second, third]: Request): ClientRequest => {
  const options = isOptions(input) ? input : second
  const settings = isCallback(options) ? {} : { ...options }
  const target = new URL(redirect(isOptions(input) ? addressOf(settings) : input.toString()))
  // These describe the encrypted connection that would have been made.
  delete settings.agent
  delete settings.createConnection
  delete settings.defaultPort
  delete settings.host
  delete settings.servername
  return http.request(
    {
      ...settings,
      hostname: target.hostname,
      path: target.pathname + target.search,
      port: target.port,
      protocol: 'http:',
    },
    isCallback(second) ? second : third
  )
}

https.request = plainRequest
https.get = (...given: Request): ClientRequest => {
  const request = plainRequest(...given)
  request.end()
  return request
}
syncBuiltinESMExports()
