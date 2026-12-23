import { describe, expect, it } from 'vitest'

import { prepareDotaLingo } from '../dota-chat-lingo.js'

describe(prepareDotaLingo, () => {
  it.each([
    ['Хг, не лезь', 'ru', 'хайграунд, не лезь'],
    ['小鱼人开雾', 'zh', 'Slark使用诡计之雾'],
    ['tepea top', 'es', 'usa tp top'],
    ['cade o sup', 'pt', 'cadê o sup'],
    ['grim vozmi rosh', 'ru', 'grim возми rosh'],
  ])('expands %s and names its language', (message, sourceLanguage, text) => {
    expect(prepareDotaLingo(message, 'en-US')).toStrictEqual({ sourceLanguage, text })
  })

  it('replaces whole words only', () => {
    expect(prepareDotaLingo('голова', 'en-US')).toStrictEqual({
      sourceLanguage: 'ru',
      text: 'голова',
    })
  })

  it.each([
    ['го рош', 'ru'],
    ['vozmi rosh', 'ru'],
    ['де вард, є бкб?', 'uk'],
    ['开雾', 'zh'],
    ['ミッド行って', 'ja'],
    ['가자 미드', 'ko'],
    ['tepea top', 'es'],
    ['nao tenho mana', 'pt-BR'],
  ] as const)('returns nothing for %s when the target is already %s', (message, target) => {
    expect(prepareDotaLingo(message, target)).toBeNull()
  })

  it.each(['де вард, є бкб?', 'ミッド行って下さい', 'bitte wards kaufen'])(
    'lets DeepL detect the language of %s',
    (message) => {
      expect(prepareDotaLingo(message, 'en-US')).toStrictEqual({
        sourceLanguage: null,
        text: message,
      })
    }
  )
})
