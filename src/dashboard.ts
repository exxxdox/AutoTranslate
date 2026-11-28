import { copy, type CopyKey } from './copy.ts'
import type { Settings, Status, Timing, Usage } from './state'
import type { PipelineConfig, PipelineEvent, Trace } from './trace'

const stations = ['capture', 'vadStation', 'smartTurnLive', 'segmentStation', 'asrStation', 'translationStation', 'outputStation'] as const
const timingFields = ['speechMs', 'segmentationMs', 'asrQueueMs', 'asrMs',
  'translationQueueMs', 'translationMs', 'dispatchMs', 'endToDispatchMs'] as const satisfies readonly (keyof Timing)[]
const usageFields = ['cpu', 'memory', 'vram'] as const
const primaryRules = ['vadThresholds', 'silenceCut', 'smartTurnGate', 'minimumAndPreview'] as const
const advancedRules = ['vadFrame', 'vadGate', 'vadRms', 'vadWorker', 'preRollAndPad', 'longAndMax', 'queueLimit'] as const
const metrics = ['signalRms', 'vadGain', 'bufferedAudio', 'liveSilence'] as const
const cutMetrics = ['bufferedAudio', 'cutSpeech', 'queueDepth'] as const
const cuts = { preview: 'cutPreview', silence: 'cutSilence', longPause: 'cutLongPause', limit: 'cutLimit' } as const
const routeNames = { passthrough: 'OpenCC', argos: 'Argos · CPU', hyMt: 'Hy-MT2 · CPU', hyMtVulkan: 'Hy-MT2 · Vulkan' } as const
const stageStates = {
  working: 'stepWorking', done: 'stepDone', empty: 'stepEmpty', error: 'stepError', cancelled: 'stepCancelled',
} as const
const presets = { low: 'asrModelLow', medium: 'asrModelMedium', high: 'asrModelHigh' } as const

type Locale = keyof typeof copy
type Station = typeof stations[number]
type StationView = {
  state: keyof typeof stageStates | 'idle' | 'held'
  label: CopyKey
  detail: string
  note?: string
}

export function dashboardTiming(timing: Timing | null, state: Status['state'], session: number): Timing | null {
  // The last reading stays visible when stopping. A fresh dashboard may have only the native snapshot.
  if (state === 'starting' || (state === 'running' && session !== 0 && timing?.session !== session)) return null
  return timing
}

export function pipelineSteps(locale: Locale, running: boolean, trace: Trace, config: PipelineConfig | null, captureReady: boolean): Record<Station, StationView> {
  const t = copy[locale]
  const number = new Intl.NumberFormat(locale, { maximumFractionDigits: 2 })
  const activeTrace: Trace = running ? trace : { session: trace.session }
  const { audio, turn, segment, recognition, translation, dispatch, loss } = activeTrace
  const waiting = { state: 'idle', label: 'stepWaiting', detail: '—' } as const
  const fragment = (step: { segment: number; phase: 'draft' | 'final' }) =>
    `#${step.segment} ${t[step.phase === 'draft' ? 'draftPhase' : 'finalPhase']}`
  const inference = (step: typeof recognition | typeof translation): StationView =>
    step ? { state: step.state, label: stageStates[step.state], detail: fragment(step) } : waiting
  const format = config ? `${number.format(config.sampleRate / 1000)} kHz · ${config.channels === 1 ? t.mono : config.channels}` : '—'
  const cut = segment ? { state: 'done', label: cuts[segment.cut], detail: fragment(segment) } as const : waiting
  const dropped = (count: number) => `${t.droppedFinals} · ${number.format(count)}`
  return {
    capture: running ? {
      state: captureReady ? 'done' : 'idle', label: captureReady ? 'stepMonitoring' : 'captureWaiting', detail: format,
      ...(loss?.captureMs && { note: `${t.droppedAudio} · ${number.format(loss.captureMs)} ms` }),
    } : { ...waiting, detail: format },
    vadStation: audio ? {
      state: audio.speech ? 'working' : 'idle', label: audio.speech ? 'stepSpeech' : 'stepQuiet',
      detail: `${number.format(audio.probability * 100)}%`,
    } : waiting,
    smartTurnLive: turn ? {
      state: turn.accepted ? 'done' : 'held', label: turn.accepted ? 'turnAccepted' : 'turnHeld',
      detail: `#${turn.segment} · ${number.format(turn.probability * 100)}%`,
    } : waiting,
    // Buffering the next segment does not erase the most recent cut.
    segmentStation: audio?.bufferedMs ? {
      state: 'working', label: 'stepBuffering', detail: `${number.format(audio.bufferedMs)} ms`,
      ...(segment && { note: `${t.lastCut} ${cut.detail}` }),
    } : cut,
    asrStation: { ...inference(recognition), ...(loss?.recognitionFinals && { note: dropped(loss.recognitionFinals) }) },
    translationStation: {
      ...inference(translation),
      note: [translation && routeNames[translation.route], loss?.translationFinals && dropped(loss.translationFinals)]
        .filter(Boolean).join(' · '),
    },
    outputStation: dispatch ? { state: 'done', label: 'stepSent', detail: fragment(dispatch) } : waiting,
  }
}

