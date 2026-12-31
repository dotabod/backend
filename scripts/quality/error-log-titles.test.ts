import { globSync, readFileSync } from 'node:fs'
import path from 'node:path'

import { Visitor, parseSync } from 'vite'
import type { ESTree } from 'vite'
import { describe, expect, it } from 'vitest'

// Lives outside packages/ so that changing it does not release the services.
const root = path.resolve(import.meta.dirname, '../..')

// Splits one failure over several issues. Fixing it releases twitch-chat; remove it here then.
const known = ['packages/twitch-chat/src/event-sub-socket.ts: message: err.message']

// Some files pick the level first: `const log = failed ? logger.error : logger.warn`.
const errorLogs = new Set(['logger.error', 'log'])
const messageKeys = new Set(['message', "'message'"])

/** Fields named `message` in `logger.error` calls. Winston adds their text to the title. */
const findMessageFields = (filename: string, source: string): string[] => {
  const { errors, program } = parseSync(filename, source)
  if (errors.length > 0) {
    throw new Error(`Could not parse ${filename}: ${errors[0].message}`)
  }
  const textOf = ({ end, start }: { end: number; start: number }) => source.slice(start, end)
  const found: string[] = []
  const checkCall = ({ arguments: values, callee }: ESTree.CallExpression) => {
    const [, fields] = values
    if (fields?.type !== 'ObjectExpression' || !errorLogs.has(textOf(callee))) {
      return
    }
    for (const field of fields.properties) {
      if (field.type === 'Property' && messageKeys.has(textOf(field.key))) {
        found.push(`${filename}: ${textOf(field)}`)
      }
    }
  }
  new Visitor({ CallExpression: checkCall }).visit(program)
  return found
}

describe('error log titles', () => {
  it.each([
    "logger.error('Failed', { error, message })",
    "logger.error('Failed', {\n  message: text,\n})",
    "logger.error('Failed', { 'message': text })",
    "log('Failed', { message })",
  ])('finds the field in %j', (source) => {
    expect(findMessageFields('example.ts', source)).toHaveLength(1)
  })

  it.each([
    "logger.error('Failed', { error, text: message })",
    "logger.error('Failed', { error: { message } })",
    "logger.info('Received', { message })",
  ])('accepts %j', (source) => {
    expect(findMessageFields('example.ts', source)).toStrictEqual([])
  })

  it('never puts variable text in a title, because titles are sent to Sentry', () => {
    const files = globSync('packages/*/src/**/*.ts', { cwd: root }).filter(
      (file) => !file.includes('__tests__') && !file.endsWith('.test.ts')
    )

    expect(files.length).toBeGreaterThan(100)
    expect(
      files.flatMap((file) => findMessageFields(file, readFileSync(path.join(root, file), 'utf-8')))
    ).toStrictEqual(known)
  })
})
