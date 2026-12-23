import type { SourceLanguageCode, TargetLanguageCode } from 'deepl-node'

import { heroes } from '../../lib/hero-list.js'

export const toWords = function toWords(text: string): string[] {
  return text.toLowerCase().match(/[\p{L}\p{M}\p{N}]+/gu) ?? []
}

// Dota terms and hero names used as they are in every language's chat.
export const DOTA_WORDS = new Set([
  ...toWords(`
    afk b base bb bkb bot carry cd cores def diff ez farm feed feeder feeding gank gg ggwp gl glhf go
    hf hg jungle ks lol megas mid miss mmr noob noobs nw offlane push report rosh roshan rs smoke
    solo ss support sups team tmt top tp ult ulti ward wards wp wtf xd
  `),
  ...Object.values(heroes).flatMap((hero) =>
    toWords([hero.localized_name, ...hero.alias].join(' '))
  ),
])

const DROW_RANGER = 'Drow Ranger'

// Slang DeepL misreads, spelled out in words it handles. Only add a term after
// checking that DeepL gets it wrong with the context and language we send: most
// lingo (рош, 肉山, 跳刀) is already fine, and extra rewrites make it worse.
const RUSSIAN_SLANG = new Map([
  ['аган', "Aghanim's Scepter"],
  ['аега', 'аегис'],
  ['аегой', 'аегисом'],
  ['аегу', 'аегис'],
  ['акс', 'Axe'],
  ['ам', 'Anti-Mage'],
  ['анлак', 'не повезло'],
  ['бара', 'Spirit Breaker'],
  ['башер', 'Skull Basher'],
  ['бф', 'Battle Fury'],
  ['веник', 'Venomancer'],
  ['вивер', 'Weaver'],
  ['вокер', 'Invoker'],
  ['вокера', 'Invoker'],
  ['вр', 'Windranger'],
  ['гем', 'Gem of True Sight'],
  ['го', 'давай'],
  ['гоу', 'давай'],
  ['гуль', 'Ghoul'],
  ['дасты', 'Dust of Appearance'],
  ['дезоль', 'Desolator'],
  ['дровка', DROW_RANGER],
  ['еул', "Eul's Scepter"],
  ['кура', 'курьер'],
  ['куре', 'курьеру'],
  ['куру', 'курьера'],
  ['лега', 'Legion Commander'],
  ['ливнул', 'вышел из игры'],
  ['ливнула', 'вышла из игры'],
  ['ливнули', 'вышли из игры'],
  ['линка', "Linken's Sphere"],
  ['линку', "Linken's Sphere"],
  ['манту', 'Manta Style'],
  ['мисс', 'пропал'],
  ['мкб', 'Monkey King Bar'],
  ['мом', 'Mask of Madness'],
  ['нага', 'Naga Siren'],
  ['пл', 'Phantom Lancer'],
  ['радик', 'Radiance'],
  ['реп', 'репорт'],
  ['репел', 'Repel'],
  ['са', 'Riki'],
  ['сап', 'саппорт'],
  ['саппы', 'саппорты'],
  ['сапы', 'саппорты'],
  ['сейв', 'помощь'],
  ['сильвер', 'Silver Edge'],
  ['ск', 'Sand King'],
  ['сс', 'пропал'],
  ['сф', 'Shadow Fiend'],
  ['тб', 'Terrorblade'],
  ['торма', 'Tormentor'],
  ['тракса', DROW_RANGER],
  ['фура', "Nature's Prophet"],
  ['хг', 'хайграунд'],
  ['цм', 'Crystal Maiden'],
])

// Chinese has no spaces, so the first match wins: list 小鱼人 before 小鱼.
const CHINESE_SLANG = new Map([
  ['买鸡', '买信使'],
  ['假眼', 'Observer Ward'],
  ['冰女', 'Crystal Maiden'],
  ['剑圣', 'Juggernaut'],
  ['小强', 'Nyx Assassin'],
  ['小牛', 'Earthshaker'],
  ['小鱼人', 'Slark'],
  ['小鱼', 'Slark'],
  ['小黑', DROW_RANGER],
  ['屠夫', 'Pudge'],
  ['开雾', '使用诡计之雾'],
  ['拍拍', 'Ursa'],
  ['敌法', 'Anti-Mage'],
  ['水人', 'Morphling'],
  ['火女', 'Lina'],
  ['火枪', 'Sniper'],
  ['电魂', 'Razor'],
  ['白牛', 'Spirit Breaker'],
  ['真眼', 'Sentry Ward'],
  ['羊刀', 'Scythe of Vyse'],
  ['老鹿', 'Leshrac'],
  ['船长', 'Kunkka'],
  ['蓝猫', 'Storm Spirit'],
  ['蚂蚁', 'Weaver'],
  ['骷髅王', 'Wraith King'],
  ['黑鸟', 'Outworld Destroyer'],
])

const SPANISH_SLANG = new Map([
  ['feedea', 'muere mucho'],
  ['feedeando', 'muriendo mucho'],
  ['feedear', 'morir'],
  ['feedees', 'mueras'],
  ['gankeen', 'hagan gank'],
  ['manco', 'noob'],
  ['mancos', 'noobs'],
  ['pusheen', 'hagan push'],
  ['smokeen', 'usen smoke'],
  ['tepea', 'usa tp'],
  ['tepeen', 'usen tp'],
])

const PORTUGUESE_SLANG = new Map([
  ['bora', 'vamos'],
  ['cade', 'cadê'],
  ['nao', 'não'],
  ['vc', 'você'],
  ['vcs', 'vocês'],
])

