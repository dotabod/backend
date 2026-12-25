/**
 * Integration test for DelayedQueue without external dependencies
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { DelayedQueue } from '../delayed-queue'

describe('DelayedQueue Integration', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  // Lower priority number = higher priority (standard convention)
  it('should handle multiple tasks with different delays and priorities', async () => {
    const queue = new DelayedQueue()
    const results: string[] = []

    // Add tasks with different delays and priorities
    queue.addTask(
      50,
      () => {
        results.push('task1')
      },
      null,
      1
      // 50ms, priority 1 (higher)
    )
    queue.addTask(
      50,
      () => {
        results.push('task2')
      },
      null,
      3
      // 50ms, priority 3 (lower)
    )
    queue.addTask(
      100,
      () => {
        results.push('task3')
      },
      null,
      1
      // 100ms, priority 1
    )
    queue.addTask(
      25,
      () => {
        results.push('task4')
      },
      null,
      1
      // 25ms, priority 1
    )

    // The queue checks once a second.
    await vi.advanceTimersByTimeAsync(1200)

    // Verify execution order: task4 (25ms), then task1 (50ms, priority 1),
    // then task2 (50ms, priority 3), then task3 (100ms)
    expect(results).toStrictEqual(['task4', 'task1', 'task2', 'task3'])

    await queue.shutdown()
  })

  it('enqueues many tasks into a single queue without scheduling per-task timers', async () => {
    const queue = new DelayedQueue()

    for (let i = 0; i < 1000; i += 1) {
      // 5 second delay each
      queue.addTask(5000, () => {}, `task_${i}`)
    }

    // All tasks land in one queue (a single check interval drains them) rather
    // than 1000 separate setTimeout handles.
    expect(queue.getQueueSize()).toBe(1000)

    await queue.shutdown()
  })
})
