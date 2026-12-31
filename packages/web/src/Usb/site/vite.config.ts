import { defineConfig } from 'vite'

export default defineConfig({
  optimizeDeps: {
    entries: ['entry.ts'],
    include: ['effect', 'effect/ui', 'effect/ui/html'],
  },
})
