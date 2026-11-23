import { copy, type CopyKey } from './copy'
import type { Settings, Status, Timing, Usage } from './desktop'
import type { PipelineConfig, PipelineEvent, Trace } from './trace'

const stations = ['capture', 'vadStation', 'segmentStation', 'asrStation', 'translationStation', 'outputStation'] as const
const timingFields = ['speechMs', 'segmentationMs', 'asrQueueMs', 'asrMs',
  'translationQueueMs', 'translationMs', 'dispatchMs', 'endToDispatchMs'] as const satisfies readonly (keyof Timing)[]
const usageFields = ['cpu', 'memory', 'vram'] as const
const rules = ['vadFrame', 'vadThresholds', 'vadGate', 'vadRms', 'vadWorker', 'preRollAndPad', 'silenceCut',
  'minimumAndPreview', 'longAndMax', 'smartTurnGate', 'queueLimit'] as const
const cuts = { preview: 'cutPreview', silence: 'cutSilence', longPause: 'cutLongPause', limit: 'cutLimit' } as const
const routes = { passthrough: 'routeDirect', argos: 'routeArgos', hyMt: 'routeHyMt' } as const
const stageStates = { working: 'stepWorking', done: 'stepDone', empty: 'stepEmpty', error: 'stepError' } as const
const presets = { low: 'asrModelLow', medium: 'asrModelMedium', high: 'asrModelHigh' } as const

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
          <p class="station-value muted text-xs tabular-nums"></p>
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
          <p id="vad-live" class="muted text-xs tabular-nums"></p>
        </div>
        <p id="cut-detail" class="cut-detail text-xs tabular-nums"></p>
        <p class="muted text-xs" data-copy="cutRule"></p>
        <dl class="pipeline-rules text-xs">
          ${rules.map(key => `<div><dt class="muted" data-copy="${key}"></dt><dd id="rule-${key}" class="tabular-nums">—</dd></div>`).join('')}
        </dl>
      </section>
      <div class="dashboard-results grid content-start gap-2.5">
        ${(['recognition', 'translation'] as const).map(key => `<section class="section result-panel" aria-labelledby="result-${key}-title">
          <div class="flex flex-wrap items-baseline justify-between gap-x-2 gap-y-1">
            <h2 id="result-${key}-title" data-copy="${key === 'recognition' ? 'sourceResult' : 'translationResult'}"></h2>
            <p id="result-${key}-meta" class="muted text-xs tabular-nums"></p>
          </div>
          <p id="result-${key}-model" class="muted text-xs"></p>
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
        ${timingFields.map(key => `<div>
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
    return { card, state: card.querySelector('.station-state')!, value: card.querySelector('.station-value')! }
  })
  const rulesValues = rules.map(key => id(`rule-${key}`))
  const timingValues = timingFields.map(key => root.querySelector<HTMLElement>(`[data-timing="${key}"]`)!)
  const usageValues = usageFields.map(key => id(`usage-${key}`))
  const probability = id<HTMLMeterElement>('vad-probability')
  const results = (['recognition', 'translation'] as const).map(key => ({
    key, text: id(`result-${key}-text`), meta: id(`result-${key}-meta`), model: id(`result-${key}-model`),
  }))
  const traceStatus = id('trace-status')
  const toggle = id<HTMLButtonElement>('dashboard-toggle')
  const cutDetail = id('cut-detail')
  const vadLive = id('vad-live')
  const probabilityValue = id('vad-probability-value')
  const timingSegment = id('timing-segment')
  const timingGrid = id('timing')
  const timingEmpty = id('timing-empty')
  const reduceMotion = matchMedia('(prefers-reduced-motion: reduce)')

  function render(
    locale: keyof typeof copy, settings: Settings, status: Status, statusText: string,
    trace: Trace, config: PipelineConfig | null, timing: Timing | null, usage: Usage | null,
  ) {
    const t = (key: CopyKey) => copy[locale][key]
    const number = new Intl.NumberFormat(locale, { maximumFractionDigits: 4 })
    const ms = (duration: number) => `${number.format(duration)} ms`
    const fragment = (step: { segment: number; phase: 'draft' | 'final' }) =>
      `${t('fragment')} #${step.segment} · ${t(step.phase === 'draft' ? 'draftPhase' : 'finalPhase')}`
    const { audio, segment, turn, recognition, recognitionResult, translation, translationResult, dispatch } = trace
    const live = status.state === 'running'
    const signal = live ? audio : undefined
    traceStatus.textContent = statusText
    traceStatus.dataset.state = status.state
    const formatUsage = (value: number | null | undefined, unit: string) =>
      value == null ? '—' : `${number.format(value)}${unit}`
    const usageText = [formatUsage(usage?.cpuPercent, '%'), formatUsage(usage?.memoryMb, ' MB'), formatUsage(usage?.vramMb, ' MB')]
    usageValues.forEach((node, index) => { node.textContent = usageText[index] })

    const steps: [CopyKey, string, string][] = [
      [signal ? 'stepReceiving' : 'stepWaiting', config ? `${number.format(config.sampleRate / 1000)} kHz · ${config.channels === 1 ? t('mono') : config.channels}` : '—', signal ? 'working' : 'idle'],
      [signal ? (signal.speech ? 'stepSpeech' : 'stepQuiet') : 'stepWaiting', signal ? `${number.format(signal.probability * 100)}%` : '—', signal?.speech ? 'working' : 'idle'],
      [signal?.bufferedMs ? 'stepBuffering' : segment ? cuts[segment.cut] : 'stepWaiting',
        signal?.bufferedMs ? ms(signal.bufferedMs) : segment ? fragment(segment) : '—',
        signal?.bufferedMs ? 'working' : segment ? 'done' : 'idle'],
      [recognition ? stageStates[recognition.state] : 'stepWaiting', recognition ? fragment(recognition) : '—', recognition?.state ?? 'idle'],
      [translation ? stageStates[translation.state] : 'stepWaiting', translation ? fragment(translation) : '—', translation?.state ?? 'idle'],
      [dispatch ? 'stepSent' : 'stepWaiting', dispatch ? fragment(dispatch) : '—', dispatch ? 'done' : 'idle'],
    ]
    byStation.forEach(({ card, state, value }, index) => {
      const [label, detail, phase] = steps[index]
      card.dataset.stepState = live || phase !== 'working' ? phase : 'idle'
      state.textContent = t(!live && phase === 'working' ? 'stepWaiting' : label)
      value.textContent = detail
    })
    probability.value = signal?.probability ?? 0
    probabilityValue.textContent = signal ? `${number.format(signal.probability * 100)}%` : '—'
    const turnState = turn
      ? ` · ${t('smartTurnLive')} ${number.format(turn.probability * 100)}% ${t(turn.accepted ? 'turnAccepted' : 'turnHeld')}`
      : ''
    vadLive.textContent = signal
      ? `RMS ${number.format(signal.rms)} · ${t('vadGain')} ×${number.format(signal.gain)} · ${t('bufferedAudio')} ${ms(signal.bufferedMs)} · ${t('liveSilence')} ${ms(signal.silenceMs)} / ${ms(signal.endSilenceMs)}${turnState}`
      : t('noAudioSample') + turnState
    cutDetail.textContent = segment
      ? `${fragment(segment)} · ${t(cuts[segment.cut])} · ${t('bufferedAudio')} ${ms(segment.audioMs)} · ${t('speechMs')} ${ms(segment.speechMs)} · ${t('queueDepth')} ${segment.pending}`
      : t('noCut')

    if (config) {
      const frame = config.vadWindowSamples * config.vadWindowsPerFrame
      const parameters = [
        `${ms(frame / config.sampleRate * 1000)} · ${config.vadWindowsPerFrame} × ${config.vadWindowSamples}`,
        `${number.format(config.startProbability)} / ${number.format(config.keepProbability)}`,
        `${config.startFrames} / ${config.releaseFrames}`, number.format(config.silentRms),
        `${config.vadContextFrames} / ${config.vadThreads}`, `${ms(config.preRollMs)} / ${ms(config.trailingPadMs)}`,
        `${ms(config.endSilenceMs)}`,
        `${ms(config.minSpeechMs)} / ${ms(config.previewIntervalMs)}`,
        `${ms(config.longPhraseMs)} / ${ms(config.maxAudioMs)}`,
        config.smartTurn ? `${ms(config.turnHoldMs)} / ${number.format(config.turnThreshold)}` : '—',
        String(config.queueCapacity),
      ]
      rulesValues.forEach((node, index) => { node.textContent = parameters[index] })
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
      model.textContent = key === 'recognition'
        ? [`Qwen3-ASR · ${t(presets[settings.asrModel])}`, status.backend?.toUpperCase()].filter(Boolean).join(' · ')
        : t(translationResult ? routes[translationResult.route] : 'translationRoutes')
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
    if (event.kind === 'audio' || event.kind === 'reset' || root.hidden || reduceMotion.matches) return
    const card = byStation[['segment', 'recognition', 'translation', 'dispatch'].indexOf(event.kind) + 2].card
    if (card.getAnimations().some(animation => animation.id === 'pipeline-pulse')) return
    const animation = card.animate([{ boxShadow: '0 0 0 2px #bbc3ffbf' }, { boxShadow: '0 0 0 4px #bbc3ff00' }], 380)
    animation.id = 'pipeline-pulse'
  }

  return { render, pulse, toggle }
}
