import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'

// The Tauri shell loads http://localhost:1420 in dev and ./dist in builds.
export default defineConfig({
  plugins: [react(), tailwindcss()],
  clearScreen: false,
  server: { port: 1420, strictPort: true },
  // The page is read once from the launcher's own files, so one chunk past Vite's 500 kB costs no download.
  build: { outDir: 'dist', target: 'es2022', chunkSizeWarningLimit: 700 },
})
