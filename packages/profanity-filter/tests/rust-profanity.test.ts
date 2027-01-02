/// <reference lib="es2023.array" />
import { readFileSync } from 'node:fs'

import { profaneWords } from '@2toad/profanity'
import axios from 'axios'
import { Filter } from 'bad-words'
import { langs } from 'curse-filter'
import leoProfanity from 'leo-profanity'
import naughtyWords from 'naughty-words'
import { englishDataset, englishRecommendedBlacklistMatcherTransformers } from 'obscenity'
import profanityUtilWords from 'profanity-util/lib/swearwords.json' with { type: 'json' }
import { flatWords } from 'russian-bad-words'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import washWords from 'washyourmouthoutwithsoap/data/build.json' with { type: 'json' }

import cases from '../../dota-rs/data/profanity_cases.json' with { type: 'json' }
import { moderateText } from '../src/utils/moderation'
import { evasionPatterns } from '../src/utils/profanity-wordlists'
import { normalizeText } from '../src/utils/text-normalization'

const LAST_CODE_POINT = 0x10_ff_ff
const REGEX_SYNTAX = /[.*+?^${}()|[\]\\]/u
// What `.` matches without the flag `u`: one UTF-16 unit that does not end a line.
const ANY_UNIT = String.raw`[^\n\r\u{2028}\u{2029}\u{10000}-\u{10FFFF}]`

const readSource = function readSource(name: string): string {
  return readFileSync(new URL(`../src/utils/${name}.ts`, import.meta.url), 'utf-8')
}
const source = readSource('profanity-wordlists')

// The Rust port searches the lists as they are stored, so they are in byte order.
const sorted = function sorted(words: Iterable<string>): string[] {
  return [...new Set(words)].toSorted((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)))
}

// Without words that contain another one, because the shorter one already matches.
const shortest = function shortest(words: Iterable<string>): string[] {
  const unique = sorted(words)
  return unique.filter((word) => !unique.some((other) => other !== word && word.includes(other)))
}

// How a pattern with the flag `i`, but without `u`, compares characters.
const ignoreCase = function ignoreCase(text: string): string {
  return Array.from(text, (character) => {
    const upper = character.toUpperCase()
    const becomesAscii = character > '\u007F' && upper <= '\u007F'
    return character.length > 1 || upper.length !== 1 || becomesAscii ? character : upper
  }).join('')
}

// One line for each result, followed by the characters that give it.
const characterMap = function characterMap(map: (character: string) => string): string[] {
  const rows = new Map<string, string>()
  for (let code = 0; code <= LAST_CODE_POINT; code += 1) {
    const isSurrogate = code >= 0xd8_00 && code <= 0xdf_ff
    const character = isSurrogate ? '' : String.fromCodePoint(code)
    const result = map(character)
    if (result !== character) {
      rows.set(result, (rows.get(result) ?? result) + character)
    }
  }
  return sorted(rows.values())
}

const obscenityCharacter = function obscenityCharacter(character: string): string {
  let code = character.codePointAt(0)
  // The last one collapses repeated characters.
  for (const transformer of englishRecommendedBlacklistMatcherTransformers.slice(0, -1)) {
    if (code !== undefined && 'transform' in transformer) {
      code = transformer.transform(code)
    }
  }
  const result = code === undefined ? character : String.fromCodePoint(code)
  // The Rust port lowers ASCII letters itself.
  return /^[A-Z]$/u.test(character) && result === character.toLowerCase() ? character : result
}

const normalizedCharacter = function normalizedCharacter(character: string): string {
  // The mark at the start switches the replacements on.
  return character === character.toLowerCase() ? normalizeText(`#${character}`).slice(1) : character
}

const obscenityTerms = englishDataset.build()
const obscenityPatterns = obscenityTerms.blacklistedTerms.map(({ pattern }) => {
  const nodes = pattern.nodes.map((node) => {
    const inner = 'childNode' in node ? node.childNode : node
    const text = 'chars' in inner ? String.fromCodePoint(...inner.chars) : '?'
    return 'childNode' in node ? `[${text}]` : text
  })
  const start = pattern.requireWordBoundaryAtStart ? '|' : ''
  return `${start}${nodes.join('')}${pattern.requireWordBoundaryAtEnd ? '|' : ''}`
})

const QUOTED = /^ *'(?<text>.+)',$/gmu
const PATTERN = /^ *\/(?<text>.+)\/i?u,$/gmu

const listInSource = function listInSource(start: string, item: RegExp, code = source): string[] {
  const list = code.split(start)[1]?.split(/^ *\]$/mu)[0] ?? ''
  return Array.from(list.matchAll(item), ({ groups }) => groups?.text ?? '')
}

