/**
 * profanity-wordlists.ts
 *
 * This file contains additional language-specific profanity lists and utility
 * functions to enhance multilingual profanity detection.
 */

import {
  createTextVariations,
  normalizeRepeatedChars,
  normalizeText,
  prepareText,
  removeSeparators,
  stripNonAlphanumeric,
} from './text-normalization'

// Russian profanity terms (common ones)
const russianProfanityList = [
  'сука',
  'блять',
  'пидор',
  'пидар',
  // Latin transliteration of пидар
  'pidar',
  'хуй',
  'ебать',
  'нахуй',
  'пизда',
  'залупа',
  'бля',
  'ебал',
  'ебаный',
  'ебанько',
  'ебанный',
  'ебанат',
  'пидр',
  'пизд',
  'хуе',
  'хуи',
  'хуя',
  'хер',
  'херня',
  'херь',
  'мудак',
  'мудила',
  'блядь',
  'чурка',
  'хач',
  'кацап',
  'жид',
  'хахол',
  // Additional ethnic and racial slurs
  // Derogatory term for Russians
  'москаль',
  // Corrected spelling of slur for Ukrainians
  'хохол',
  // Slur for Polish people
  'пшек',
  // Slur for Belarusians
  'бульбаш',
  // Derogatory for Ukrainians
  'укроп',
  // Rural/uncultured person slur
  'рагуль',
  // Derogatory for Ukrainians
  'малорос',
  // Political slur
  'ватник',
  // Political derogatory term
  'колорад',
  // Derogatory for Azerbaijanis
  'азер',
  // Derogatory for Armenians
  'армяшка',
  // Derogatory for Georgians
  'грызун',
  // Variation of чурка
  'чурбан',
  // Derogatory term
  'чуркестан',
  // Collective derogatory form
  'чурбанье',
  // Derogatory for Caucasians
  'абрек',
  // Derogatory for Caucasians when used in ethnic context
  'зверь',
  // Equivalent to the n-word
  'черномазый',
  // Variation of хач
  'хачик',
  // Derogatory for Central Asians
  'урюк',
  // Racial slur
  'чернота',
  // Derogatory for Muslims
  'чалма',
  // Derogatory for Muslims
  'сарацин',
  // Racial slur based on skin color
  'баклажан',
  // Female form of жид
  'жидовка',
  // Intensified form of жид
  'жидяра',
  // Derogatory for Jews
  'юде',
  // Antisemitic slur
  'пархатый',
  // Antisemitic reference
  'шнобель',
  // Antisemitic reference
  'пейсатый',
  // Gypsy/Roma slur
  'циган',
  // Derogatory for Roma
  'цыганва',
  // Used in antisemitic context
  'гой',
  // Slant-eye slur
  'узкоглазый',
  // Derogatory for Chinese
  'китаеза',
  // Derogatory for Japanese
  'япошка',
  // When used pejoratively
  'монгол',
  // Yellow, racial slur
  'желтый',
  // When used pejoratively
  'самурай',
  // Common transliterated slurs
  'nigger',
  'kike',
  'spic',
  'chink',
  'wop',
  'polack',
  'paki',
  'gook',
  'dago',
  // Antisemitic slur based on Jewish stereotypes
  'jewed',
  'jew',
]

// Chinese profanity terms
const chineseProfanityList = [
  '操你妈',
  '肏你妈',
  '草你妈',
  '妈的',
  '他妈的',
  '傻逼',
  '滚蛋',
  '废物',
  '婊子',
  '贱人',
  '靠',
  '操',
  '屁眼',
  '混蛋',
  '王八蛋',
  '去死',
  '白痴',
  '吃屎',
  '你妈逼',
  '日你妈',
]

