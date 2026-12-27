import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import { assert } from 'vitest'

import * as Domain from '@alchemy.run/domain'
import { expect, it } from '@effect/vitest'

import { CurrentUser } from '../src/CurrentUser.context.ts'
import { Cycling, CyclingHandlers } from '../src/Cycling.model.ts'
import { RideId } from '../src/Ride/Ride.id.ts'
import { RiderApi } from '../src/RiderApi.api.ts'
import { Session, Unauthorized } from '../src/Session.middleware.ts'
import { UserId } from '../src/User.id.ts'

const world = Cycling.layer(CyclingHandlers).pipe(
  Layer.provide(Domain.InMemory),
)
const as = (userId?: UserId) =>
  RiderApi.clientInProcess.pipe(
    Effect.provideService(Session, effect =>
      userId === undefined
        ? Effect.fail(new Unauthorized())
        : Effect.provideService(effect, CurrentUser, {
            userId,
            name: 'Rider',
          }),
    ),
  )

// In-memory receipts are unsigned. The read only needs the position of the write.
const position = ({
  stream,
  version,
}: {
  stream: string
  version: number
}) => ({ stream, version })

const sam = UserId.make('sam')
const alex = UserId.make('alex')
const ride = {
  rideId: RideId.make('27ae95fb-354f-4d34-a1aa-e8923a343d05'),
  startedAt: '2026-03-01T08:00:00.123Z',
  durationSeconds: 1800,
  distanceMeters: 13500,
}
const secondId = RideId.make('4f49aa8f-3248-4865-b086-6402366bb624')

it.live('guards every operation with Session', () =>
  Effect.gen(function* () {
    const guest = yield* as()
    expect((yield* Effect.flip(guest.GetMe({})))._tag).toBe('Unauthorized')
    expect((yield* Effect.flip(guest.RecordRide(ride)))._tag).toBe(
      'Unauthorized',
    )
    expect((yield* Effect.flip(guest.RideSummary.get(ride.rideId)))._tag).toBe(
      'Unauthorized',
    )
    expect((yield* Effect.flip(guest.RideHistory.list(sam)))._tag).toBe(
      'Unauthorized',
    )
  }).pipe(Effect.scoped, Effect.provide(world)),
)

it.live(
  'hides private rides and denies foreign history even when it is empty',
  () =>
    Effect.gen(function* () {
      const owner = yield* as(sam)
      const other = yield* as(alex)
      expect(yield* owner.GetMe({})).toEqual({ userId: sam, name: 'Rider' })
      const untrusted = { ...ride, ownerId: alex }
      const first = yield* owner.RecordRide(untrusted, {
        consistency: 'strong',
      })
      expect(yield* owner.RideSummary.get(ride.rideId)).toMatchObject({
        ...ride,
        ownerId: sam,
      })
      expect(
        (yield* Effect.flip(other.RideSummary.get(ride.rideId)))._tag,
      ).toBe('RideNotFound')
      expect((yield* Effect.flip(other.RideSummary.get(secondId)))._tag).toBe(
        'RideNotFound',
      )
      expect((yield* Effect.flip(owner.RideHistory.list(alex)))._tag).toBe(
        'RideNotFound',
      )
      expect((yield* other.RideHistory.list(alex)).entries).toEqual([])
      expect(
        (yield* owner.RideHistory.list(sam, { atLeast: position(first) }))
          .entries,
      ).toHaveLength(1)
      expect((yield* Effect.flip(other.RideHistory.list(sam)))._tag).toBe(
        'RideNotFound',
      )
      expect((yield* Effect.flip(other.RideHistory.peek(sam)))._tag).toBe(
        'RideNotFound',
      )
    }).pipe(Effect.scoped, Effect.provide(world)),
)

it.live("paginates only the owner's records across interleaved writes", () =>
  Effect.gen(function* () {
    const owner = yield* as(sam)
    const other = yield* as(alex)
    const first = yield* owner.RecordRide(ride)
    yield* owner.RideHistory.list(sam, { atLeast: position(first) })
    const theirs = yield* other.RecordRide({
      ...ride,
      rideId: RideId.make('cc6d7588-13b8-4ed1-97b8-766db774dc32'),
    })
    yield* other.RideHistory.list(alex, { atLeast: position(theirs) })
    const second = yield* owner.RecordRide({ ...ride, rideId: secondId })
    const page = yield* owner.RideHistory.list(sam, {
      take: 1,
      atLeast: position(second),
    })
    expect(page.entries.map(({ event }) => event.rideId)).toEqual([ride.rideId])
    assert.isNotNull(page.cursor)
    const next = yield* owner.RideHistory.list(sam, { after: page.cursor })
    expect(next.entries.map(({ event }) => event.rideId)).toEqual([secondId])
    expect(next.cursor).toBeNull()
  }).pipe(Effect.scoped, Effect.provide(world)),
)
