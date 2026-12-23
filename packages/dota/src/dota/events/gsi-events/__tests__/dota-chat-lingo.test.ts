import { describe, expect, it } from 'vitest'

import { prepareDotaLingo } from '../dota-chat-lingo.js'

describe(prepareDotaLingo, () => {
  it.each([
    ['Хг, не лезь', 'ru', 'хайграунд, не лезь'],
    ['小鱼人开雾', 'zh', 'Slark使用诡计之雾'],
    ['tepea top', 'es', 'usa tp top'],
    ['cade o sup', 'pt', 'cadê o sup'],
  ])('expands %s and names its language', (message, sourceLanguage, text) => {
    expect(prepareDotaLingo(message, 'en-US')).toStrictEqual({ sourceLanguage, text })
  })

  it('replaces whole words only', () => {
    expect(prepareDotaLingo('голова', 'en-US').text).toBe('голова')
  })

  it.each([
    ['го рош', 'ru'],
    ['开雾', 'zh'],
    ['tepea top', 'es'],
    ['nao tenho mana', 'pt-BR'],
  ] as const)('leaves %s alone when the target is already %s', (message, target) => {
    expect(prepareDotaLingo(message, target)).toStrictEqual({ sourceLanguage: null, text: message })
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
