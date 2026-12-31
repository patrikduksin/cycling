import * as Alchemy from 'alchemy'
import * as Output from 'alchemy/Output'
import { Stage } from 'alchemy/Stage'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import { resolve } from 'node:path'

import * as Cloudflare from '@alchemy.run/cloudflare'
import * as DomainCloudflare from '@alchemy.run/domain/Cloudflare'

import { requiredToken } from './packages/web/src/AccessToken.ts'
import CyclingWorker, { SITE_HOST } from './packages/web/src/CyclingWorker.ts'
import Sync from './packages/web/src/Sync/Sync.ts'
import Relay from './packages/web/src/Usb/relay/Relay.ts'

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
      yield* requiredToken('AGENT_TOKEN')
      yield* requiredToken('SYNC_TOKEN')
    }

    const relay = yield* Relay
    const sync = yield* Sync
    const relayUrl = relay.url
      .as<string>()
      .pipe(Output.map(url => url.replace(/^http/, 'ws')))
    const worker = yield* CyclingWorker
    const site = yield* Cloudflare.Website.EffectUI('Site', {
      rootDir: resolve(import.meta.dirname, 'packages/web'),
      main: 'src/ui/worker.ts',
      ...(prod ? { domain: SITE_HOST } : {}),
      env: { CYCLING: worker, VITE_RELAY_URL: relayUrl },
      dev: { host: '127.0.0.1', port: 5173, strictPort: true },
      assets: {
        notFoundHandling: 'none',
        runWorkerFirst: [
          '/connect',
          '/connect/',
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
      relay: relayUrl,
      site: site.url.as<string>(),
      sync: sync.url.as<string>(),
    }
  }),
)
