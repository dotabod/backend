/// <reference lib="es2024.promise" />

export const withTimeout = async function withTimeout<T>(
  request: Promise<T>,
  timeoutMs = 30_000
): Promise<T> {
  const expired = Promise.withResolvers<never>()
  const timer = setTimeout(() => {
    expired.reject(new Error('Operation timed out'))
  }, timeoutMs)
  try {
    return await Promise.race([request, expired.promise])
  } finally {
    clearTimeout(timer)
  }
}
