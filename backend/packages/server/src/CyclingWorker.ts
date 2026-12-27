import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'

import { CloudflareD1 } from '@alchemy.run/better-auth/CloudflareD1'
import * as Cloudflare from '@alchemy.run/cloudflare'
import * as DomainCloudflare from '@alchemy.run/domain/Cloudflare'
import { Cycling, CyclingHandlers } from '@cycling/domain/Cycling.model'

import { authLayer } from './Auth.ts'
import { routes } from './Routes.ts'
import { SessionLive } from './Session.ts'

const AuthDb = Cloudflare.D1.Database('AuthDb')
const ServerLive = SessionLive.pipe(
  Layer.provideMerge(authLayer()),
  Layer.provideMerge(Cycling.layer(CyclingHandlers)),
  Layer.provide(
    Layer.mergeAll(
      DomainCloudflare.layerDurableObjects(),
      CloudflareD1(AuthDb),
      Cloudflare.Telemetry({ logs: { enabled: false } }),
    ),
  ),
)

export default class CyclingWorker extends Cloudflare.Worker<CyclingWorker>()(
  'CyclingWorker',
  {
    main: import.meta.url,
    compatibility: { flags: ['nodejs_compat'] },
  },
  routes.pipe(Effect.provide(ServerLive)),
) {}
