import { defineConfig } from 'vite'

export default defineConfig({
  cacheDir: 'node_modules/.vite',
  optimizeDeps: {
    entries: ['src/ui/entry.ts'],
    include: [
      'effect',
      'effect/Function',
      'effect/http',
      'effect/ui',
      'effect/ui/html',
    ],
  },
})
