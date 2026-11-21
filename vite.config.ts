import tailwindcss from '@tailwindcss/vite'
import { defineConfig } from 'vite'

export default defineConfig({
  plugins: [tailwindcss()],
  clearScreen: false,
  server: {
    host: '127.0.0.1',
    port: 1420,
    strictPort: true,
    // Cargo and the model packer create transient locked files on Windows.
    watch: { ignored: ['**/src-tauri/**', '**/tmp/**'] },
  },
})
