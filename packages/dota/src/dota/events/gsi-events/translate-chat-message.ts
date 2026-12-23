import type { SourceLanguageCode, TargetLanguageCode } from 'deepl-node'
import { franc } from 'franc'

import { DOTA_WORDS, isLatinRussian, prepareDotaLingo, toWords } from './dota-chat-lingo.js'

// DeepL reads this for word sense and does not translate or bill it. Keep it to
// plain content: `customInstructions` made DeepL invent text ("gg", "push mid").
const DOTA_CONTEXT =
  'Dota 2 match chat. Roshan, Black King Bar (BKB), Smoke of Deceit, Observer Ward, courier, buyback, mid lane, gank, carry, support.'
const RECENT_MESSAGE_LIMIT = 5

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
    his her their them us dont cant just get buy need going guys win kill play played pick
    lane hero fight like call work think wait focus dying thats enemy tower say try help too
    literally always let lets release boy dog stop game about than
  `)
)

// English words other languages share. They say nothing about the language around them.
const SHARED_WORDS = new Set(
  toWords(`
    a all an do has in no on was will ok okay hi hello hey bye pls plz please map min bro wow so
    time come die man even sad free him if im nice
  `)
)

const LAUGHTER = /^(?:(?=.*[hx])[aehx]{3,}|(?=.*х)[авпх]{3,}|k{3,}|[xх][dд]+)$/u

type ChatLanguage = 'english' | 'foreign' | 'none'

const classifyMessage = function classifyMessage(message: string): ChatLanguage {
  const words = toWords(message).filter((word) => !LAUGHTER.test(word) && !/^\d+$/u.test(word))
  // Demo and cheat commands such as "-gold 1000".
  const isCommand = /^-[a-z]/iu.test(message)
  if (isCommand || words.every((word) => DOTA_WORDS.has(word) || SHARED_WORDS.has(word))) {
    return 'none'
  }
  // Any letter outside the Latin script settles it, even in a one-word message.
  if (/(?!\p{Script=Latin})\p{L}/u.test(message) || isLatinRussian(message)) {
    return 'foreign'
  }

  const englishWords = words.filter((word) => ENGLISH_WORDS.has(word)).length
  const hasAccents = /[^\p{ASCII}]/u.test(message)
  if (!hasAccents && englishWords / words.length > 0.3) {
    return 'english'
  }
  const detected = franc(message, { minLength: 3 })
  if (detected === 'und') {
    return 'none'
  }
  return detected === 'eng' || detected === 'sco' ? 'english' : 'foreign'
}

export interface ChatLine {
  playerId: number
  text: string
}

interface ChatTranslationRequest {
  heroNames: string[]
  message: string
  // Earlier messages from the same match, oldest first.
  recentMessages: string[]
}

// Players split one sentence over several lines. Joining them gives DeepL the
// whole sentence and takes one request instead of one per line.
export const mergeChatLines = function mergeChatLines(
  lines: ChatLine[],
  earlierMessages: string[]
): (Omit<ChatTranslationRequest, 'heroNames'> & { playerId: number })[] {
  const messages = new Map<number, string>()
  for (const { playerId, text } of lines) {
    const message = messages.get(playerId)
    messages.set(playerId, message === undefined ? text : `${message} ${text}`)
  }

  const history = [...earlierMessages]
  return [...messages].map(([playerId, message]) => {
    const recentMessages = history.slice(-RECENT_MESSAGE_LIMIT)
    history.push(message)
    return { message, playerId, recentMessages }
  })
}

type TranslateText = (
  text: string,
  sourceLanguage: SourceLanguageCode | null,
  targetLanguage: TargetLanguageCode,
  options: { context: string }
) => Promise<{ text: string }>

// Returns null when there is nothing worth showing.
export const translateChatMessage = async function translateChatMessage(
  { heroNames, message, recentMessages }: ChatTranslationRequest,
  targetLanguage: TargetLanguageCode,
  translateText: TranslateText
): Promise<string | null> {
  const language = classifyMessage(message)
  if (language === 'none' || (language === 'english' && targetLanguage.startsWith('en'))) {
    return null
  }

  const prepared =
    language === 'english'
      ? { sourceLanguage: 'en' as const, text: message }
      : prepareDotaLingo(message, targetLanguage)
  if (prepared === null) {
    return null
  }

  const heroContext = heroNames.length > 0 ? [`Heroes in this match: ${heroNames.join(', ')}.`] : []
  const translation = await translateText(prepared.text, prepared.sourceLanguage, targetLanguage, {
    context: [DOTA_CONTEXT, ...heroContext, ...recentMessages].join('\n'),
  })

  const translatedWords = toWords(translation.text).join(' ')
  return translatedWords === '' || translatedWords === toWords(message).join(' ')
    ? null
    : translation.text
}
