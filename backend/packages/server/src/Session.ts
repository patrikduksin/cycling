import { RuntimeContext } from 'alchemy'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Schema from 'effect/Schema'

import * as Domain from '@alchemy.run/domain'
import { CurrentUser } from '@cycling/domain/CurrentUser.context'
import { RecordRide } from '@cycling/domain/Ride/RecordRide.command'
import { Session, Unauthorized } from '@cycling/domain/Session.middleware'
import { UserId } from '@cycling/domain/User.id'

import { Auth } from './Auth.ts'
import type { Rider } from './OAuthServer.ts'

const isRideReceipt = Schema.is(RecordRide.rpc.successSchema)

// Alchemy replays a cached receipt before decide runs, even across sessions.
const forRider =
  (rider: Rider): Session['Service'] =>
  (effect, { rpc }) =>
    Effect.gen(function* () {
      yield* Domain.setExpiry(rider.expiresAt)
      const result = yield* effect.pipe(
        Effect.provideService(CurrentUser, {
          userId: UserId.make(rider.id),
          name: rider.name,
        }),
      )
      if (
        rpc._tag === RecordRide.tag &&
        (!isRideReceipt(result) || result.reply.ownerId !== rider.id)
      )
        return yield* new Unauthorized()
      return result
    })

export const riderLayer = (rider: Rider) =>
  Layer.mergeAll(
    Layer.succeed(Session, forRider(rider)),
    Layer.succeed(Domain.DefaultConsistency, 'strong'),
  )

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
