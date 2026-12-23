import { createLogger, format, transports } from 'winston'

import { ErrorReporter } from './error-reporter'

const { combine, printf, errors, timestamp: addTimestamp } = format

const handleErrors = format((info) => {
  if (info instanceof Error) {
    return { ...info, stack: info.stack }
  }
  if (info.e instanceof Error) {
    return { ...info, 'e.stack': info.e.stack }
  }
  if (info.error instanceof Error) {
    return { ...info, 'error.stack': info.error.stack }
  }
  return info
})

const customFormat = printf(
  ({ message, level, timestamp, ...rest }) =>
    `[${String(timestamp)}] ${level}: ${String(message)}${Object.keys(rest).length ? ` ${JSON.stringify(rest)}` : ''}`
)

const createErrorReporter = (): ErrorReporter | null => {
  const dsn = process.env.SENTRY_DSN ?? ''
  if (dsn === '') {
    return null
  }
  return new ErrorReporter({
    dsn,
    environment: process.env.DOTABOD_ENV,
    release: process.env.COMMIT_HASH,
    // The image sets this to the package path, such as packages/dota.
    service: process.env.SERVICE_CONTEXT?.split('/').at(-1) ?? 'unknown',
  })
}

export const createAppLogger = function createAppLogger() {
  const reporter = createErrorReporter()
  return createLogger({
    format: combine(handleErrors(), errors({ stack: true }), addTimestamp(), customFormat),
    transports: [new transports.Console(), ...(reporter === null ? [] : [reporter])],
  })
}
