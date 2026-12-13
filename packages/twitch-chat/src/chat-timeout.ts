/// <reference lib="es2024.promise" />
// Bound each external operation that can hold a reply or its continuations.
// Abort fetch as well as settling the caller if a dependency ignores abort.
export const withChatTimeout = async function withChatTimeout<T>(
  start: (signal: AbortSignal) => PromiseLike<T>
): Promise<T> {
  const controller = new AbortController()
  const expired = Promise.withResolvers<never>()
  const timer = setTimeout(() => {
    expired.reject(new DOMException('Chat operation timed out', 'TimeoutError'))
    controller.abort()
  }, 15_000)
  try {
    return await Promise.race([start(controller.signal), expired.promise])
  } finally {
    clearTimeout(timer)
  }
}
