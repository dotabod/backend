import { ErrorReporter } from './error-reporter'
import { createAppLogger } from './logger-impl'

const EXIT_FLUSH_MS = 2000

export const logger = createAppLogger()

/** Exits once errors logged so far have been sent, or after two seconds. */
export const exitAfterReporting = async function exitAfterReporting(code: number): Promise<void> {
  try {
    await Promise.all(
      logger.transports.map(async (transport) => {
        if (transport instanceof ErrorReporter) {
          await transport.flush(EXIT_FLUSH_MS)
        }
      })
    )
  } finally {
    process.exit(code)
  }
}

/** Reports a crash before exiting. Unhandled rejections arrive here too. */
export const exitOnCrash = function exitOnCrash(): void {
  process.on('uncaughtException', (error) => {
    logger.error('Unhandled error occurred. Exiting...', { error })
    void exitAfterReporting(1)
  })
}
