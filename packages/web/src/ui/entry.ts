import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'

const root = document.getElementById('app')
if (root) {
  const path = location.pathname
  const app =
    path === '/connect' || path === '/connect/'
      ? (await import('../Usb/site/Connect.ts')).connect(root)
      : (await import('./Rider.ts')).rider(root)
  Layer.launch(app).pipe(Effect.runFork)
}
