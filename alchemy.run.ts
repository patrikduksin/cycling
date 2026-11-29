import * as Alchemy from 'alchemy'
import * as Output from 'alchemy/Output'
import { Stage } from 'alchemy/Stage'
import * as Config from 'effect/Config'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Redacted from 'effect/Redacted'
import { resolve } from 'node:path'

import * as Cloudflare from '@alchemy.run/cloudflare'

import { Relay } from './web/relay/src/index.ts'
import { TOKEN_MIN_LENGTH } from './web/sync/src/handle.ts'
import { Sync } from './web/sync/src/index.ts'

/**
 * Only the `prod` stage owns the real hostnames and the shared remote state
 * store. Every other stage (dev, test) runs with no custom domain and state
 * on local disk, so it can never touch what prod serves.
 */
const state = Layer.unwrap(
  Stage.pipe(
    Effect.map(stage =>
      stage === 'prod' ? Cloudflare.state() : Alchemy.localState(),
    ),
  ),
)

const requireSyncToken = Config.Redacted('SYNC_TOKEN').pipe(
  Effect.flatMap(token =>
    Redacted.value(token).length >= TOKEN_MIN_LENGTH
      ? Effect.void
      : Effect.die(`SYNC_TOKEN is shorter than ${TOKEN_MIN_LENGTH} characters`),
  ),
)

export default Alchemy.Stack(
  'Cycling',
  { providers: Cloudflare.providers(), state },
  Effect.gen(function* () {
    const stage = yield* Stage
    if (stage === 'prod') yield* requireSyncToken
    const relay = yield* Relay
    const sync = yield* Sync
    const relayUrl = relay.url
      .as<string>()
      .pipe(Output.map(url => url.replace(/^http/, 'ws')))
    const site = yield* Cloudflare.Website.Foldkit('Site', {
      rootDir: resolve(import.meta.dirname, 'web/site'),
      ...(stage === 'prod' ? { domain: 'cycling.computer' } : {}),
      env: { VITE_RELAY_URL: relayUrl },
    })
    return {
      relay: relayUrl,
      site: site.url.as<string>(),
      sync: sync.url.as<string>(),
    }
  }),
)
