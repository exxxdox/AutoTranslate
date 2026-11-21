import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { defaults, setSubtitleStyle, type Settings } from './desktop'
import { nextSubtitle, type Subtitle } from './presentation'

export async function renderOverlay(root: HTMLElement, desktop: boolean) {
  document.documentElement.lang = 'zh-CN'
  document.body.dataset.view = 'overlay'
  root.innerHTML = '<p class="subtitle-surface overlay-text" aria-live="polite" data-visible="false"></p>'
  const subtitle = root.querySelector('p')!

  function applySettings(value: Settings) {
    setSubtitleStyle(root, value)
    root.style.setProperty('--subtitle-position', `${value.position}%`)
  }

  applySettings(defaults)
  if (!desktop) return

  let current: Subtitle = { text: '', stage: 'clear', session: -1, segment: -1 }
  let receivedSettings = false
  function applySubtitle(subtitleUpdate: Subtitle) {
    const next = nextSubtitle(current, subtitleUpdate)
    if (next === current) return

    current = next
    if (next.stage !== 'clear') subtitle.textContent = next.text
    subtitle.dataset.visible = String(next.stage !== 'clear' && next.text !== '')
    subtitle.setAttribute('aria-hidden', String(subtitle.dataset.visible === 'false'))
  }

  await Promise.all([
    listen<Subtitle>('subtitle', ({ payload }) => applySubtitle(payload)),
    listen<Settings>('settings', ({ payload }) => {
      receivedSettings = true
      applySettings(payload)
    }),
  ])

  const [settings, subtitleSnapshot] = await Promise.all([
    invoke<Settings>('get_settings'),
    invoke<Subtitle>('get_subtitle'),
  ])
  if (!receivedSettings) applySettings(settings)
  applySubtitle(subtitleSnapshot)
}
