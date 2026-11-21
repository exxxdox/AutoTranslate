export type Subtitle = {
  text: string
  stage: 'final' | 'clear'
  session: number
  segment: number
}

export type SubtitleRoll = { latest: Subtitle; visible: readonly Subtitle[] }

const MAX_VISIBLE_SUBTITLES = 3

export function nextSubtitle(current: Subtitle, incoming: Subtitle): Subtitle {
  // Ignore provisional events from runtimes that predate final-only subtitles.
  if (incoming.stage !== 'final' && incoming.stage !== 'clear') return current
  // Prevent a late reply from putting expired text back in the overlay.
  const order = incoming.session - current.session || incoming.segment - current.segment
  if (order !== 0) return order > 0 ? incoming : current
  return incoming.stage === 'clear' && current.stage === 'final' ? incoming : current
}

export function rollSubtitles(current: SubtitleRoll, incoming: Subtitle): SubtitleRoll {
  const latest = nextSubtitle(current.latest, incoming)
  if (latest === current.latest) return current
  if (latest.stage === 'clear') return { latest, visible: [] }

  const previous = latest.session === current.latest.session ? current.visible : []
  return { latest, visible: [...previous, latest].slice(-MAX_VISIBLE_SUBTITLES) }
}

export function getLocale(choice: string | null, browserLanguage: string): 'zh-CN' | 'en' {
  if (choice === 'en' || choice === 'zh-CN') return choice
  if (choice === 'zh') return 'zh-CN'
  return /^zh(?:-|$)/i.test(browserLanguage) ? 'zh-CN' : 'en'
}

export function formatSpeechLanguages(locale: 'zh-CN' | 'en', detected: string | null, supported: readonly string[]) {
  const names = new Intl.DisplayNames(locale, { type: 'language' })
  function name(code: string): string {
    try {
      return names.of(code) ?? code
    } catch {
      // Whisper codes outside the formatter's repertoire remain visible.
      return code
    }
  }
  return {
    detected: detected ? name(detected) : null,
    supported: new Intl.ListFormat(locale).format(supported.map(name)),
  }
}
