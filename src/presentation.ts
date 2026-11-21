export type Subtitle = {
  text: string
  stage: 'preview' | 'final' | 'clear'
  session: number
  segment: number
}

const stageOrder = { preview: 0, final: 1, clear: 2 }

type SubtitleState = Subtitle & { previewCleared?: true }

export function nextSubtitle(current: SubtitleState, incoming: Subtitle): SubtitleState {
  // Prevent a late reply from putting expired text back in the overlay.
  const order = incoming.session - current.session || incoming.segment - current.segment
  if (order !== 0) return order > 0 ? incoming : current

  // A preview can expire before the full dialogue segment is ready for translation.
  if (incoming.stage === 'clear' && current.stage === 'preview') return { ...incoming, previewCleared: true }
  if (current.previewCleared && incoming.stage === 'final') return incoming
  return stageOrder[incoming.stage] > stageOrder[current.stage] ? incoming : current
}

export function getLocale(choice: string | null, browserLanguage: string): 'zh-CN' | 'en' {
  if (choice === 'en' || choice === 'zh-CN') return choice
  if (choice === 'zh') return 'zh-CN'
  return /^zh(?:-|$)/i.test(browserLanguage) ? 'zh-CN' : 'en'
}
