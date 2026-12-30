/// <reference lib="es2023.array" />
import { readFileSync } from 'node:fs'

import type { TargetLanguageCode } from 'deepl-node'
import { data } from 'franc/data.js'
import { expressions } from 'franc/expressions.js'
import { describe, expect, it, vi } from 'vitest'

import cases from '../../../../../../dota-rs/data/translation_cases.json' with { type: 'json' }
import { DOTA_WORDS, toWords } from '../dota-chat-lingo.js'
import { translateChatMessage } from '../translate-chat-message.js'

const LAST_CODE_POINT = 0x10_ff_ff
const TRIGRAMS_PER_LANGUAGE = 300

const readSource = function readSource(name: string): string {
  return readFileSync(new URL(`../${name}.ts`, import.meta.url), 'utf-8')
}
const lingo = readSource('dota-chat-lingo')
const translate = readSource('translate-chat-message')

// The Rust port searches the lists as they are stored, so they are in byte order.
const sorted = function sorted(lines: Iterable<string>): string[] {
  return [...new Set(lines)].toSorted((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)))
}

const wordsInSource = function wordsInSource(source: string, name: string): string[] {
  return sorted(toWords(source.split(`${name} = new Set(\n  toWords(\``)[1]?.split('`')[0] ?? ''))
}

// The entries of a `Map`, with a tab between key and value.
const pairsInSource = function pairsInSource(source: string, name: string): string[] {
  const list = source.split(`const ${name} = new Map`)[1]?.split('\n])')[0] ?? ''
  const hero = /DROW_RANGER = (?<name>'.+')/u.exec(source)?.groups?.name ?? ''
  const pairs = list
    .replaceAll('DROW_RANGER', hero)
    .matchAll(/^ *\[(?<key>'.+'|".+"), (?<value>'.+'|".+")\],$/gmu)
  return Array.from(pairs, ({ groups: { key = '', value = '' } = {} }) =>
    [key, value].map((quoted) => quoted.slice(1, -1)).join('\t')
  )
}

const francCharacters = function francCharacters(): string {
  let characters = ''
  for (let code = 0; code <= LAST_CODE_POINT; code += 1) {
    const character = code >= 0xd8_00 && code <= 0xdf_ff ? '' : String.fromCodePoint(code)
    // Messages with letters of other scripts are translated without asking franc.
    if (!/(?!\p{Script=Latin})\p{L}/u.test(character)) {
      characters += character
    }
  }
  return characters
}

const ranges = function ranges(characters: Iterable<string>): string {
  const found: [number, number][] = []
  for (const character of characters) {
    const code = character.codePointAt(0) ?? 0
    const last = found.at(-1)
    if (last?.[1] === code - 1) {
      last[1] = code
    } else {
      found.push([code, code])
    }
  }
  return found.map(([from, to]) => `${from.toString(16)}-${to.toString(16)}`).join(' ')
}

const scripts = function scripts(): string[] {
  const characters = francCharacters()
  return Object.entries(expressions).map(([name, expression]) =>
    `${name} ${ranges(characters.match(expression) ?? [])}`.trim()
  )
}

const latin = Object.entries(data.Latin ?? {}).map(
  ([language, trigrams]) => [language, trigrams.split('|')] as const
)

// Each trigram with the languages that have it and its rank there, as numbers in base 36.
const trigramRows = function trigramRows(): string[] {
  const rows = new Map<string, string>()
  for (const [language, [, trigrams]] of latin.entries()) {
    for (const [rank, trigram] of trigrams.entries()) {
      const code = (language * TRIGRAMS_PER_LANGUAGE + rank).toString(36).padStart(3, '0')
      rows.set(trigram, (rows.get(trigram) ?? `${trigram}\t`) + code)
    }
  }
  return sorted(rows.values())
}

const targets = pairsInSource(readSource('prepare-chat-message'), 'DEEPL_LANGUAGE_MAP')

const assertTarget: (language: string) => asserts language is TargetLanguageCode =
  function assertTarget(language) {
    expect(targets.map((line) => line.split('\t')[1])).toContain(language)
  }

const sections: [name: string, lines: string[]][] = [
  ['targets', targets],
  ['dota', sorted(DOTA_WORDS)],
  ['english', wordsInSource(translate, 'ENGLISH_WORDS')],
  ['shared', wordsInSource(translate, 'SHARED_WORDS')],
  ['latin-russian', wordsInSource(lingo, 'LATIN_RUSSIAN_WORDS')],
  ['latin-to-cyrillic', pairsInSource(lingo, 'LATIN_TO_CYRILLIC')],
  ['russian-slang', pairsInSource(lingo, 'RUSSIAN_SLANG')],
  ['chinese-slang', pairsInSource(lingo, 'CHINESE_SLANG')],
  ['spanish-slang', pairsInSource(lingo, 'SPANISH_SLANG')],
  ['portuguese-slang', pairsInSource(lingo, 'PORTUGUESE_SLANG')],
  ['scripts', scripts()],
  ['languages', latin.map(([language]) => language)],
  ['trigrams', trigramRows()],
]

describe('chat translation shared with the Rust service', () => {
  // After an upgrade, run this file with `--update` and check the difference.
  it('uses the word lists of this service and the language data of franc', async () => {
    expect(latin.every(([, trigrams]) => trigrams.length === TRIGRAMS_PER_LANGUAGE)).toBeTruthy()
    const text = sections.map(([name, lines]) => `=== ${name}\n${lines.join('\n')}`)
    await expect(`${text.join('\n')}\n`).toMatchFileSnapshot(
      '../../../../../../dota-rs/data/translation.txt'
    )
  })

  it.each(cases)('$message into $target', async ({ message, sent, source, target }) => {
    const translateText = vi
      .fn<Parameters<typeof translateChatMessage>[2]>()
      .mockResolvedValue({ text: 'translated' })
    const request = { heroNames: [], message, recentMessages: [] }
    assertTarget(target)
    await translateChatMessage(request, target, translateText)
    const call = translateText.mock.calls.at(0)
    expect({ sent: call?.[0] ?? null, source: call?.[1] ?? null }).toStrictEqual({ sent, source })
  })
})
