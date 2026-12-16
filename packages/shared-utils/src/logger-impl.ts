import { createLogger, format, transports } from 'winston'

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

export const createAppLogger = function createAppLogger() {
  return createLogger({
    format: combine(handleErrors(), errors({ stack: true }), addTimestamp(), customFormat),
    transports: [new transports.Console()],
  })
}