const ruleMarkup = (rules: readonly CopyKey[]) => `
  <dl class="pipeline-rules grid grid-cols-2 gap-1.5 text-xs">
    ${rules.map(key => `<div><dt class="muted" data-copy="${key}"></dt><dd id="rule-${key}" class="tabular-nums">—</dd></div>`).join('')}
  </dl>`

export const dashboardMarkup = `
  <main id="dashboard-page" class="dashboard grid gap-2.5 pt-2.5" aria-labelledby="dashboard-title" hidden>
    <header class="flex flex-wrap items-center justify-between gap-2 py-1">
      <div class="flex flex-wrap items-baseline gap-x-3 gap-y-1">
        <h2 id="dashboard-title" class="text-xl font-semibold" data-copy="dashboardPage"></h2>
        <p id="trace-status" class="status text-xs"></p>
      </div>
      <div class="flex flex-wrap items-center gap-2">
        <button id="dashboard-toggle" class="button primary" type="button"></button>
        <dl class="dashboard-usage flex flex-wrap gap-1.5 text-xs">
          ${usageFields.map(key => `<div class="flex items-center gap-2">
            <dt class="muted" data-copy="${key}"></dt><dd id="usage-${key}" class="font-semibold tabular-nums">—</dd>
          </div>`).join('')}
        </dl>
      </div>
    </header>
    <section class="section pipeline-panel" aria-labelledby="flow-title">
      <h2 id="flow-title" data-copy="pipelineFlow" class="mb-2"></h2>
      <ol class="pipeline-track" role="list">
        ${stations.map(key => `<li class="pipeline-step" data-station="${key}">
          <h3 data-copy="${key}" class="font-semibold"></h3>
          <p class="station-state text-xs"></p>
          <p class="station-value font-semibold tabular-nums"></p>
          <p class="station-note muted text-xs" hidden></p>
        </li>`).join('')}
      </ol>
    </section>
    <div class="dashboard-detail">
      <section class="section dashboard-vad grid content-start gap-2" aria-labelledby="vad-title" tabindex="0">
        <h2 id="vad-title" data-copy="vadDetails"></h2>
        <div class="vad-signal">
          <div class="flex justify-between gap-2 text-xs">
            <label for="vad-probability" class="muted" data-copy="speechProbability"></label>
            <span id="vad-probability-value" class="tabular-nums">—</span>
          </div>
          <meter id="vad-probability" class="w-full" min="0" max="1" value="0"></meter>
          <p id="vad-empty" class="muted text-xs" data-copy="noAudioSample"></p>
          <dl id="vad-live" class="vad-metrics grid grid-cols-2 gap-1.5 text-xs sm:grid-cols-4" hidden>
            ${metrics.map(key => `<div><dt class="muted" data-copy="${key}"></dt><dd id="vad-${key}" class="font-semibold tabular-nums"></dd></div>`).join('')}
          </dl>
        </div>
        <h3 class="text-xs font-semibold" data-copy="pipelineParameters"></h3>
        ${ruleMarkup(primaryRules)}
        <details class="advanced-rules">
          <summary class="text-xs" data-copy="advancedParameters"></summary>
          ${ruleMarkup(advancedRules)}
        </details>
      </section>
      <div class="dashboard-results grid content-start gap-2.5">
        <section class="section cut-detail" aria-labelledby="cut-title">
          <div class="flex flex-wrap items-baseline justify-between gap-x-2 text-xs">
            <h2 id="cut-title" data-copy="lastCut"></h2>
            <p id="cut-detail" class="tabular-nums"></p>
          </div>
          <dl id="cut-metrics" class="vad-metrics mt-1 grid grid-cols-3 gap-1.5 text-xs" hidden>
            ${cutMetrics.map(key => `<div><dt class="muted" data-copy="${key}"></dt><dd id="cut-${key}" class="font-semibold tabular-nums"></dd></div>`).join('')}
          </dl>
        </section>
        ${(['recognition', 'translation'] as const).map(key => `<section class="section result-panel" aria-labelledby="result-${key}-title">
          <div class="flex flex-wrap items-baseline justify-between gap-x-2 gap-y-1">
            <h2 id="result-${key}-title" data-copy="${key === 'recognition' ? 'sourceResult' : 'translationResult'}"></h2>
            <p id="result-${key}-meta" class="muted text-xs tabular-nums"></p>
          </div>
          <p id="result-${key}-model" class="muted text-xs" hidden></p>
          <div id="result-${key}-text" class="result-text" tabindex="0" role="region" aria-labelledby="result-${key}-title"></div>
        </section>`).join('')}
      </div>
    </div>
    <section class="section timing-section" aria-labelledby="timing-title">
      <div>
        <h2 id="timing-title" data-copy="timing"></h2><p id="timing-segment" class="muted text-xs"></p>
      </div>
      <p id="timing-empty" class="muted text-xs leading-relaxed" data-copy="timingEmpty"></p>
      <dl id="timing" class="grid grid-cols-2 gap-1.5 text-xs sm:grid-cols-8" hidden>
        ${timingFields.map(key => `<div${key === 'endToDispatchMs' ? ' class="timing-total"' : ''}>
          <dt class="muted" data-copy="${key}"></dt>
          <dd class="font-medium tabular-nums" data-timing="${key}"></dd>
        </div>`).join('')}
      </dl>
    </section>
  </main>`

