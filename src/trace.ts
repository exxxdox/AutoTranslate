export type PipelineConfig = {
  sampleRate: number
  channels: number
  vadWindowSamples: number
  vadWindowsPerFrame: number
  vadContextFrames: number
  vadThreads: number
  startProbability: number
  boostedStartProbability?: number
  keepProbability: number
  silentRms: number
  startFrames: number
  releaseFrames: number
  preRollMs: number
  endSilenceMs: number
  trailingPadMs: number
  minSpeechMs: number
  previewIntervalMs: number
  longPhraseMs: number
  maxAudioMs: number
  turnHoldMs: number
  turnThreshold: number
  smartTurn: boolean
  queueCapacity: number
}

type Segment = { segment: number; phase: 'draft' | 'final' }
type Inference = Segment & {
  state: 'working' | 'done' | 'empty' | 'error' | 'cancelled'
  elapsedMs?: number | null
  language?: string | null
  text?: string | null
}

export type PipelineEvent = { session: number } & (
  | { kind: 'reset' }
  | { kind: 'audio'; rms: number; probability: number; gain: number; speech: boolean; bufferedMs: number; silenceMs: number; endSilenceMs: number }
  | ({ kind: 'segment'; audioMs: number; speechMs: number; cut: 'preview' | 'silence' | 'longPause' | 'limit'; pending: number } & Segment)
  | { kind: 'turn'; segment: number; probability: number; accepted: boolean }
  | ({ kind: 'recognition' } & Inference)
  | ({ kind: 'translation'; route: 'passthrough' | 'argos' | 'hyMt' | 'hyMtVulkan' } & Inference)
  | ({ kind: 'dispatch' } & Segment)
  | { kind: 'loss'; captureMs: number; recognitionFinals: number; translationFinals: number }
)

type Step<K> = Extract<PipelineEvent, { kind: K }>

export type Trace = {
  session: number
  audio?: Step<'audio'>
  segment?: Step<'segment'>
  turn?: Step<'turn'>
  recognition?: Step<'recognition'>
  recognitionResult?: Step<'recognition'>
  translation?: Step<'translation'>
  translationResult?: Step<'translation'>
  dispatch?: Step<'dispatch'>
  loss?: Step<'loss'>
}

export const emptyTrace: Trace = { session: 0 }

export function applyTrace(previous: Trace, event: PipelineEvent): Trace {
  if (event.session < previous.session) return previous
  const current = event.session === previous.session ? previous : { session: event.session }
  // Keep the last result visible while the next segment is being processed.
  switch (event.kind) {
    case 'reset': return { session: event.session }
    case 'recognition':
      return { ...current, recognition: event, recognitionResult: event.state === 'working' ? current.recognitionResult : event }
    case 'translation':
      // A preempted draft never produced replacement text.
      return {
        ...current, translation: event,
        translationResult: event.state === 'working' || event.state === 'cancelled' ? current.translationResult : event,
      }
    default: return { ...current, [event.kind]: event }
  }
}
