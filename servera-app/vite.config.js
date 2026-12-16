import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react-swc'

// https://vite.dev/config/
export default defineConfig({
  plugins: [react()],
  build: {
    // Keep fonts as files: an inlined data: URL is blocked by the CSP.
    assetsInlineLimit: (file) => (/\.woff2?$/.test(file) ? false : undefined),
  },
  server: {
    port: 3000,
    watch: {
      ignored: ['**/src-tauri/**'],
    },
  },
})
