import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { copy, type CopyKey } from './copy'
import { bindDashboard, dashboardMarkup, dashboardTiming } from './dashboard'
import { defaults, gpuDraftInstallNotice, modelDownloadState, modelGroups, setSubtitleStyle,
  type ModelGroup, type ModelProgress, type ModelStatus, type Option, type Settings, type Status, type Timing, type Usage } from './state'
import { formatSpeechLanguages, getLocale } from './presentation'
import { applyTrace, emptyTrace, type PipelineConfig, type PipelineEvent } from './trace'

type UnusedModelFile = { file: string; bytes: number }

export async function renderSettings(root: HTMLElement, desktop: boolean) {
  document.body.dataset.view = 'settings'
  root.innerHTML = `
    <div class="settings-shell mx-auto w-full max-w-[72rem] px-3 pb-2.5 sm:px-4">
      <header class="settings-header flex flex-wrap items-center justify-between gap-x-4 gap-y-2 py-2">
        <div class="flex items-center gap-3">
          <span class="brand-mark" aria-hidden="true"><i></i><i></i><i></i></span>
          <h1 class="text-xl font-semibold tracking-tight">AutoTranslate</h1>
        </div>
        <nav class="page-switch flex gap-1">
          <button id="show-settings" class="page-button" type="button" aria-controls="settings-page" aria-pressed="true" data-copy="settingsPage"></button>
          <button id="show-dashboard" class="page-button" type="button" aria-controls="dashboard-page" aria-pressed="false" data-copy="dashboardPage"></button>
        </nav>
        <div class="flex flex-wrap items-center gap-2">
          <label for="locale" class="muted sr-only text-xs sm:not-sr-only" data-copy="language"></label>
          <select id="locale" class="control">
            <option value="" data-copy="system"></option>
            <option value="zh-CN" lang="zh-CN">简体中文</option>
            <option value="en" lang="en">English</option>
          </select>
        </div>
      </header>
      <main id="settings-page" class="grid gap-2.5 pt-2.5">
        <section class="section live-section" aria-labelledby="live-title">
          <div class="live-status min-w-0">
            <h2 id="live-title" data-copy="live"></h2>
            <p id="status" class="status text-xs" role="status"></p>
            <p id="backend" class="muted text-xs" hidden></p>
          </div>
          <dl class="live-metrics text-xs">
            <dt class="muted" data-copy="detectedLanguage"></dt>
            <dd id="detected-language" class="wrap-anywhere font-medium"></dd>
          </dl>
          <div class="live-actions grid justify-items-start gap-1.5">
            <button id="toggle" class="button primary" type="button"></button>
            <!-- Keep the language list from pushing the settings below the viewport. -->
            <details class="language-disclosure muted text-xs">
              <summary class="w-fit cursor-pointer" data-copy="supportedLanguages"></summary>
              <p id="supported-languages" class="leading-relaxed"></p>
            </details>
          </div>
        </section>
        <div class="settings-columns">
          <section class="section" aria-labelledby="model-title">
            <h2 id="model-title" data-copy="models" class="mb-2.5"></h2>
            <div class="model-controls grid gap-x-2.5 gap-y-1">
              <div class="grid content-start gap-1">
                <label for="asr-model" class="text-sm" data-copy="asrModel"></label>
                <select id="asr-model" class="control w-full" aria-describedby="asr-model-help">
                  <option value="low" data-copy="asrModelLow"></option>
                  <option value="medium" data-copy="asrModelMedium"></option>
                  <option value="high" data-copy="asrModelHigh"></option>
                </select>
              </div>
              <div class="grid content-start gap-1">
                <label for="acceleration" class="text-sm" data-copy="acceleration"></label>
                <select id="acceleration" class="control w-full" aria-describedby="acceleration-help gpu-draft-install-notice">
                  <option value="auto" data-copy="accelerationAuto"></option>
                  <option value="cpu">CPU</option>
                  <option value="gpu">GPU (Vulkan)</option>
                </select>
              </div>
              <div class="model-help muted text-xs">
                <p id="asr-model-help" data-copy="asrModelHelp"></p>
                <p id="acceleration-help" data-copy="accelerationHelp"></p>
                <p id="gpu-draft-install-notice" class="mt-1 font-medium" hidden></p>
              </div>
            </div>
            <div class="model-grid mt-2.5 grid gap-2">
              ${modelGroups.map(group => `
                <div class="model-tile grid min-w-0 gap-1">
                  <h3 id="${group}-label" class="text-sm font-medium" data-copy="${group}"></h3>
                  <div class="flex items-center justify-between gap-1.5">
                    <div class="min-w-0">
                      <p id="${group}-status" class="model-state muted text-xs" role="status"></p>
                      <p id="${group}-file" class="muted truncate text-xs tabular-nums" hidden></p>
                    </div>
                    <button id="${group}-download" class="button model-action" type="button"
                      aria-describedby="${group}-label ${group}-status"></button>
                  </div>
                  <progress id="${group}-progress" max="100" class="h-1.5 w-full accent-[var(--accent)]"
                    aria-labelledby="${group}-label" hidden></progress>
                </div>`).join('')}
            </div>
            <div class="mt-2 flex flex-wrap items-center justify-between gap-2">
              <p id="model-path" class="muted min-w-0 flex-[1_1_10rem] truncate font-mono text-xs empty:hidden"></p>
              <button id="cleanup-models" class="button model-action" type="button" aria-haspopup="dialog"
                data-copy="cleanupModels"></button>
            </div>
            <p id="cleanup-status" class="muted mt-1 text-xs empty:hidden" role="status"></p>
          </section>
          <div class="settings-column">
            <section class="section audio-section" aria-labelledby="device-title">
              <h2 id="device-title" data-copy="audio"></h2>
              <div class="flex min-w-0 items-center gap-2">
                <select id="device" aria-labelledby="device-title" class="control min-w-0 flex-1"></select>
                <button id="refresh" class="button" type="button" data-copy="refresh"></button>
              </div>
            </section>
            <section class="section appearance-section" aria-labelledby="appearance-title">
              <h2 id="appearance-title" data-copy="appearance" class="mb-2"></h2>
              <div id="preview" class="preview mb-2" lang="zh-CN">
                <p class="subtitle-surface">字幕</p>
              </div>
              <div class="appearance-controls grid grid-cols-2 gap-x-3 gap-y-1.5">
                <div class="appearance-option">
                  <label for="font-size" data-copy="size"></label>
                  <div class="range-row">
                    <input id="font-size" type="range" min="16" max="64" step="1" />
                    <output id="font-size-value" for="font-size"></output>
                  </div>
                </div>
                <div class="appearance-option">
                  <label for="opacity" data-copy="opacity"></label>
                  <div class="range-row">
                    <input id="opacity" type="range" min="0" max="100" step="1" />
                    <output id="opacity-value" for="opacity"></output>
                  </div>
                </div>
                <div class="appearance-option">
                  <label for="position" data-copy="position"></label>
                  <div class="range-row">
                    <input id="position" type="range" min="0" max="100" step="1" />
                    <output id="position-value" for="position"></output>
                  </div>
                </div>
                <div class="appearance-option">
                  <label for="monitor" data-copy="monitor"></label>
                  <select id="monitor" class="control w-full"></select>
                </div>
              </div>
            </section>
          </div>
        </div>
      </main>
      ${dashboardMarkup}
      <dialog id="cleanup-dialog" class="section cleanup-dialog" aria-labelledby="cleanup-title" aria-describedby="cleanup-description">
        <h2 id="cleanup-title" data-copy="cleanupModels"></h2>
        <p id="cleanup-description" class="muted mt-1 text-sm" data-copy="cleanupConfirm"></p>
        <ul id="cleanup-list" class="cleanup-list mt-3 text-xs"></ul>
        <form method="dialog" class="mt-3 flex flex-wrap justify-end gap-2">
          <button class="button" value="cancel" data-copy="cleanupCancel" autofocus></button>
          <button class="button cleanup-delete" value="delete" data-copy="cleanupDelete"></button>
        </form>
      </dialog>
    </div>`

  const byId = <T extends HTMLElement>(id: string) => root.querySelector<T>(`#${id}`)!
  const language = byId<HTMLSelectElement>('locale')
  const device = byId<HTMLSelectElement>('device')
  const modelPath = byId('model-path')
  const cleanupButton = byId<HTMLButtonElement>('cleanup-models')
  const cleanupDialog = byId<HTMLDialogElement>('cleanup-dialog')
  const cleanupList = byId('cleanup-list')
  const cleanupStatus = byId('cleanup-status')
  const asrModel = byId<HTMLSelectElement>('asr-model')
  const fontSize = byId<HTMLInputElement>('font-size')
  const opacity = byId<HTMLInputElement>('opacity')
  const position = byId<HTMLInputElement>('position')
  const monitor = byId<HTMLSelectElement>('monitor')
  const toggle = byId<HTMLButtonElement>('toggle')
  const refresh = byId<HTMLButtonElement>('refresh')
  const modelRows = modelGroups.map(group => ({
    group,
    button: byId<HTMLButtonElement>(`${group}-download`),
    state: byId(`${group}-status`),
    progress: byId<HTMLProgressElement>(`${group}-progress`),
    file: byId(`${group}-file`),
  }))
  const settingsPage = byId('settings-page')
  const dashboardPage = byId('dashboard-page')
  const showSettings = byId('show-settings')
  const showDashboard = byId('show-dashboard')
  const dashboard = bindDashboard(dashboardPage)
  const dashboardToggle = dashboard.toggle
  const preview = byId('preview')
  const statusLine = byId('status')
  const backendLine = byId('backend')
  const detectedLanguage = byId('detected-language')
  const supportedLanguages = byId('supported-languages')
  const acceleration = byId<HTMLSelectElement>('acceleration')
  const draftNotice = byId('gpu-draft-install-notice')
  const translatedNodes = root.querySelectorAll<HTMLElement>('[data-copy]')
  const fixedInputs = [language, device, fontSize, opacity, position, monitor]

  let settings = { ...defaults }
  let status: Status = { state: 'idle', message: null, backend: null, captureReady: false, detectedLanguage: null, supportedLanguages: [] }
  let timing: Timing | null = null
  let usage: Usage | null = null
  let trace = emptyTrace
  let pipelineConfig: PipelineConfig | null = null
  let modelProgress: ModelProgress | null = null
  let modelInventory = new Map<ModelGroup, ModelStatus>()
  const modelFailures = new Set<ModelGroup>()
  let modelDirectory = ''
  let devices: Option[] = []
  let monitors: Option[] = []
  let locale = getLocale(settings.locale, navigator.language)
  let actionError: string | null = null
  let pending: 'loading' | 'toggle' | 'refresh' | 'modelSelection' | 'cleanup' | ModelGroup | null = desktop ? 'loading' : null
  let cleanupCount: number | null = null
  let lastSave = Promise.resolve(true)
  let statusRevision = 0
  let timingRevision = 0

  function message(key: CopyKey) {
    return copy[locale][key]
  }

  function showOptions(select: HTMLSelectElement, options: Option[], fallback: CopyKey, selected: string | null) {
    select.replaceChildren(new Option(message(fallback), ''), ...options.map(({ id, name }) => new Option(name, id)))
    if (selected && !options.some(({ id }) => id === selected)) select.add(new Option(message('unavailable'), selected))
    select.value = selected ?? ''
  }

  function renderStatus() {
    const errorCode = actionError ?? status.message
    const errorText = errorCode && Object.hasOwn(copy[locale], errorCode) ? message(errorCode as CopyKey) : message('failed')
    const active = status.state === 'starting' || status.state === 'running'
    const stopping = status.state === 'stopping'
    const statusKey = status.state === 'running' && !status.captureReady ? 'captureWaiting' : status.state
    statusLine.textContent = !desktop ? message('browserOnly') : errorCode ? errorText : message(statusKey)
    const degraded = !actionError && (
      errorCode === 'gpu_unavailable' || errorCode === 'gpu_fallback' || errorCode === 'smart_turn_unavailable' || errorCode === 'asr_truncated')
    statusLine.dataset.state = errorCode && !degraded ? 'error' : status.state
    backendLine.hidden = !status.backend
    backendLine.textContent = status.backend ? message(status.backend === 'gpu' ? 'backendGpu' : 'backendCpu') : ''
    const speechLanguages = formatSpeechLanguages(locale, status.detectedLanguage, status.supportedLanguages ?? [])
    detectedLanguage.textContent = speechLanguages.detected ?? message('noLanguageDetected')
    supportedLanguages.textContent = speechLanguages.supported || '—'
    toggle.textContent = dashboardToggle.textContent = message(stopping ? 'stopping' : active ? 'stop' : 'start')
    refresh.disabled = !desktop || pending !== null
    toggle.disabled = dashboardToggle.disabled = refresh.disabled || stopping
    asrModel.disabled = acceleration.disabled = toggle.disabled || active
    cleanupButton.disabled = asrModel.disabled
    cleanupStatus.textContent = cleanupCount === null ? '' : cleanupCount === 0
      ? message('cleanupEmpty')
      : message('cleanupDone').replace('{count}', new Intl.NumberFormat(locale).format(cleanupCount))
    for (const control of fixedInputs) control.disabled = pending === 'loading'
    renderModels(active || stopping)
    renderDashboard()
  }

  function renderModels(active: boolean) {
    const notice = gpuDraftInstallNotice(settings.acceleration, modelInventory.get('finalTranslation'), modelInventory.get('gpuRuntime'))
    draftNotice.textContent = notice ? message(notice) : ''
    draftNotice.hidden = notice === null
    for (const { group, button, state, progress, file } of modelRows) {
      const model = modelInventory.get(group)
      const downloading = pending === group
      const failed = modelFailures.has(group)
      const key = modelDownloadState(model, downloading, failed)
      state.dataset.state = key
      const checking = !model && (pending === 'loading' || pending === 'modelSelection')
      const partial = model && !model.ready && model.installed > 0
      state.textContent = message(checking ? 'modelChecking' : key) +
        (partial ? ` · ${model.installed}/${model.total}` : '')
      button.textContent = message(downloading ? 'downloading' : failed ? 'modelRetry' : model?.ready ? 'modelRepair' : 'download')
      button.disabled = !desktop || pending !== null || active
      button.setAttribute('aria-busy', String(downloading))

      // Progress belongs to the active download and may not have a content length.
      const current = downloading ? modelProgress : null
      const percent = current && current.total > 0 ? Math.min(100, Math.round(current.downloaded / current.total * 100)) : null
      progress.hidden = !downloading
      if (percent === null) progress.removeAttribute('value')
      else progress.value = percent
      file.hidden = !current
      state.classList.toggle('sr-only', current !== null)
      // Show the percentage before the filename so it stays visible on narrow tiles.
      file.textContent = current ? `${percent === null ? '' : `${percent}% · `}${current.file}` : ''
      file.title = file.textContent
    }
  }

  function renderLanguage() {
    locale = getLocale(settings.locale, navigator.language)
    document.documentElement.lang = locale
    for (const element of translatedNodes) element.textContent = message(element.dataset.copy as CopyKey)
    showOptions(device, devices, 'defaultDevice', settings.deviceId)
    showOptions(monitor, monitors, 'defaultMonitor', settings.monitor)
    renderStatus()
  }

  function renderDashboard() {
    if (dashboardPage.hidden) return
    const currentTiming = dashboardTiming(timing, status.state, trace.session)
    dashboard.render(locale, settings, status, statusLine.textContent ?? '', trace, pipelineConfig, currentTiming, usage)
  }

  function selectPage(openDashboard: boolean) {
    dashboardPage.hidden = !openDashboard
    settingsPage.hidden = openDashboard
    showDashboard.setAttribute('aria-pressed', String(openDashboard))
    showSettings.setAttribute('aria-pressed', String(!openDashboard))
    supportedLanguages.closest('details')!.open = false
    renderDashboard()
  }

  function renderPreview() {
    const size = fontSize.valueAsNumber
    const background = opacity.valueAsNumber
    const vertical = position.valueAsNumber
    byId('font-size-value').textContent = `${size} px`
    byId('opacity-value').textContent = `${background}%`
    byId('position-value').textContent = `${vertical}%`
    setSubtitleStyle(preview, { ...settings, fontSize: size, opacity: background / 100, position: vertical })
  }

  function renderValues() {
    language.value = settings.locale ? getLocale(settings.locale, navigator.language) : ''
    modelPath.textContent = modelDirectory
    modelPath.title = modelDirectory
    asrModel.value = settings.asrModel
    acceleration.value = settings.acceleration
    fontSize.value = String(settings.fontSize)
    opacity.value = String(Math.round(settings.opacity * 100))
    position.value = String(settings.position)
    renderLanguage()
    renderPreview()
  }

  function saveSettings(): Promise<boolean> {
    if (!desktop) return Promise.resolve(true)
    const snapshot = settings
    actionError = null
    lastSave = lastSave.then(async () => {
      try {
        await invoke('save_settings', { settings: snapshot })
        actionError = null
        renderStatus()
        return true
      } catch (error) {
        actionError = typeof error === 'string' ? error : 'settings_write_failed'
        renderStatus()
        return false
      }
    })
    return lastSave
  }

  function onChange(change: Partial<Settings>) {
    settings = { ...settings, ...change }
    void saveSettings()
  }

  async function loadOptions() {
    const [nextDevices, nextMonitors] = await Promise.all([
      invoke<Option[]>('list_devices'),
      invoke<Option[]>('list_monitors'),
    ])
    devices = nextDevices
    monitors = nextMonitors
    showOptions(device, devices, 'defaultDevice', settings.deviceId)
    showOptions(monitor, monitors, 'defaultMonitor', settings.monitor)
  }

  async function loadStatus() {
    // Preserve backend events that arrive while the initial snapshot is in flight.
    const revision = statusRevision
    const snapshot = await invoke<Status>('get_status')
    if (revision === statusRevision) status = snapshot
  }

  async function loadTiming() {
    // A timing event or reset can arrive while the initial snapshot is in flight.
    const revision = timingRevision
    const snapshot = await invoke<Timing | null>('get_timing')
    if (revision === timingRevision) timing = snapshot
  }

  async function run(action: NonNullable<typeof pending>, work: () => Promise<void>) {
    if (pending) return
    pending = action
    actionError = null
    renderStatus()
    try {
      await work()
    } catch (error) {
      actionError = typeof error === 'string' ? error : 'failed'
    } finally {
      pending = null
      renderStatus()
    }
  }

  async function loadModels() {
    try {
      const models = await invoke<(ModelStatus & { id: ModelGroup })[]>('get_model_status', { asrModel: settings.asrModel })
      modelInventory = new Map(models.map(model => [model.id, model]))
    } catch {
      modelInventory.clear()
    }
  }

  async function prepareModels(group: ModelGroup) {
    if (!(await lastSave || await saveSettings())) return
    modelFailures.delete(group)
    try {
      await invoke('prepare_models', { group, repair: modelInventory.get(group)?.ready === true })
    } catch {
      modelFailures.add(group)
    } finally {
      // Keep the status of files installed before a failed multi-file download.
      await loadModels()
    }
  }

  async function cleanUnusedModels() {
    cleanupCount = null
    renderStatus()
    if (!(await lastSave || await saveSettings())) return
    const candidates = await invoke<UnusedModelFile[]>('get_unused_models')
    if (candidates.length === 0) {
      cleanupCount = 0
      return
    }

    const format = new Intl.NumberFormat(locale, { style: 'unit', unit: 'megabyte', maximumFractionDigits: 1 })
    cleanupList.replaceChildren(...candidates.map(({ file, bytes }) => {
      const item = document.createElement('li')
      item.textContent = `${file} · ${format.format(bytes / 1_000_000)}`
      return item
    }))
    // Escape closes the dialog without a submit value, so clear any previous confirmation.
    cleanupDialog.returnValue = ''
    cleanupDialog.showModal()
    await new Promise<void>(resolve => cleanupDialog.addEventListener('close', () => resolve(), { once: true }))
    if (cleanupDialog.returnValue !== 'delete') return

    try {
      cleanupCount = await invoke<number>('clean_unused_models', { files: candidates.map(({ file }) => file) })
    } finally {
      // Cleanup can fail after removing a file. Refresh statuses from disk either way.
      await loadModels()
    }
  }

  showSettings.addEventListener('click', () => selectPage(false))
  showDashboard.addEventListener('click', () => selectPage(true))
  language.addEventListener('change', () => {
    onChange({ locale: language.value || null })
    renderLanguage()
  })
  device.addEventListener('change', () => onChange({ deviceId: device.value || null }))
  asrModel.addEventListener('change', () => void run('modelSelection', async () => {
    modelInventory.delete('recognition')
    modelFailures.delete('recognition')
    onChange({ asrModel: asrModel.value as Settings['asrModel'] })
    await Promise.all([lastSave, loadModels()])
  }))
  acceleration.addEventListener('change', () => onChange({ acceleration: acceleration.value as Settings['acceleration'] }))
  monitor.addEventListener('change', () => onChange({ monitor: monitor.value || null }))
  for (const slider of [fontSize, opacity, position]) slider.addEventListener('input', renderPreview)
  fontSize.addEventListener('change', () => onChange({ fontSize: fontSize.valueAsNumber }))
  opacity.addEventListener('change', () => onChange({ opacity: opacity.valueAsNumber / 100 }))
  position.addEventListener('change', () => onChange({ position: position.valueAsNumber }))
  function toggleTranslation() {
    void run('toggle', async () => {
      if (status.state === 'running' || status.state === 'starting') {
        await invoke('stop')
      } else if (await lastSave || await saveSettings()) {
        await invoke('start')
      }
      await loadStatus()
    })
  }

  toggle.addEventListener('click', toggleTranslation)
  dashboardToggle.addEventListener('click', toggleTranslation)
  refresh.addEventListener('click', () => void run('refresh', loadOptions))
  cleanupButton.addEventListener('click', () => {
    void run('cleanup', cleanUnusedModels).then(() => cleanupButton.focus())
  })
  for (const { group, button } of modelRows) {
    button.addEventListener('click', () => {
      modelProgress = null
      void run(group, () => prepareModels(group))
    })
  }

  renderValues()
  if (!desktop) return

  try {
    await Promise.all([
      listen<Status>('status', ({ payload }) => {
        status = payload
        statusRevision += 1
        renderStatus()
      }),
      listen<Timing | null>('timing', ({ payload }) => {
        timing = payload
        timingRevision += 1
        renderDashboard()
      }),
      listen<ModelProgress>('model-progress', ({ payload }) => {
        modelProgress = payload
        renderStatus()
      }),
      listen<Usage>('usage', ({ payload }) => {
        usage = payload
        renderDashboard()
      }),
      listen<PipelineEvent>('pipeline-trace', ({ payload }) => {
        const next = applyTrace(trace, payload)
        if (trace === next) return
        trace = next
        renderDashboard()
        dashboard.pulse(payload)
      }),
    ])
    void invoke<PipelineConfig>('get_pipeline_config').then(config => {
      pipelineConfig = config
      renderDashboard()
    }).catch(() => { /* Measurements can still be displayed while configuration is unavailable. */ })
    const [loadedSettings, directory] = await Promise.all([
      invoke<Settings>('get_settings'),
      invoke<string>('model_directory'),
    ])
    settings = loadedSettings
    modelDirectory = directory
    await Promise.all([loadStatus(), loadOptions(), loadTiming(), loadModels()])
  } catch (error) {
    actionError = typeof error === 'string' ? error : 'failed'
  } finally {
    pending = null
    renderValues()
  }
}
