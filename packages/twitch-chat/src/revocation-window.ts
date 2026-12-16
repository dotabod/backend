// Twitch can revoke thousands of subscriptions in one burst. The first event
// per user wins, and duplicates must not extend the three-second window.
const WINDOW_MS = 3000

export const acceptRevocation = function acceptRevocation(
  recent: Map<string, number>,
  userId: string,
  now: number
): boolean {
  const start = recent.get(userId)
  if (start !== undefined && now - start <= WINDOW_MS) {
    return false
  }
  recent.set(userId, now)
  return true
}

export const expireRevocations = function expireRevocations(
  recent: Map<string, number>,
  now: number
): void {
  for (const [userId, start] of recent) {
    if (now - start > WINDOW_MS) {
      recent.delete(userId)
    }
  }
}