export function bindDashboard(root: HTMLElement) {
  const id = <T extends HTMLElement = HTMLElement>(value: string) => root.querySelector<T>(`#${value}`)!
  const byStation = stations.map(key => {
    const card = root.querySelector<HTMLElement>(`[data-station="${key}"]`)!
    return {
      key, card, state: card.querySelector('.station-state')!, value: card.querySelector('.station-value')!,
      note: card.querySelector<HTMLElement>('.station-note')!,
    }
  })
  const rulesValues = [...primaryRules, ...advancedRules].map(key => [key, id(`rule-${key}`)] as const)
  const vadValues = metrics.map(key => id(`vad-${key}`))
  const cutValues = cutMetrics.map(key => id(`cut-${key}`))
  const timingValues = timingFields.map(key => root.querySelector<HTMLElement>(`[data-timing="${key}"]`)!)
  const usageValues = usageFields.map(key => id(`usage-${key}`))
  const probability = id<HTMLMeterElement>('vad-probability')
  const results = (['recognition', 'translation'] as const).map(key => ({
    key, text: id(`result-${key}-text`), meta: id(`result-${key}-meta`), model: id(`result-${key}-model`),
  }))
  const traceStatus = id('trace-status')
  const toggle = id<HTMLButtonElement>('dashboard-toggle')
  const cutDetail = id('cut-detail')
  const cutReadings = id('cut-metrics')
  const vadLive = id('vad-live')
  const vadEmpty = id('vad-empty')
  const probabilityValue = id('vad-probability-value')
  const timingSegment = id('timing-segment')
  const timingGrid = id('timing')
  const timingEmpty = id('timing-empty')
  const reduceMotion = matchMedia('(prefers-reduced-motion: reduce)')

  function render(
    locale: Locale, settings: Settings, status: Status, statusText: string,
    trace: Trace, config: PipelineConfig | null, timing: Timing | null, usage: Usage | null,
  ) {
    const t = (key: CopyKey) => copy[locale][key]
    const number = new Intl.NumberFormat(locale, { maximumFractionDigits: 4 })
    // The quiet-signal gate uses values below the precision of the other diagnostics.
    const rms = new Intl.NumberFormat(locale, { maximumFractionDigits: 6 })
    const ms = (duration: number) => `${number.format(duration)} ms`
    const fragment = (step: { segment: number; phase: 'draft' | 'final' }) =>
      `${t('fragment')} #${step.segment} · ${t(step.phase === 'draft' ? 'draftPhase' : 'finalPhase')}`
    const { audio, recognitionResult, translationResult } = trace
    const live = status.state === 'running'
    const signal = live ? audio : undefined
    const segment = live ? trace.segment : undefined
    traceStatus.textContent = statusText
    traceStatus.dataset.state = status.state
    const formatUsage = (value: number | null | undefined, unit: string) =>
      value == null ? '—' : `${number.format(value)}${unit}`
    const usageText = [formatUsage(usage?.cpuPercent, '%'), formatUsage(usage?.memoryMb, ' MB'), formatUsage(usage?.vramMb, ' MB')]
    usageValues.forEach((node, index) => { node.textContent = usageText[index] })

    const steps = pipelineSteps(locale, live, trace, config, status.captureReady)
    byStation.forEach(({ key, card, state, value, note }) => {
      const step = steps[key]
      card.dataset.stepState = step.state
      state.textContent = t(step.label)
      value.textContent = step.detail
      note.textContent = step.note ?? (key === 'smartTurnLive' ? t('atPause') : '')
      note.hidden = !note.textContent
    })
    probability.value = signal?.probability ?? 0
    probabilityValue.textContent = signal ? `${number.format(signal.probability * 100)}%` : '—'
    vadLive.hidden = !signal
    vadEmpty.hidden = !!signal
    if (signal) {
      const values = [
        rms.format(signal.rms), `×${number.format(signal.gain)}`, ms(signal.bufferedMs),
        `${number.format(signal.silenceMs)} / ${ms(signal.endSilenceMs)}`,
      ]
      vadValues.forEach((node, index) => { node.textContent = values[index] })
    }
    cutDetail.textContent = segment ? `${fragment(segment)} · ${t(cuts[segment.cut])}` : t('noCut')
    cutReadings.hidden = !segment
    if (segment) {
      const values = [ms(segment.audioMs), ms(segment.speechMs), number.format(segment.pending)]
      cutValues.forEach((node, index) => { node.textContent = values[index] })
    }

    if (config) {
      const frame = config.vadWindowSamples * config.vadWindowsPerFrame
      const start = number.format(config.startProbability * 100)
      const boosted = config.boostedStartProbability
      const onset = boosted === undefined ? start : `${start}–${number.format(boosted * 100)}`
      const parameters = {
        vadThresholds: `${onset}% / ${number.format(config.keepProbability * 100)}%`,
        silenceCut: ms(config.endSilenceMs),
        smartTurnGate: config.smartTurn ? `${ms(config.turnHoldMs)} / ${number.format(config.turnThreshold * 100)}%` : '—',
        minimumAndPreview: `${ms(config.minSpeechMs)} / ${ms(config.previewIntervalMs)}`,
        vadFrame: `${ms(frame / config.sampleRate * 1000)} · ${config.vadWindowsPerFrame} × ${config.vadWindowSamples}`,
        vadGate: `${config.startFrames} / ${config.releaseFrames}`,
        vadRms: rms.format(config.silentRms),
        vadWorker: `${config.vadContextFrames} / ${config.vadThreads}`,
        preRollAndPad: `${ms(config.preRollMs)} / ${ms(config.trailingPadMs)}`,
        longAndMax: `${ms(config.longPhraseMs)} / ${ms(config.maxAudioMs)}`,
        queueLimit: number.format(config.queueCapacity),
      }
      rulesValues.forEach(([key, node]) => { node.textContent = parameters[key] })
    }
    results.forEach(({ key, text, meta, model }) => {
      const result = key === 'recognition' ? recognitionResult : translationResult
      const language = result?.language ? new Intl.DisplayNames(locale, { type: 'language', fallback: 'code' }) : null
      let source = result?.language ?? ''
      if (language && source) {
        try { source = language.of(source) ?? source } catch { /* Keep the worker's language code. */ }
      }
      meta.textContent = result
        ? [fragment(result), source, result.elapsedMs == null ? '' : ms(result.elapsedMs)].filter(Boolean).join(' · ')
        : ''
      // Keep a displayed translation attributed to the route that produced it.
      const route = (translationResult ?? trace.translation)?.route
      model.textContent = key === 'recognition'
        ? [`Qwen3-ASR · ${t(presets[settings.asrModel])}`, status.backend?.toUpperCase()].filter(Boolean).join(' · ')
        : route === 'passthrough' ? t('routeDirect') : route ? routeNames[route] : ''
      model.hidden = !model.textContent
      const message = result?.text || t(result ? stageStates[result.state] : 'noResult')
      if (text.textContent !== message) text.textContent = message
      text.dataset.empty = String(!result?.text)
      text.lang = result?.text ? (key === 'translation' ? 'zh-CN' : result.language ?? locale) : locale
    })
    timingGrid.hidden = timing === null
    timingEmpty.hidden = timing !== null
    timingSegment.textContent = timing ? `${t('fragment')} #${timing.segment}` : ''
    timingValues.forEach((node, index) => { node.textContent = timing ? ms(timing[timingFields[index]]) : '' })
  }

  function pulse(event: PipelineEvent) {
    if (event.kind === 'audio' || event.kind === 'reset' || event.kind === 'loss' || root.hidden || reduceMotion.matches) return
    const station: Record<typeof event.kind, Station> = {
      turn: 'smartTurnLive', segment: 'segmentStation', recognition: 'asrStation',
      translation: 'translationStation', dispatch: 'outputStation',
    }
    const card = byStation.find(({ key }) => key === station[event.kind])!.card
    if (card.getAnimations().some(animation => animation.id === 'pipeline-pulse')) return
    const animation = card.animate([{ boxShadow: '0 0 0 2px #bbc3ffbf' }, { boxShadow: '0 0 0 4px #bbc3ff00' }], 380)
    animation.id = 'pipeline-pulse'
  }

  return { render, pulse, toggle }
}
