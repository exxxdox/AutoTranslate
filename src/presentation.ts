export type Subtitle = {
  text: string
  stage: 'final' | 'clear'
  session: number
  segment: number
}

export function nextSubtitle(current: Subtitle, incoming: Subtitle): Subtitle {
  // Ignore provisional events from runtimes that predate final-only subtitles.
  if (incoming.stage !== 'final' && incoming.stage !== 'clear') return current
  // Prevent a late reply from putting expired text back in the overlay.
  const order = incoming.session - current.session || incoming.segment - current.segment
  if (order !== 0) return order > 0 ? incoming : current
  return incoming.stage === 'clear' && current.stage === 'final' ? incoming : current
}

export function getLocale(choice: string | null, browserLanguage: string): 'zh-CN' | 'en' {
  if (choice === 'en' || choice === 'zh-CN') return choice
  if (choice === 'zh') return 'zh-CN'
  return /^zh(?:-|$)/i.test(browserLanguage) ? 'zh-CN' : 'en'
}