const naughty = [...naughtyWords.en, ...naughtyWords.ru]
const curseWords = [...langs.values()].flat()
const russianWords = shortest(listInSource('russianProfanityList = [', QUOTED))
// One line for each Cyrillic letter, followed by what may replace it.
const russianLetters = Array.from(
  (source.split('russianCharacterSubstitutions = {')[1]?.split('}')[0] ?? '').matchAll(
    /^ *(?<letter>.): \[(?<others>.+)\],$/gmu
  ),
  ({ groups: { letter = '', others = '' } = {} }) =>
    letter + others.replaceAll(/[', ]/gu, '').replaceAll(letter, '')
)
const whole = sorted(curseWords.filter((word) => !REGEX_SYNTAX.test(word)).map(ignoreCase))

const anywhere = shortest(
  [...flatWords, ...naughty.filter((word) => word.length >= 4)].map((word) => word.toLowerCase())
)

const sections: [name: string, lines: string[]][] = [
  // Matched as whole words in every variation of the text.
  ['whole', whole],
  [
    'whole-patterns',
    sorted(
      curseWords
        .filter((word) => REGEX_SYNTAX.test(word))
        .map((word) => ignoreCase(word).replaceAll('.', () => ANY_UNIT))
    ),
  ],
  // Matched as whole words in the text itself.
  ['original', sorted(new Filter().list.map(ignoreCase)).filter((word) => !whole.includes(word))],
  // Matched as whole words that may also touch an underscore.
  ['underscore', sorted((profaneWords.get('en') ?? []).map(ignoreCase))],
  ['short', sorted(naughty.filter((word) => word.length < 4))],
  // Matched anywhere in the text.
  ['anywhere', anywhere],
  // Compared with the parts between spaces.
  ['tokens', sorted([...washWords.en, ...washWords.ru].filter((word) => !/[\s+]/u.test(word)))],
  ['russian', russianWords],
  ['russian-letters', russianLetters],
  // Matched anywhere once everything but letters, digits and spaces is gone.
  [
    'stripped',
    sorted(
      /\/(?<words>fuck\|.+)\/iu\.test\(window\)/u.exec(source)?.groups?.words?.split('|') ?? []
    ),
  ],
  ['slurs', listInSource('transphobicTerms = [', QUOTED)],
  // Text with one of these is never checked.
  ['safe', listInSource('SAFE_WORDS_WHITELIST = [', QUOTED, readSource('moderation'))],
  ['evasion', evasionPatterns.map((pattern) => pattern.source)],
  ['hateful', listInSource('hatefulPhrases = [', PATTERN)],
  // The other patterns have no age, so they never flag anything.
  ['age', listInSource('patterns = [', PATTERN).filter((pattern) => pattern.includes('<age>'))],
  [
    'underage',
    [/\/(?<pattern>\\b\(\?:under.+)\/u\.test\(variant\)/u.exec(source)?.groups?.pattern ?? ''],
  ],
  ['normalize', characterMap(normalizedCharacter)],
  ['obscenity-characters', characterMap(obscenityCharacter)],
  ['obscenity-patterns', sorted(obscenityPatterns)],
  ['obscenity-allowed', sorted(obscenityTerms.whitelistedTerms ?? [])],
]

describe('profanity filter shared with the Rust service', () => {
  beforeEach(() => {
    // Some words are only flagged in tests.
    vi.stubEnv('NODE_ENV', 'production')
    vi.stubEnv('OPENAI_API_KEY', 'test-key')
  })

  afterEach(() => {
    vi.restoreAllMocks()
    vi.unstubAllEnvs()
  })

  // After an upgrade, run this file with `--update` and check the difference.
  it('uses the word lists of the installed packages', async () => {
    const text = sections.map(([name, lines]) => `=== ${name}\n${lines.join('\n')}`)
    await expect(`${text.join('\n')}\n`).toMatchFileSnapshot('../../dota-rs/data/profanity.txt')
  })

  it('leaves out leo-profanity, because all its words are matched anywhere', () => {
    const words = leoProfanity.list().filter((word) => !word.includes(' '))
    const missed = words.filter((word) => !anywhere.some((part) => word.includes(part)))
    expect(missed).toStrictEqual([])
  })

  it('leaves out profanity-util, because it only counts matches that are numbers', () => {
    expect(profanityUtilWords.filter((word) => Number(word) > 0)).toStrictEqual([])
  })

  it.each(cases)('$verdict: $text', async ({ text, verdict }) => {
    const post = vi.spyOn(axios, 'post').mockResolvedValue({ data: { results: [] } })
    await expect(moderateText(text)).resolves.toBe(verdict === 'flagged' ? '***' : text)
    // OpenAI is only asked about text that the lists do not decide.
    expect(post).toHaveBeenCalledTimes(verdict === 'unknown' ? 1 : 0)
  })
})
