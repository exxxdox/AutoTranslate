import { isTauri } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { renderOverlay } from './overlay'
import { renderSettings } from './settings'
import './style.css'

const root = document.querySelector<HTMLElement>('#app')!
const desktop = isTauri()
const overlay = desktop
  ? getCurrentWindow().label === 'overlay'
  : new URLSearchParams(location.search).get('view') === 'overlay'

if (overlay) {
  void renderOverlay(root, desktop).catch(() => {
    // Keep the transparent window clear if the native listener could not be registered.
    root.replaceChildren()
  })
} else {
  void renderSettings(root, desktop)
}
