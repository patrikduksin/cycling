import { RuntimeContext } from 'alchemy'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'

import * as Domain from '@alchemy.run/domain'

import { Auth } from './Auth.ts'
import { CurrentUser } from './CurrentUser.context.ts'
import type { Rider } from './OAuthServer.ts'
import { Session, Unauthorized } from './Session.middleware.ts'
import { UserId } from './User.id.ts'

const forRider =
  (rider: Rider): Session['Service'] =>
  effect =>
    Effect.gen(function* () {
      yield* Domain.setExpiry(rider.expiresAt)
      return yield* effect.pipe(
        Effect.provideService(CurrentUser, {
          userId: UserId.make(rider.id),
          name: rider.name,
        }),
      )
    })

export const SessionLive = Layer.effect(
  Session,
  Effect.gen(function* () {
    const auth = yield* Auth
    return (effect, options) =>
      Effect.gen(function* () {
        const session = yield* auth
          .getSession(new Headers(Object.entries(options.headers)))
          .pipe(Effect.orDie)
        if (!session) return yield* new Unauthorized()
        return yield* forRider({
          ...session.user,
          expiresAt: session.session.expiresAt,
        })(effect, options)
      }).pipe(Effect.provide(RuntimeContext.phantom))
  }),
)
