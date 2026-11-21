export type Settings = {
  deviceId: string | null
  asrModel: 'low' | 'medium' | 'high'
  fontSize: number
  opacity: number
  position: number
  monitor: string | null
  locale: string | null
  acceleration: 'auto' | 'cpu' | 'gpu'
}

export type Option = { id: string; name: string }

export type ModelProgress = { file: string; downloaded: number; total: number }

export type Usage = { memoryMb: number; vramMb: number | null; cpuPercent: number | null }

export type Status = {
  state: 'idle' | 'starting' | 'running' | 'error'
  message: string | null
  backend: 'cpu' | 'gpu' | null
  detectedLanguage: string | null
  supportedLanguages: string[]
}

export type Timing = {
  session: number
  segment: number
  speechMs: number
  segmentationMs: number
  asrQueueMs: number
  asrMs: number
  translationQueueMs: number
  translationMs: number
  dispatchMs: number
  endToDispatchMs: number
}

export const defaults: Settings = {
  deviceId: null,
  asrModel: 'low',
  fontSize: 34,
  opacity: 0.75,
  position: 85,
  monitor: null,
  locale: null,
  acceleration: 'auto',
}

export function setSubtitleStyle(target: HTMLElement, { fontSize, opacity, position }: Settings) {
  // Pass the same subtitle settings to the overlay and the live preview.
  target.style.setProperty('--subtitle-size', `${fontSize}px`)
  target.style.setProperty('--subtitle-opacity', String(opacity))
  target.style.setProperty('--subtitle-position', `${position}%`)
}