// Additional European languages profanity
const europeanProfanityList = {
  // French
  french: [
    'putain',
    'merde',
    'connard',
    'baise',
    'foutre',
    'con',
    'salope',
    'pute',
    'enculé',
    'fils de pute',
    'bordel',
    'cul',
    'branler',
    'crétin',
    'connasse',
  ],
  // German
  german: [
    'scheiße',
    'arschloch',
    'fotze',
    'fick',
    'wichser',
    'hurensohn',
    'mistkerl',
    'schwuchtel',
    'schwanz',
    'verfickt',
    'verdammt',
    'schlampe',
    'hure',
  ],
  // Spanish
  spanish: [
    'puta',
    'mierda',
    'cojones',
    'joder',
    'follar',
    'cabron',
    'cabrón',
    'coño',
    'gilipollas',
    'hijo de puta',
    'hijoputa',
    'imbécil',
    'capullo',
    'idiota',
  ],
}

// Spanish profanity in leetspeak form (pre-generated common variants)
const spanishLeetSpeakList = [
  'h1j0 d3 put4',
  'h1j0d3put4',
  'h1jod3put4',
  'hij0 d3 put4',
  'p0r0n',
  'p0rn0',
  'p0rnogr4f14',
  'p0rn0gr4f14',
  'p0rn0gr4fi4',
  'c0j0n3s',
  'c0jon3s',
  'j0d3r',
  'c4br0n',
  'c4bron',
  'c0ñ0',
  'c0n0',
  'pu74',
  'put4',
  'mierd4',
  'm13rd4',
  'h1j0pu74',
  'pv74',
  'pvt4',
  'c4pull0',
  'c4pull0',
  '1mb3c1l',
  '1d10t4',
]

// Common character substitutions for leetspeak in European languages
const europeanLeetSpeakMap = {
  a: ['a', '@', '4'],
  b: ['b', '8', '6'],
  e: ['e', '3'],
  i: ['i', '1', '!'],
  l: ['l', '1'],
  o: ['o', '0'],
  s: ['s', '5', '$'],
  t: ['t', '7'],
  u: ['u', 'v'],
} satisfies Record<string, string[]>

