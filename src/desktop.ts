export type Settings = {
  deviceId: string | null
  modelDir: string | null
  fontSize: number
  opacity: number
  position: number
  monitor: string | null
  locale: string | null
}

export type Option = { id: string; name: string }

export type Status = {
  state: 'idle' | 'starting' | 'running' | 'error'
  message: string | null
}

export const defaults: Settings = {
  deviceId: null,
  modelDir: null,
  fontSize: 34,
  opacity: 0.75,
  position: 85,
  monitor: null,
  locale: null,
}

export function setSubtitleStyle(target: HTMLElement, { fontSize, opacity }: Settings) {
  target.style.setProperty('--subtitle-size', `${fontSize}px`)
  target.style.setProperty('--subtitle-opacity', String(opacity))
}
