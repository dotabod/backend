import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { DelayedQueue } from '../delayed-queue'

describe(DelayedQueue, () => {
  let queue: DelayedQueue

  beforeEach(() => {
    vi.useFakeTimers()
    queue = new DelayedQueue()
  })

  afterEach(async () => {
    await queue.shutdown()
    vi.useRealTimers()
  })

  it('should add tasks to the queue and return a unique usable id', () => {
    const callback = vi.fn(() => {})
    const taskId = queue.addTask(1000, callback, 'test payload')
    const secondId = queue.addTask(1000, callback, 'test payload')

    expect(taskId).toBeTypeOf('string')
    expect(taskId.length).toBeGreaterThan(0)
    expect(secondId).not.toBe(taskId)
    expect(queue.getQueueSize()).toBe(2)
    // The returned id identifies the task it created.
    expect(queue.removeTask(taskId)).toBeTruthy()
    expect(queue.getQueueSize()).toBe(1)
  })

  // The queue checks once a second, so each test advances the clock past one check.
  it('should execute tasks after delay', async () => {
    const callback = vi.fn(() => {})
    const payload = { test: 'data' }

    queue.addTask(100, callback, payload)

    await vi.advanceTimersByTimeAsync(1200)

    expect(callback).toHaveBeenCalledWith(payload)
    expect(queue.getQueueSize()).toBe(0)
  })

  it('should respect priority when execution times are equal', async () => {
    const results: number[] = []
    const delay = 100

    // Add tasks with same delay but different priorities
    // Note: Lower priority number = higher priority (standard convention)
    queue.addTask(
      delay,
      () => {
        results.push(1)
      },
      null,
      1
      // Highest priority
    )
    queue.addTask(
      delay,
      () => {
        results.push(3)
      },
      null,
      3
      // Lowest priority
    )
    queue.addTask(
      delay,
      () => {
        results.push(2)
      },
      null,
      2
      // Medium priority
    )

    await vi.advanceTimersByTimeAsync(1200)

    // Lower priority number executes first
    expect(results).toStrictEqual([1, 2, 3])
  })

  it('should remove tasks from queue', () => {
    const callback = vi.fn(() => {})
    const taskId = queue.addTask(1000, callback)

    expect(queue.getQueueSize()).toBe(1)

    const removed = queue.removeTask(taskId)
    expect(removed).toBeTruthy()
    expect(queue.getQueueSize()).toBe(0)
  })

  it('should handle errors in task callbacks gracefully', async () => {
    const goodCallback = vi.fn(() => {})
    const badCallback = vi.fn(() => {
      throw new Error('Test error')
    })

    queue.addTask(50, badCallback)
    queue.addTask(100, goodCallback)

    await vi.advanceTimersByTimeAsync(1200)

    expect(badCallback).toHaveBeenCalledOnce()
    expect(goodCallback).toHaveBeenCalledOnce()
  })

  it('should clamp delays to maximum allowed', () => {
    const callback = vi.fn(() => {})
    // 50 minutes
    const maxDelay = 50 * 60 * 1000
    // 60 minutes
    const excessiveDelay = 60 * 60 * 1000

    queue.addTask(excessiveDelay, callback)

    const nextTaskTime = queue.getNextTaskTime()
    expect(nextTaskTime).toBeLessThanOrEqual(Date.now() + maxDelay)
  })

  it('should execute remaining tasks during shutdown', async () => {
    const callback = vi.fn(() => {})

    // Long delay
    queue.addTask(1000, callback, 'test')

    await queue.shutdown(true)

    expect(callback).toHaveBeenCalledWith('test')
  })

  it('should clear tasks during shutdown without execution', async () => {
    const callback = vi.fn(() => {})

    queue.addTask(1000, callback)
    expect(queue.getQueueSize()).toBe(1)

    await queue.shutdown(false)

    expect(callback).not.toHaveBeenCalled()
    expect(queue.getQueueSize()).toBe(0)
  })
})
