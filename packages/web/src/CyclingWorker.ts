import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'

import { CloudflareD1 } from '@alchemy.run/better-auth/CloudflareD1'
import * as Cloudflare from '@alchemy.run/cloudflare'
import * as DomainCloudflare from '@alchemy.run/domain/Cloudflare'

import { Auth } from './Account/Auth.ts'
import { SessionLive } from './Account/Session.ts'
import { Cycling, CyclingHandlers } from './Cycling.model.ts'
import { Observability } from './Observability.ts'
import { RideStore } from './Ride/Files.ts'
import { routes } from './Routes.ts'
import { r2Store } from './Sync/store.ts'

export const SITE_HOST = 'cycling.computer'

const AuthDb = Cloudflare.D1.Database('AuthDb')
const FilesLive = Layer.effect(
  RideStore,
  Effect.gen(function* () {
    const bucket = yield* Cloudflare.R2.ReadWriteBucket(
      yield* Cloudflare.R2.Bucket('RideFiles'),
    )
    return { current: bucket.raw.pipe(Effect.map(r2Store)) }
  }),
).pipe(Layer.provide(Cloudflare.R2.ReadWriteBucketBinding))
const ServerLive = SessionLive.pipe(
  Layer.provideMerge(FilesLive),
  Layer.provideMerge(Auth.layer({ prodHost: SITE_HOST })),
  Layer.provideMerge(Cycling.layer(CyclingHandlers)),
  Layer.provide(
    Layer.mergeAll(
      DomainCloudflare.layerDurableObjects(),
      CloudflareD1(AuthDb),
      Observability,
    ),
  ),
)

export default class CyclingWorker extends Cloudflare.Worker<CyclingWorker>()(
  'CyclingWorker',
  { main: import.meta.url },
  routes.pipe(Effect.provide(ServerLive)),
) {}
