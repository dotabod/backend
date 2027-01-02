import { createInstance } from 'i18next'
import { describe, expect, it } from 'vitest'

import data from '../../../common-rs/data/translations.json' with { type: 'json' }

// The Rust port is tested against the same expected text.
describe('translations shared with the Rust service', () => {
  it('match i18next', async () => {
    const i18n = createInstance()
    await i18n.init({
      fallbackLng: 'en',
      lng: 'en',
      resources: {
        en: { translation: data.resources.en },
        'ru-RU': { translation: data.resources['ru-RU'] },
        'vi-VN': { translation: data.resources['vi-VN'] },
      },
      returnEmptyString: false,
      returnNull: false,
    })
    const actual = data.cases.map(({ key, lng, options }) => i18n.t(key, { ...options, lng }))

    expect(actual).toStrictEqual(data.cases.map(({ expected }) => expected))
  })
})
