import { Filter } from 'bad-words'
import { detect, langs } from 'curse-filter'
import { describe, expect, test } from 'vitest'

import { badWordsPattern, curseFilterPattern } from '../src/utils/moderation'
import { compileSubstrings, compileWholeWords } from '../src/utils/word-list-pattern'

const badWords = new Filter()

const CLEAN_WORDS =
  'push mid now take tower roshan smoke gank top bot carry support ward buyback enigma knight давай мид быстрее пуш смок рошан gg wp 123 да нет por favor vamos juntos'.split(
    ' '
  )
const CLEAN_LINES = CLEAN_WORDS.flatMap((first) =>
  ['roshan', 'мид', '4k'].map((second) => `${first} ${second}, ${first}!`)
)
const EDGE_CASES = ['', ' ', '...', '(', '[a', String.raw`\b`, 'a|b', 'İıſK', 'ß', '🖕', '_a_']

// Library calls compile their whole list, so the test samples the lists evenly.
const sample = function sample(words: readonly string[], size: number): string[] {
  const step = Math.max(1, Math.floor(words.length / size))
  return words.filter((_, index) => index % step === 0)
}

const inContext = function inContext(word: string): string[] {
  return [word, word.toUpperCase(), `gg ${word}!`, `x${word}y`, `${word}_`]
}

const mismatches = function mismatches(
  corpus: readonly string[],
  expected: (text: string) => boolean,
  actual: (text: string) => boolean
): string[] {
  return corpus.filter((text) => expected(text) !== actual(text))
}

describe('compiled word lists match the libraries', () => {
  // An upgrade that changes how a library matches its words fails here.
  test('bad-words', () => {
    const corpus = [
      ...sample(badWords.list, 150).flatMap(inContext),
      ...badWords.list.filter((word) => /\W/u.test(word)).flatMap(inContext),
      ...CLEAN_LINES,
      ...EDGE_CASES,
    ]
    expect(
      mismatches(
        corpus,
        (text) => badWords.isProfane(text),
        (text) => badWordsPattern.test(text)
      )
    ).toStrictEqual([])
  })

  test('curse-filter', () => {
    const words = [...langs.values()].flat()
    const corpus = [
      ...sample(words, 200).flatMap(inContext),
      // These words are regex sources, so their punctuation is live.
      ...words.filter((word) => /[.*+?^${}()|[\]\\]/u.test(word)).flatMap(inContext),
      ...CLEAN_LINES,
      ...EDGE_CASES,
    ]
    expect(
      mismatches(
        corpus,
        (text) => detect(text),
        (text) => curseFilterPattern.test(text)
      )
    ).toStrictEqual([])
  }, 60_000)
})

describe('word list patterns', () => {
  test('give the same answer on repeated calls', () => {
    const pattern = compileWholeWords(['roshan', 'mid+'])
    expect([1, 2, 3].map(() => pattern.test('go MIDD'))).toStrictEqual([true, true, true])
    expect(pattern.test('midnight')).toBeFalsy()
  })

  test('treat substrings as literal text', () => {
    const pattern = compileSubstrings(['a.b', 'c(', String.raw`d\w`])
    expect(['xa.by', 'c(', String.raw`d\w`].every((text) => pattern.test(text))).toBeTruthy()
    expect(['acb', 'c', 'dd', 'A.B'].some((text) => pattern.test(text))).toBeFalsy()
  })
})
