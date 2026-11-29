import * as Alchemy from 'alchemy'
import * as Effect from 'effect/Effect'

import * as Cloudflare from '@alchemy.run/cloudflare'

import { Sync } from './src/index.ts'

export default Alchemy.Stack(
  'SyncLocal',
  { providers: Cloudflare.providers(), state: Alchemy.localState() },
  Effect.gen(function* () {
    const sync = yield* Sync
    return { url: sync.url.as<string>() }
  }),
)
