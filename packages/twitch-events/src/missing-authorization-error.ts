// The streamer removed Dotabod's access. Revoking them is the whole response, so callers
// should not report it as a failure.
export class MissingAuthorizationError extends Error {
  constructor(message: string) {
    super(`Subscription failed with status 403: ${message}`)
    this.name = 'MissingAuthorizationError'
  }
}
