import * as Alchemy from 'alchemy'
import * as Output from 'alchemy/Output'
import { Stage } from 'alchemy/Stage'
import * as Config from 'effect/Config'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Redacted from 'effect/Redacted'
import { resolve } from 'node:path'

import * as Cloudflare from '@alchemy.run/cloudflare'
import * as DomainCloudflare from '@alchemy.run/domain/Cloudflare'

import CyclingWorker, { RIDER_HOST } from './packages/web/src/CyclingWorker.ts'
import Sync from './packages/web/src/Sync/Sync.ts'
import { TOKEN_MIN_LENGTH } from './packages/web/src/Sync/handle.ts'
import Relay from './packages/web/src/Usb/relay/Relay.ts'
import { AGENT_TOKEN_MIN_LENGTH } from './packages/web/src/Usb/relay/admission.ts'

const state = Layer.unwrap(
  Stage.pipe(
    Effect.map(stage =>
      stage === 'prod' ? Cloudflare.state() : Alchemy.localState(),
    ),
  ),
)

export const providers = Layer.mergeAll(
  Cloudflare.providers(),
  DomainCloudflare.providers(),
)

export default Alchemy.Stack(
  'Cycling',
  { providers, state },
  Effect.gen(function* () {
    const prod = (yield* Stage) === 'prod'
    if (prod) {
      for (const [name, length] of [
        ['AGENT_TOKEN', AGENT_TOKEN_MIN_LENGTH],
        ['SYNC_TOKEN', TOKEN_MIN_LENGTH],
      ] as const) {
        const secret = yield* Config.Redacted(name)
        if (Redacted.value(secret).length < length)
          return yield* Effect.die(
            `${name} must be at least ${length} characters`,
          )
      }
    }

    const relay = yield* Relay
    const sync = yield* Sync
    const relayUrl = relay.url
      .as<string>()
      .pipe(Output.map(url => url.replace(/^http/, 'ws')))
    const site = yield* Cloudflare.Website.EffectUI('Site', {
      rootDir: resolve(import.meta.dirname, 'packages/web/src/Usb/site'),
      ...(prod ? { domain: 'cycling.computer' } : {}),
      dev: { host: '127.0.0.1', port: 5173, strictPort: true },
      env: { VITE_RELAY_URL: relayUrl },
    })

    const worker = yield* CyclingWorker
    const app = yield* Cloudflare.Website.EffectUI('CyclingAuth', {
      rootDir: resolve(import.meta.dirname, 'packages/web'),
      main: 'src/ui/worker.ts',
      ...(prod ? { domain: RIDER_HOST } : {}),
      env: { CYCLING: worker },
      dev: { host: '127.0.0.1', port: 5180, strictPort: true },
      assets: {
        runWorkerFirst: [
          '/api',
          '/api/*',
          '/mcp',
          '/.well-known/*',
          '/oauth/*',
        ],
      },
    })
    return {
      api: worker.url.as<string>(),
      app: app.url.as<string>(),
      relay: relayUrl,
      site: site.url.as<string>(),
      sync: sync.url.as<string>(),
    }
  }),
)
