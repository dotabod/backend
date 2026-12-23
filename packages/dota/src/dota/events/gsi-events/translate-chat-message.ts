import type { SourceLanguageCode, TargetLanguageCode } from 'deepl-node'
import { franc } from 'franc'

import { heroes } from '../../lib/hero-list.js'
import { prepareDotaLingo } from './dota-chat-lingo.js'

// DeepL reads this for word sense and does not translate or bill it. Keep it to
// plain content: `customInstructions` made DeepL invent text ("gg", "push mid").
const DOTA_CONTEXT =
  'Dota 2 match chat. Roshan, Black King Bar (BKB), Smoke of Deceit, Observer Ward, courier, buyback, mid lane, gank, carry, support.'

const toWords = function toWords(text: string): string[] {
  return text.toLowerCase().match(/[\p{L}\p{M}\p{N}]+/gu) ?? []
}

// Words that show a message is English. Leave out anything common in another
// language's chat ("no", "was", "do", "ok"): one hit in three skips the message.
const ENGLISH_WORDS = new Set(
  toWords(`
    the and or but at to for of with by is are were be been being have had does did would could
    should may might must can shall this that these those here there where when why how what who
    which some any every most many much few little not yes good bad big small long short hot cold
    new old high low right wrong true false first last next now then soon later before after up down
    out off over under above below left front back inside outside open close full empty fast slow
    easy hard quick quickly slowly carefully well badly better best worse worst more less least none
    nothing something anything everything everyone someone anyone he she it we you they i my your our
    his her their them us dont cant just get buy need going guys
  `)
)

// Terms used in every language's chat, plus English words other languages share.
// They need no translation alone and say nothing about the language around them.
const UNIVERSAL_WORDS = new Set([
  ...toWords(`
    a all an do has in no on was will ok okay hi hello hey bye pls plz please
    afk b base bb bkb bot carry cd def ez farm feed feeder feeding gank gg ggwp gl glhf go hf jungle
    ks lol map mid miss mmr nice noob noobs offlane push report rosh roshan smoke solo ss stop
    support team top tp ult ulti ward wards wp wtf
  `),
  ...Object.values(heroes).flatMap((hero) =>
    toWords([hero.localized_name, ...hero.alias].join(' '))
  ),
])

const needsTranslation = function needsTranslation(message: string): boolean {
  // Any letter outside the Latin script settles it, even in a one-word message.
  if (/(?!\p{Script=Latin})\p{L}/u.test(message)) {
    return true
  }

  const words = toWords(message)
  if (words.every((word) => UNIVERSAL_WORDS.has(word))) {
    return false
  }

  const englishWords = words.filter((word) => ENGLISH_WORDS.has(word)).length
  const hasAccents = /[^\p{ASCII}]/u.test(message)
  if (!hasAccents && englishWords / words.length > 0.3) {
    return false
  }
  return !['eng', 'sco', 'und'].includes(franc(message, { minLength: 3 }))
}

export interface ChatTranslationRequest {
  message: string
  // Earlier messages from the same match, oldest first.
  recentMessages: string[]
}

type TranslateText = (
  text: string,
  sourceLanguage: SourceLanguageCode | null,
  targetLanguage: TargetLanguageCode,
  options: { context: string }
) => Promise<{ text: string }>

// Returns null when there is nothing worth showing.
export const translateChatMessage = async function translateChatMessage(
  { message, recentMessages }: ChatTranslationRequest,
  targetLanguage: TargetLanguageCode,
  translateText: TranslateText
): Promise<string | null> {
  if (!needsTranslation(message)) {
    return null
  }

  const { sourceLanguage, text } = prepareDotaLingo(message, targetLanguage)
  const translation = await translateText(text, sourceLanguage, targetLanguage, {
    context: [DOTA_CONTEXT, ...recentMessages].join('\n'),
  })

  const translatedWords = toWords(translation.text).join(' ')
  return translatedWords === '' || translatedWords === toWords(message).join(' ')
    ? null
    : translation.text
}
