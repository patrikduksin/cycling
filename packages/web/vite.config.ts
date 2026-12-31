import { defineConfig } from 'vite'

export default defineConfig({
  optimizeDeps: {
    entries: ['src/ui/entry.ts'],
    include: [
      'effect',
      'effect/Function',
      'effect/http',
      'effect/ui',
      'effect/ui/html',
      'esptool-js',
    ],
  },
})
