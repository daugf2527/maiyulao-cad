import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'
import { cadHelper } from './server/vitePlugin.ts'

const apiTarget = process.env.MAIYULAO_WEB_API?.trim()

// https://vite.dev/config/
export default defineConfig({
  plugins: apiTarget ? [react(), tailwindcss()] : [react(), tailwindcss(), cadHelper()],
  // Only this computer. `--host` can still change it, so server/guard.ts checks every request too.
  server: {
    host: '127.0.0.1',
    ...(apiTarget ? { proxy: { '/api': { target: apiTarget, changeOrigin: false } } } : {}),
  },
})
