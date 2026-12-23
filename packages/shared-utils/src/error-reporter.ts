import { Scope, createStackParser, createTransport, linkedErrorsIntegration } from '@sentry/core'
import type { ErrorEvent } from '@sentry/core'
import { ServerRuntimeClient, nodeStackLineParser } from '@sentry/core/server'
import type { LogEntry } from 'winston'
import Transport from 'winston-transport'
import { z } from 'zod'

const REPEAT_WINDOW_MS = 60_000
const MAX_TRACKED_OPERATIONS = 500
const MAX_INPUT_LENGTH = 4000
const MAX_TEXT_LENGTH = 500
const REQUEST_TIMEOUT_MS = 5000

// Everything else a log line carries stays in the container logs. User IDs in particular are
// also overlay and GSI tokens, so a field has to be known to be safe before it leaves the host.
const SAFE_FIELDS = [
  'attempt',
  'code',
  'command',
  'commandKey',
  'count',
  'dropReasonCode',
  'eventName',
  'handlerName',
  'heroId',
  'heroName',
  'matchId',
  'match_id',
  'reason',
  'settingKey',
  'stage',
  'state',
  'status',
  'type',
]

interface ErrorReporterOptions {
  dsn: string
  environment?: string
  release?: string
  service: string
}

/** Removes tokens, account IDs, emails and query strings from free text. */
export const scrubText = (text: string): string => {
  // Cut long text at a space, so half a token never slips past the length check below.
  const bounded =
    text.length > MAX_INPUT_LENGTH ? text.slice(0, MAX_INPUT_LENGTH).replace(/\S*$/u, '') : text
  return bounded
    .replaceAll(/\b(?<scheme>Bearer|OAuth)\s+\S+/giu, '$<scheme> <redacted>')
    .replaceAll(/(?<scheme>\w+:\/\/)[^\s/@]+@/gu, '$<scheme><redacted>@')
    .replaceAll(/(?<url>https?:\/\/[^\s?#]+)[?#]\S*/gu, '$<url>')
    .replaceAll(/[^\s@"'<>]+@[^\s@"'<>]+\.[a-z]{2,}/giu, '<email>')
    .replaceAll(/(?=[\w-]*\d)[\w-]{20,}/gu, '<id>')
    .replaceAll(/\d{6,}/gu, '<id>')
    .slice(0, MAX_TEXT_LENGTH)
}

const scalar = z.union([z.string(), z.number(), z.boolean()])
const failure = z.union([
  z.instanceof(Error),
  z.string().transform(scrubText),
  // Supabase and Twitch reject with plain objects. Their other fields can quote row contents.
  z
    .object({ code: scalar.nullish(), message: z.string() })
    .transform(({ code, message }) => scrubText(`${code ?? 'no code'}: ${message}`)),
])
type Failure = z.infer<typeof failure>

const splatKey = Symbol.for('splat')
const logArguments = z.object({ [splatKey]: z.tuple([failure]).rest(z.unknown()) })

const findFailure = (entry: LogEntry): Failure | undefined => {
  for (const candidate of [entry.error, entry.e, entry.err]) {
    const { data } = failure.safeParse(candidate)
    if (data !== undefined) {
      return data
    }
  }
  return logArguments.safeParse(entry).data?.[splatKey][0]
}

const safeFields = (entry: LogEntry) =>
  Object.fromEntries(
    SAFE_FIELDS.flatMap((key) => {
      const { data } = scalar.safeParse(entry[key])
      if (data === undefined) {
        return []
      }
      // A match ID is public and is the first thing anyone looks up.
      const isMatch = key === 'matchId' || key === 'match_id'
      return [[key, isMatch ? String(data).slice(0, 20) : scrubText(String(data))]]
    })
  )

const scrubEvent = (event: ErrorEvent): ErrorEvent => {
  for (const exception of event.exception?.values ?? []) {
    if (exception.value !== undefined) {
      exception.value = scrubText(exception.value)
    }
  }
  return event
}

const createClient = ({ dsn, environment, release, service }: ErrorReporterOptions) =>
  new ServerRuntimeClient({
    // For a line logged without an Error, the stack would only show winston and this file, and
    // Sentry would title the issue after it. Real errors keep their own stack.
    attachStacktrace: false,
    beforeSend: scrubEvent,
    dsn,
    environment,
    integrations: [linkedErrorsIntegration()],
    platform: 'node',
    release,
    runtime: { name: 'node', version: process.version },
    serverName: service,
    stackParser: createStackParser(nodeStackLineParser()),
    transport: (options) =>
      createTransport(options, async ({ body }) => {
        const response = await fetch(options.url, {
          body,
          headers: options.headers,
          method: 'POST',
          signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
        })
        await response.body?.cancel()
        return {
          headers: {
            'retry-after': response.headers.get('retry-after'),
            'x-sentry-rate-limits': response.headers.get('x-sentry-rate-limits'),
          },
          statusCode: response.status,
        }
      }),
  })

/**
 * Sends every error the logger writes to Sentry, grouped by its log message. It uses the core
 * client because the full Node SDK also patches http and costs three times the memory.
 */
export class ErrorReporter extends Transport {
  private readonly client: ServerRuntimeClient
  private readonly recent = new Map<string, { skipped: number; until: number }>()
  private readonly service: string

  constructor(options: ErrorReporterOptions) {
    super({ level: 'error' })
    this.service = options.service
    this.client = createClient(options)
    this.client.init()
  }

  override log(entry: LogEntry, next: () => void): void {
    try {
      this.report(entry, findFailure(entry))
    } catch (error) {
      // Logging must never take a service down.
      console.error('Could not report an error to Sentry', error)
    }
    next()
  }

  async flush(timeoutMs: number): Promise<void> {
    await this.client.flush(timeoutMs)
  }

  private report(entry: LogEntry, cause?: Failure): void {
    const operation = scrubText(entry.message)
    const skipped = this.countSkipped(operation)
    if (skipped === null) {
      return
    }

    const scope = new Scope()
    scope.setClient(this.client)
    scope.setTags({ operation: operation.slice(0, 200), service: this.service })
    scope.setExtras({
      ...safeFields(entry),
      error: cause instanceof Error ? scrubText(cause.message) : cause,
      skipped,
    })
    if (cause instanceof Error) {
      scope.setFingerprint(['{{ default }}', this.service, operation])
      scope.captureException(cause)
    } else {
      scope.setFingerprint([this.service, operation])
      scope.captureMessage(operation, 'error')
    }
  }

  // An outage can log the same failure thousands of times. One report a minute is enough, with
  // the number left out attached to the next one. Returns null when this one should be skipped.
  private countSkipped(operation: string): number | null {
    const now = Date.now()
    const previous = this.recent.get(operation)
    if (previous !== undefined && now < previous.until) {
      previous.skipped += 1
      return null
    }
    if (this.recent.size >= MAX_TRACKED_OPERATIONS) {
      this.recent.clear()
    }
    this.recent.set(operation, { skipped: 0, until: now + REPEAT_WINDOW_MS })
    return previous?.skipped ?? 0
  }
}
