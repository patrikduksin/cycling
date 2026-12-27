import * as Alchemy from 'alchemy'
import { Stage } from 'alchemy/Stage'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'

import * as Cloudflare from '@alchemy.run/cloudflare'
import * as DomainCloudflare from '@alchemy.run/domain/Cloudflare'
import CyclingWorker from '@cycling/server'

export default Alchemy.Stack(
  'CyclingBackend',
  {
    providers: Layer.mergeAll(
      Cloudflare.providers(),
      DomainCloudflare.providers(),
    ),
    state: Layer.unwrap(
      Stage.pipe(
        Effect.map(stage =>
          stage === 'prod' ? Cloudflare.state() : Alchemy.localState(),
        ),
      ),
    ),
  },
  Effect.gen(function* () {
    const worker = yield* CyclingWorker
    return { url: worker.url.as<string>() }
  }),
)
