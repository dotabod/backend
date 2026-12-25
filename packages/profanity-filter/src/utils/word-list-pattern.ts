/**
 * Joins a word list into one pattern and compiles it immediately.
 *
 * V8 compiles a pattern on first use, again when it switches from bytecode to native code on
 * the second use, and separately for Latin-1 and two-byte text. The warm-up runs cover all of
 * these while the module loads, so the first chat message does not wait for them.
 *
 * The pattern is shared between calls, so `flags` excludes `g` and `y`, which keep `lastIndex`.
 */
const compileWordList = function compileWordList(source: string, flags: '' | 'i'): RegExp {
  const pattern = new RegExp(source, flags)
  for (const text of ['warm up', 'warm up', 'прогрев', 'прогрев']) {
    pattern.test(text)
  }
  return pattern
}

/** Matches any of the regex sources between word boundaries, ignoring case. */
export const compileWholeWords = function compileWholeWords(sources: readonly string[]): RegExp {
  return compileWordList(`\\b(?:${[...new Set(sources)].join('|')})\\b`, 'i')
}

/** Matches text that contains any of the literal strings, like `text.includes(literal)`. */
export const compileSubstrings = function compileSubstrings(literals: Iterable<string>): RegExp {
  const sources = [...literals].map((literal) =>
    literal.replaceAll(/[.*+?^${}()|[\]\\]/gu, String.raw`\$&`)
  )
  return compileWordList(sources.join('|'), '')
}
