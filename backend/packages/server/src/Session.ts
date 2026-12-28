import { RuntimeContext } from 'alchemy'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'

import * as Domain from '@alchemy.run/domain'
import { CurrentUser } from '@cycling/domain/CurrentUser.context'
import { Session, Unauthorized } from '@cycling/domain/Session.middleware'
import { UserId } from '@cycling/domain/User.id'

import { Auth } from './Auth.ts'
import type { Rider } from './OAuthServer.ts'

export const riderLayer = (rider: Rider) =>
  Layer.mergeAll(
    Layer.succeed(Session, effect =>
      Effect.gen(function* () {
        yield* Domain.setExpiry(rider.expiresAt)
        return yield* effect.pipe(
          Effect.provideService(CurrentUser, {
            userId: UserId.make(rider.id),
            name: rider.name,
          }),
        )
      }),
    ),
    Layer.succeed(Domain.DefaultConsistency, 'strong'),
  )

export const SessionLive = Layer.effect(
  Session,
  Effect.gen(function* () {
    const auth = yield* Auth
    return (effect, { headers }) =>
      Effect.gen(function* () {
        const session = yield* auth
          .getSession(new Headers(Object.entries(headers)))
          .pipe(Effect.orDie)
        if (!session) return yield* new Unauthorized()
        yield* Domain.setExpiry(session.session.expiresAt)
        return yield* effect.pipe(
          Effect.provideService(CurrentUser, {
            userId: UserId.make(session.user.id),
            name: session.user.name,
          }),
        )
      }).pipe(Effect.provide(RuntimeContext.phantom))
  }),
)
