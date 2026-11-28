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

export const modelGroups = ['vad', 'smartTurn', 'recognition', 'runtime', 'gpuRuntime', 'liveTranslation', 'finalTranslation'] as const
export type ModelGroup = typeof modelGroups[number]
export type ModelStatus = { ready: boolean; installed: number; total: number }

export function modelDownloadState(model: ModelStatus | undefined, downloading: boolean, failed: boolean) {
  if (downloading) return 'downloading'
  if (failed) return 'model_setup_failed'
  if (!model) return 'modelStatusUnknown'
  if (model.ready) return 'modelInstalled'
  return model.installed > 0 ? 'modelPartial' : 'modelNotInstalled'
}

export function gpuDraftInstallNotice(
  acceleration: Settings['acceleration'],
  hyMt: ModelStatus | undefined,
  vulkan: ModelStatus | undefined,
) {
  if (acceleration !== 'gpu' || !hyMt || !vulkan) return null
  if (!hyMt.ready && !vulkan.ready) return 'gpuDraftNeedsBoth'
  if (!hyMt.ready) return 'gpuDraftNeedsModel'
  if (!vulkan.ready) return 'gpuDraftNeedsRuntime'
  // Download status only confirms local files; hardware support is verified at runtime.
  return 'gpuDraftFilesReady'
}

export type Usage = { memoryMb: number; vramMb: number | null; cpuPercent: number | null }

export type Status = {
  state: 'idle' | 'starting' | 'running' | 'stopping' | 'error'
  message: string | null
  backend: 'cpu' | 'gpu' | null
  captureReady: boolean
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
