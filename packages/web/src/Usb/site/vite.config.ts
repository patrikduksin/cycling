import { defineConfig } from 'vite'

export default defineConfig({
  cacheDir: 'node_modules/.vite',
  optimizeDeps: {
    entries: ['entry.ts'],
    include: ['effect', 'effect/ui', 'effect/ui/html', 'esptool-js'],
  },
})