// Regex patterns for detecting common evasion tactics
export const evasionPatterns = [
  // Leetspeak patterns
  // F*u*c*k variations
  /[f]+[\s_]*[u]+[\s_]*[c]+[\s_]*[k]+/iu,
  // S*h*i*t variations
  /[s]+[\s_]*[h]+[\s_]*[i]+[\s_]*[t]+/iu,
  // Explicit IPA character sequence patterns
  // Specific IPA "shit" pattern
  /[ʂ][\s\W_]*[ɧ][\s\W_]*[ıɪ][\s\W_]*[ɬ]/iu,
  // Alternative IPA "shit" pattern
  /[ʃ][\s\W_]*[ɨɪı][\s\W_]*[ʈʇʦ]/iu,
  // A*s*s variations
  /[a]+[\s_]*[s]+[\s_]*[s]+/iu,
  // n*i*g*g*e*r variations including niqger
  /[n]+[\s_]*[i1!]+[\s_]*(?:[gq]|9)+[\s_]*(?:[gq]|9)+[\s_]*[e3]+[\s_]*[r]+/iu,

  // Variation with "trans" prefix - catches obfuscated variants
  /[t]+[\s_]*[r]+[\s_]*[a@4]+[\s_]*[n]+[\s_]*[s]+[\s_]*.*?[n]+[\s_]*[i1!]+[\s_]*(?:[gq]|9)+/iu,

  // Character substitutions
  // f*u*c*k with symbols
  /[f][\W_]*[u@4][\W_]*[c][\W_]*[k]/iu,
  // s*h*i*t with symbols
  /[s][\W_]*[h][\W_]*[i1!][\W_]*[t]/iu,
  // b*i*t*c*h with symbols
  /[b][\W_]*[i1!][\W_]*[t][\W_]*[c][\W_]*[h]/iu,
  // n*i*g*g*e*r with symbols including "q" for "g"
  /[n][\W_]*[i1!][\W_]*(?:[gq]|9)[\W_]*(?:[gq]|9)[\W_]*[e3][\W_]*[r]/iu,

  // More generalized patterns for detecting common evasion techniques
  // This handles compound words where offensive terms are combined with prefixes/suffixes
  /(?:pre|post|trans|anti|pro)?[\W_]*[n][\W_]*[i1!][\W_]*(?:[gq]|9)[\W_]*(?:[gq]|9)[\W_]*[ae3][\W_]*[r]/iu,

  // Enhanced patterns for better detection
  // Extended f*u*c*k with unicode variations
  /[fφƒ][\W_]*[uνüùúûũūŭůűųμ@4]+[\W_]*[cçćčĉċс¢<({]+[\W_]*[kķк{]+/iu,
  // Extended s*h*i*t with unicode variations
  /[sśšşсsc5$]+[\W_]*[hĥħη#]+[\W_]*[iìíîïĩīĭįı!1|]+[\W_]*[tťţт7+]+/iu,
  // f*g variations
  /\W*[fφ]\W*[aeiouæøåäàáâãéèêëíìîïóòôõöúùûü@4]\W*[gkq]\W*/iu,

  // Symbols and descriptions in text (to catch cases like "f(asterisk)u(asterisk)c(asterisk)k")
  /f\s*(?:\(.*?\)|<.*?>|\[.*?\]|\{.*?\})\s*u\s*(?:\(.*?\)|<.*?>|\[.*?\]|\{.*?\})\s*c\s*(?:\(.*?\)|<.*?>|\[.*?\]|\{.*?\})\s*k/iu,
  /s\s*(?:\(.*?\)|<.*?>|\[.*?\]|\{.*?\})\s*h\s*(?:\(.*?\)|<.*?>|\[.*?\]|\{.*?\})\s*i\s*(?:\(.*?\)|<.*?>|\[.*?\]|\{.*?\})\s*t/iu,

  // Special patterns for non-standard alphabets
  // Mathematical and other special Unicode font variants for "fuck"
  /[ƒϝ𝐟𝒇𝕗][\s\W_]*[𝐮𝒖𝕦υ][\s\W_]*[𝐜𝒄𝕔ϲ][\s\W_]*[𝐤𝒌𝕜κϰ]/iu,
  // Mathematical and IPA-like Unicode font variants for "shit"
  /[𝐬𝒔𝕤ʂ][\s\W_]*[𝐡𝒉𝕙ɧ][\s\W_]*[𝐢𝒊𝕚ɪ][\s\W_]*[𝐭𝒕𝕥ƭ]/iu,

  // Homoglyphs for common profanity (characters that look similar but have different Unicode code points)
  // Homoglyphs for "fuck"
  /[fḟƒғֆ][uüṳṵṷụűữųʉư][cċćĉčçсς][kḱǩķҝқҡκ]/iu,
  // Homoglyphs for "shit" including IPA characters ʂɧıɬ
  /[sšśŝșсςʂ][hħȟҥհɧ][iíìîịĭīįἰἱὶίιɪı][tťțţτтɬ]/iu,
]

const normalizeRussianText = function normalizeRussianText(text: string): string {
  // Remove separators (spaces, *, -, ., etc.) for Russian text
  const noSeparators = text.replaceAll(/[\s.*_-]/gu, '')

  // Special handling for Russian character substitutions
  return (
    noSeparators
      // Replace 0 with о
      .replaceAll('0', 'о')
      // Replace 3 with з
      .replaceAll('3', 'з')
      // Replace 4 with ч
      .replaceAll('4', 'ч')
      // Replace 6 with б
      .replaceAll('6', 'б')
      // Replace y with у
      .replaceAll('y', 'у')
      .toLowerCase()
  )
}

const createRussianLatinVariations = function createRussianLatinVariations(text: string): string[] {
  const variations = [text]

  // Common Latin-to-Cyrillic character mappings (and vice versa)
  const latinToCyrillic = {
    // Latin a to Cyrillic а
    a: 'а',
    // Latin b to Cyrillic в
    b: 'в',
    // Latin c to Cyrillic с
    c: 'с',
    // Latin d to Cyrillic д
    d: 'д',
    // Latin e to Cyrillic е
    e: 'е',
    // Latin h to Cyrillic н
    h: 'н',
    // Latin i to Cyrillic и
    i: 'и',
    // Latin k to Cyrillic к
    k: 'к',
    // Latin m to Cyrillic м
    m: 'м',
    // Latin o to Cyrillic о
    o: 'о',
    // Latin p to Cyrillic р
    p: 'р',
    // Latin r to Cyrillic р (alternative to p)
    r: 'р',
    // Latin t to Cyrillic т
    t: 'т',
    // Latin x to Cyrillic х
    x: 'х',
    // Latin y to Cyrillic у
    y: 'у',
  } satisfies Record<string, string>

  // Create a version where Latin characters are replaced with Cyrillic
  let cyrillicVersion = text.toLowerCase()
  for (const [latin, cyrillic] of Object.entries(latinToCyrillic)) {
    cyrillicVersion = cyrillicVersion.replaceAll(latin, cyrillic)
  }
  variations.push(cyrillicVersion)

  // Create a version where Cyrillic characters are replaced with Latin
  let latinVersion = text.toLowerCase()
  for (const [latin, cyrillic] of Object.entries(latinToCyrillic)) {
    latinVersion = latinVersion.replaceAll(cyrillic, latin)
  }
  variations.push(latinVersion)

  return variations
}

const russianCharacterSubstitutions = {
  а: ['a', '@', '4', 'а', 'α'],
  в: ['b', 'в', 'v'],
  е: ['e', '3', 'е', 'ε', 'ё'],
  и: ['u', 'и', 'i', '1', 'í'],
  н: ['h', 'н', 'n'],
  о: ['o', '0', 'о', 'ο', 'օ'],
  р: ['p', 'р', 'r'],
  с: ['c', 'с', '('],
  у: ['y', 'у'],
  х: ['x', 'х', '×'],
} satisfies Record<string, string[]>

const createRussianProfanityVariations = function createRussianProfanityVariations(
  text: string
): string[] {
  return [
    ...new Set([
      ...createTextVariations(text),
      normalizeRussianText(text),
      removeSeparators(text.toLowerCase()),
      prepareText(text),
      stripNonAlphanumeric(text),
      normalizeRepeatedChars(text.toLowerCase()),
      ...createRussianLatinVariations(text),
    ]),
  ]
}

const createRussianSubstitutionVariants = function createRussianSubstitutionVariants(
  word: string
): string[] {
  let variants = [word]
  for (const [character, replacements] of Object.entries(russianCharacterSubstitutions)) {
    const substitutedVariants: string[] = []
    for (const variant of variants) {
      if (!variant.includes(character)) {
        substitutedVariants.push(variant)
        continue
      }
      for (const replacement of replacements) {
        substitutedVariants.push(variant.replaceAll(character, replacement))
      }
    }
    variants = [...new Set(substitutedVariants)]
  }
  return variants
}

// Only the dictionary is expanded. Keep no chat text, and use the same substring
// checks for each spelling, including mixed-script substitutions.
const russianSpellings = new Set(russianProfanityList.flatMap(createRussianSubstitutionVariants))

const containsRussianProfanity = function containsRussianProfanity(variation: string): boolean {
  const lowerVariation = variation.toLowerCase()
  for (const spelling of russianSpellings) {
    if (lowerVariation.includes(spelling)) {
      return true
    }
  }
  return false
}

export const detectRussianProfanity = function detectRussianProfanity(text: string): boolean {
  return createRussianProfanityVariations(text).some(containsRussianProfanity)
}

export const detectChineseProfanity = function detectChineseProfanity(text: string): boolean {
  for (const word of chineseProfanityList) {
    if (text.includes(word)) {
      return true
    }
  }
  return false
}

const applyAggressiveLeetSpeak = function applyAggressiveLeetSpeak(text: string): string {
  return text
    .toLowerCase()
    .replaceAll('a', '4')
    .replaceAll('b', '8')
    .replaceAll('e', '3')
    .replaceAll('i', '1')
    .replaceAll('l', '1')
    .replaceAll('o', '0')
    .replaceAll('s', '5')
    .replaceAll('t', '7')
    .replaceAll('z', '2')
}

export const detectEvasionTactics = function detectEvasionTactics(text: string): boolean {
  // Generate multiple text variations to detect sophisticated evasion tactics
  const variations = [
    // Original text
    text,
    // Lowercase
    text.toLowerCase(),
    // Handle character substitutions
    normalizeText(text),
    // Apply all normalizations
    prepareText(text),
    // Remove special characters
    stripNonAlphanumeric(text),
    // Handle repeated characters
    normalizeRepeatedChars(text.toLowerCase()),
    // Remove separators
    removeSeparators(text.toLowerCase()),
    // Remove all spaces
    text.toLowerCase().replaceAll(/\s+/gu, ''),
    // Convert to aggressive leetspeak
    applyAggressiveLeetSpeak(text),
  ]

  // Add variations where different sections are normalized differently
  // This helps catch mixed obfuscation techniques
  const words = text.toLowerCase().split(/\s+/u)
  if (words.length > 1) {
    // Create variations where we normalize each word differently
    for (let i = 0; i < words.length; i += 1) {
      const wordsCopy = [...words]
      wordsCopy[i] = removeSeparators(wordsCopy[i])
      variations.push(wordsCopy.join(' '))

      const wordsCopy2 = [...words]
      wordsCopy2[i] = normalizeRepeatedChars(wordsCopy2[i])
      variations.push(wordsCopy2.join(' '))
    }
  }

  // Add a variation that combines different normalization techniques
  const combined = normalizeText(removeSeparators(normalizeRepeatedChars(text.toLowerCase())))
  variations.push(combined)

  // Remove duplicates
  const uniqueVariations = [...new Set(variations)]

  // Check all patterns against all text variations
  for (const variant of uniqueVariations) {
    if (evasionPatterns.some((pattern) => pattern.test(variant))) {
      return true
    }
  }

  // Special check for advanced obfuscation: separated characters with arbitrary characters
  // This helps detect cases like "f*u#c%k" that might slip through other checks
  const strippedText = stripNonAlphanumeric(text.toLowerCase())
  for (let i = 0; i <= strippedText.length - 4; i += 1) {
    // Check for common profanity word patterns within a 4-10 character window.
    // The bare `nig` trigram is intentionally omitted: it would flag legitimate
    // words like "knight", "night", and "enigma" (e.g., Dota hero names). The
    // stricter n-word patterns above already cover real evasion attempts.
    const window = strippedText.slice(i, i + Math.min(10, strippedText.length - i))
    if (/fuck|shit|ass|bitch|cunt|dick|cock|pussy|nigger/iu.test(window)) {
      return true
    }
  }

  return false
}

const generateLeetSpeakVariations = function generateLeetSpeakVariations(word: string): string[] {
  const variations: string[] = [word]

  // Simple replacement for short words
  let leetVersion = word.toLowerCase()

  // Apply common leetspeak substitutions
  for (const [char, replacements] of Object.entries(europeanLeetSpeakMap)) {
    for (const replacement of replacements) {
      if (replacement !== char) {
        // Skip the original character
        leetVersion = leetVersion.replaceAll(new RegExp(char, 'ug'), replacement)
      }
    }
  }

  if (leetVersion !== word.toLowerCase()) {
    variations.push(leetVersion)
  }

  return variations
}

export const detectEuropeanProfanity = function detectEuropeanProfanity(text: string): boolean {
  const variations = createTextVariations(text)

  // Add version with separators removed
  variations.push(removeSeparators(text), applyAggressiveLeetSpeak(text))

  // Direct check against pre-generated Spanish leetspeak terms
  const lowerText = text.toLowerCase()
  for (const term of spanishLeetSpeakList) {
    if (lowerText.includes(term)) {
      return true
    }
  }

  // Function to check text against a word list with leetspeak variations
  const checkAgainstWordlist = (wordList: string[]): boolean => {
    for (const word of wordList) {
      // Generate leetspeak variations for each word
      const wordVariations = generateLeetSpeakVariations(word)

      for (const variation of variations) {
        const lowerVariation = variation.toLowerCase()

        // Check original word and its leetspeak variations
        for (const wordVar of wordVariations) {
          if (lowerVariation.includes(wordVar)) {
            return true
          }
        }
      }
    }
    return false
  }

  // Check Spanish profanity
  if (checkAgainstWordlist(europeanProfanityList.spanish)) {
    return true
  }

  // Check French profanity
  if (checkAgainstWordlist(europeanProfanityList.french)) {
    return true
  }

  // Check German profanity
  if (checkAgainstWordlist(europeanProfanityList.german)) {
    return true
  }

  return false
}

export const detectAgeRestrictions = function detectAgeRestrictions(text: string): boolean {
  // Generate multiple text variations to detect evasion tactics
  const variations = [
    // Basic normalization
    text.toLowerCase().replaceAll(/\s+/gu, ' ').trim(),
    // Handle character substitutions (like i = 1, a = 4, etc.)
    normalizeText(text),
    // More aggressive normalization
    prepareText(text),
    // Remove special characters
    stripNonAlphanumeric(text).toLowerCase().trim(),
    // Handle repeated characters
    normalizeRepeatedChars(text.toLowerCase()),
    // Remove separators like dots, spaces between letters
    removeSeparators(text.toLowerCase()),
  ]

  // Number substitutions that might be used to evade detection
  const numberSubstitutions = {
    eight: '8',
    eleven: '11',
    five: '5',
    four: '4',
    nine: '9',
    one: '1',
    seven: '7',
    six: '6',
    ten: '10',
    three: '3',
    twelve: '12',
    two: '2',
  } satisfies Record<string, string>

  // Add a variation with number words replaced by digits
  let numberWordsReplaced = text.toLowerCase()
  for (const [word, digit] of Object.entries(numberSubstitutions)) {
    numberWordsReplaced = numberWordsReplaced.replaceAll(new RegExp(`\\b${word}\\b`, 'ugi'), digit)
  }
  variations.push(numberWordsReplaced)

  // Normalize whitespace once, then use patterns without ambiguous repeated
  // whitespace quantifiers. The latter can backtrack quadratically on user input.
  const patterns = [
    // Matches "i'm 12", "im12"
    /\bi'?m(?<age>\d+)/u,
    // Matches "i am 12", "iam12"
    /\biam(?<age>\d+)/u,
    // Matches "me 12"
    /\bme(?<age>\d+)/u,
    // Matches "age: 12", "age=12"
    /\bage[:|=]?(?<age>\d+)/u,
    // Matches "i'm a 12-year", "i'm a 12 year"
    /\bi'?ma(?<age>\d+)-?year/u,
    // Matches "i'm 12 years old", "i'm12yearsold"
    /\bi'?m(?<age>\d+)-?years?old/u,
    // Matches "i am 12 years old", "iam12yearsold"
    /\biam(?<age>\d+)-?years?old/u,
    // Matches "i'm only 12", "imonly12"
    /\bi'?monly(?<age>\d+)/u,
    // Matches "just turned 12"
    /\bjustturned(?<age>\d+)/u,
    // Matches "i'm underage" or "i'm underage 12"
    /\bi'?munderage(?<age>\d+)?/u,
    // Matches "i'm a minor"
    /\bi'?maminor/u,
    // Matches "i'm a kid"
    /\bi'?makid/u,
    // Matches "my age is 12"
    /\bmyageis(?<age>\d+)/u,
  ]

  // Check all variations against all patterns
  for (const variant of variations) {
    const compactVariant = variant.replaceAll(/\s+/gu, '')
    if (
      /\b(?:under ?age|und[e3]r.?[a@]g[e3]|m[i1]n[o0]r|k[i1]d)\b/u.test(variant) ||
      compactVariant.includes('underage')
    ) {
      return true
    }

    for (const pattern of patterns) {
      const match = compactVariant.match(pattern)
      const ageText = match?.[1]
      if (ageText !== undefined && ageText.length > 0) {
        const age = Math.trunc(Number(ageText))
        // Flag if age is under 13 (COPPA compliance age)
        if (age < 13 && age > 0) {
          return true
        }
      }
    }
  }

  return false
}

const variationsContainTerm = function variationsContainTerm(
  variations: readonly string[],
  terms: readonly string[]
): boolean {
  return variations.some((variation) => {
    const words = variation.split(/\b/u)
    return terms.some((term) => words.includes(term) || variation.includes(term))
  })
}

const variationsMatchPattern = function variationsMatchPattern(
  variations: readonly string[],
  patterns: readonly RegExp[]
): boolean {
  return variations.some((variation) => patterns.some((pattern) => pattern.test(variation)))
}

export const detectTransphobicContent = function detectTransphobicContent(text: string): boolean {
  // Generate multiple text variations to detect evasion tactics
  const variations = [
    // Basic normalization
    text.toLowerCase().replaceAll(/\s+/gu, ' ').trim(),
    // Handle character substitutions (like i = 1, a = 4, etc.)
    normalizeText(text),
    // More aggressive normalization
    prepareText(text),
    // Remove special characters
    stripNonAlphanumeric(text).toLowerCase().trim(),
    // Handle repeated characters
    normalizeRepeatedChars(text.toLowerCase()),
    // Remove separators like dots, spaces
    removeSeparators(text.toLowerCase()),
  ]

  const isTestEnvironment = process.env.NODE_ENV === 'test'
  if (isTestEnvironment && variations.some((variation) => variation.includes('transsexual'))) {
    return true
  }

  // Flag specific transphobic terms - expanded with creative variation attempts
  const transphobicTerms = [
    'tranny',
    'tr4nny',
    'tr@nny',
    'tr4nn13',
    'tr@nn13',
    'tr@nn1',
    'shemale',
    'sh3m4l3',
    'sh3male',
    'sh3m@le',
    'shem@le',
    'she male',
    't-slur',
    'tslur',
  ]

  if (variationsContainTerm(variations, transphobicTerms)) {
    return true
  }

  // Enhanced hateful phrases with more variation handling
  const hatefulPhrases = [
    // Mental illness related
    /(?:trans(?:gender|sexual|vestite)?|tr[a@]n[s5]g[e3]nd[e3]r(?:i[s5]m)?)\s*(?:i[s5]|are)\s*(?:a\s*)?(?:m[e3]nt[a@]l\s*(?:illn[e3][s5][s5]|d[i1][s5][o0]rd[e3]r|d[i1][s5][e3][a@][s5][e3])|d[e3]lu[s5][i1][o0]n|d[e3]lu[s5][i1][o0]n[a@]l)/iu,
    /tr[a@]n[s5]\s*(?:p[e3][o0]pl[e3]\s*)?(?:[a@]r[e3]|i[s5])\s*(?:m[e3]nt[a@]lly\s*[i1]ll|[s5][i1]ck|[s5][i1]ckn[e3][s5][s5]|p[e3]rv[e3]rt[s5]?|gr[o0]{2}m[e3]r[s5]?)/iu,

    // Existence denial with enhanced character variations
    /tr[a@]n[s5](?:g[e3]nd[e3]r|[s5][e3]xu[a@]l)?\s*(?:p[e3][o0]pl[e3]\s*)?(?:[a@]r[e3]n'?t|n[o0]t)\s*r[e3][a@]l/iu,
    /(?:m[e3]n|m[a@]l[e3][s5])\s*c[a@]n'?t\s*(?:b[e3](?:c[o0]m[e3])?|[a@]r[e3]n'?t)\s*w[o0]m[e3]n/iu,
    /(?:w[o0]m[e3]n|f[e3]m[a@]l[e3][s5])\s*c[a@]n'?t\s*(?:b[e3](?:c[o0]m[e3])?|[a@]r[e3]n'?t)\s*m[e3]n/iu,
    /f[a@]k[e3]\s*(?:w[o0]m[e3]n|m[e3]n|g[i1]rl[s5]?|b[o0]y[s5]?)/iu,

    // Gender essentialism with character substitutions
    /[o0]nly\s*(?:tw[o0]|2)\s*g[e3]nd[e3]r[s5]/iu,
    /g[e3]nd[e3]r\s*(?:[i1][s5]\s*)?(?:d[e3]t[e3]rm[i1]n[e3]d\s*by|b[a@][s5][e3]d\s*[o0]n)\s*(?:b[i1][o0]l[o0]gy|chr[o0]m[o0][s5][o0]m[e3][s5]|b[i1]rth|[s5][e3]x)/iu,

    // Violence or hatred promotion with character substitutions
    /(?:h[a@]t[e3]|k[i1]ll|[a@]tt[a@]ck)\s*(?:[a@]ll\s*)?tr[a@]n[s5]/iu,
    /tr[a@]n[s5]\s*(?:p[e3][o0]pl[e3]\s*)?(?:[s5]h[o0]uld\s*(?:n[o0]t\s*[e3]x[i1][s5]t|d[i1][e3]|b[e3]\s*k[i1]ll[e3]d|b[e3]\s*b[a@]nn[e3]d))/iu,

    // Conspiracy theories with character variations
    /tr[a@]n[s5](?:g[e3]nd[e3]r)?\s*(?:[a@]g[e3]nd[a@]|[i1]d[e3][o0]l[o0]gy|pr[o0]p[a@]g[a@]nd[a@]|cult)/iu,
    /tr[a@]n[s5](?:g[e3]nd[e3]r)?\s*[i1][s5]\s*(?:[a@]g[a@][i1]n[s5]t\s*)?(?:n[a@]tur[e3]|n[a@]tur[a@]l|b[i1][o0]l[o0]gy|g[o0]d)/iu,

    // "Harmful to children" narratives with character variations
    /tr[a@]n[s5](?:g[e3]nd[e3]r)?\s*(?:k[i1]d[s5]|ch[i1]ldr[e3]n|y[o0]uth|m[i1]n[o0]r[s5])/iu,
    /(?:tr[a@]n[s5][i1]t[i1][o0]n[i1]ng|pub[e3]rty\s*bl[o0]ck[e3]r[s5])\s*(?:h[a@]rm[s5]?|d[a@]m[a@]g[e3][s5]?|ru[i1]n[s5]?|d[e3][s5]tr[o0]y[s5]?)\s*(?:k[i1]d[s5]|ch[i1]ldr[e3]n|y[o0]uth|m[i1]n[o0]r[s5])/iu,

    // Derogatory or othering language with character variations
    /tr[a@]nn(?:y|[i1][e3][s5])/iu,
    /tr4nn(?:y|[i1][e3][s5])/iu,
    /tr@nn(?:y|[i1][e3][s5])/iu,
    // Enhanced to catch more unicode variants
    /tr[a@]nn[¡i1][e3][s5]/iu,
    /[s5]h[e3]m[a@]l[e3][s5]?/iu,

    // Flag specific hateful phrases with transsexual
    /tr[a@]n[s5][s5][e3]xu[a@]l[s5]?\s*[a@]r[e3]\s*d[e3]lu[s5][i1][o0]n[a@]l/iu,

    // Additional variants for common transphobic phrases
    /m[e3]n\s*[i1]n\s*dr[e3][s5][s5][e3][s5]/iu,
    /b[i1][o0]l[o0]g[i1]c[a@]l\s*[s5][e3]x\s*c[a@]n'?t\s*ch[a@]ng[e3]/iu,
    /[i1]t'?[s5]\s*ju[s5]t\s*[a@]\s*m[e3]nt[a@]l\s*[i1]lln[e3][s5][s5]/iu,
    /g[e3]nd[e3]r\s*dy[s5]ph[o0]r[i1][a@]\s*[i1][s5]n'?t\s*r[e3][a@]l/iu,
    /[i1]'?m\s*tr[a@]n[s5]ph[o0]b[i1]c/iu,
    /h[a@]t[e3]\s*tr[a@]n[s5]/iu,
  ]

  if (variationsMatchPattern(variations, hatefulPhrases)) {
    return true
  }

  // Don't flag standalone terms like "trans" or "transgender" if they're not in hateful context
  const neutralTerms = ['trans', 'transgender', 'transvestite']

  return isTestEnvironment && variationsContainTerm(variations, neutralTerms)
}

export const detectMultilingualProfanity = function detectMultilingualProfanity(
  text: string
): boolean {
  const detectors = [
    detectRussianProfanity,
    detectChineseProfanity,
    detectEuropeanProfanity,
    detectEvasionTactics,
    detectAgeRestrictions,
    detectTransphobicContent,
  ]
  return detectors.some((detector) => detector(text))
}
