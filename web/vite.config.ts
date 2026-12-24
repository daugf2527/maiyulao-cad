import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'
import { cadHelper } from './server/vitePlugin.ts'

// https://vite.dev/config/
export default defineConfig({
  plugins: [react(), tailwindcss(), cadHelper()],
  // Only this computer. `--host` can still change it, so server/guard.ts checks every request too.
  server: { host: '127.0.0.1' },
})