const LATIN_SLANG: [SourceLanguageCode, Map<string, string>][] = [
  ['es', SPANISH_SLANG],
  ['pt', PORTUGUESE_SLANG],
]

// Russian typed in Latin letters. List only words other languages do not use:
// "da", "ne", "ya", "eto", "tebe" and "budu" also turn up in Serbian, Czech or Tagalog chat.
const LATIN_RUSSIAN_WORDS = new Set(
  toWords(`
    bratan budet chto davai davay dumayu ebat esche eshe esli etot horosho igraem igraet kogda
    konechno krasava legko luchshe lutshe menya nahui nahuy nichego ochen pochemu poigrat ponyal
    posmotri posmotrim privet ruinit ruinj seichas seychas smotri spasibo tebya togda tolko tozhe
    ubjem voobshe vozmi zachem
  `)
)

const LATIN_TO_CYRILLIC = new Map([
  ["'", 'ь'],
  ['a', 'а'],
  ['b', 'б'],
  ['c', 'ц'],
  ['ch', 'ч'],
  ['d', 'д'],
  ['e', 'е'],
  ['f', 'ф'],
  ['g', 'г'],
  ['h', 'х'],
  ['i', 'и'],
  ['j', 'й'],
  ['ja', 'я'],
  ['ju', 'ю'],
  ['k', 'к'],
  ['kh', 'х'],
  ['l', 'л'],
  ['m', 'м'],
  ['n', 'н'],
  ['o', 'о'],
  ['p', 'п'],
  ['q', 'к'],
  ['r', 'р'],
  ['s', 'с'],
  ['sch', 'щ'],
  ['sh', 'ш'],
  ['shch', 'щ'],
  ['t', 'т'],
  ['ts', 'ц'],
  ['u', 'у'],
  ['v', 'в'],
  ['w', 'в'],
  ['x', 'х'],
  ['y', 'ы'],
  ['ya', 'я'],
  ['yo', 'ё'],
  ['yu', 'ю'],
  ['z', 'з'],
  ['zh', 'ж'],
])

export const isLatinRussian = function isLatinRussian(message: string): boolean {
  return toWords(message).some((word) => LATIN_RUSSIAN_WORDS.has(word))
}

const LATIN_LETTERS = /shch|sch|sh|ch|zh|kh|ya|yu|yo|ju|ja|ts|[a-z']/gu

const wordToCyrillic = function wordToCyrillic(word: string): string {
  return DOTA_WORDS.has(word)
    ? word
    : word.replaceAll(LATIN_LETTERS, (letters) => LATIN_TO_CYRILLIC.get(letters) ?? letters)
}

const toCyrillic = function toCyrillic(message: string): string {
  return message.toLowerCase().replaceAll(/[a-z']+/gu, (word) => wordToCyrillic(word))
}

const WORD = /[\p{L}\p{M}\p{N}]+/gu
const CHINESE_TERMS = new RegExp([...CHINESE_SLANG.keys()].join('|'), 'gu')
// Ukrainian, Belarusian, Serbian, Macedonian and Kazakh letters.
const NON_RUSSIAN_CYRILLIC = /[іїєґўјљњћђџѓќѕәғқңөұүһ]/iu

const expandWords = function expandWords(message: string, slang: Map<string, string>): string {
  return message.replaceAll(WORD, (word) => slang.get(word.toLowerCase()) ?? word)
}

interface PreparedLingo {
  // Null lets DeepL detect the language.
  sourceLanguage: SourceLanguageCode | null
  text: string
}

const SCRIPT_TARGETS: [string, RegExp][] = [
  ['el', /\p{Script=Greek}/u],
  ['ja', /[\p{Script=Hiragana}\p{Script=Katakana}]/u],
  ['ko', /\p{Script=Hangul}/u],
  ['uk', /[іїєґ]/iu],
]

// DeepL guesses Bulgarian, Kyrgyz or Japanese for two-word Russian and Chinese
// messages, so name the language when the script or the slang gives it away.
// Returns null for text already in the target language: DeepL bills for it anyway.
export const prepareDotaLingo = function prepareDotaLingo(
  message: string,
  targetLanguage: TargetLanguageCode
): PreparedLingo | null {
  if (
    SCRIPT_TARGETS.some(([target, script]) => target === targetLanguage && script.test(message))
  ) {
    return null
  }

  if (/\p{Script=Cyrillic}/u.test(message)) {
    if (NON_RUSSIAN_CYRILLIC.test(message)) {
      return { sourceLanguage: null, text: message }
    }
    return targetLanguage === 'ru'
      ? null
      : { sourceLanguage: 'ru', text: expandWords(message, RUSSIAN_SLANG) }
  }

  if (/\p{Script=Han}/u.test(message)) {
    if (/[\p{Script=Hiragana}\p{Script=Katakana}]/u.test(message)) {
      return { sourceLanguage: null, text: message }
    }
    if (targetLanguage.startsWith('zh')) {
      return null
    }
    const text = message.replaceAll(CHINESE_TERMS, (term) => CHINESE_SLANG.get(term) ?? term)
    return { sourceLanguage: 'zh', text }
  }

  if (isLatinRussian(message)) {
    return targetLanguage === 'ru'
      ? null
      : { sourceLanguage: 'ru', text: expandWords(toCyrillic(message), RUSSIAN_SLANG) }
  }

  for (const [language, slang] of LATIN_SLANG) {
    const text = expandWords(message, slang)
    if (text !== message) {
      return targetLanguage.startsWith(language) ? null : { sourceLanguage: language, text }
    }
  }
  return { sourceLanguage: null, text: message }
}
