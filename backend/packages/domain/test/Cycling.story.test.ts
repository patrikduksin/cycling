import * as Option from 'effect/Option'
import * as Schema from 'effect/Schema'

import { Story } from '@alchemy.run/domain/Story'
import { expect, it } from '@effect/vitest'

import { CurrentUser } from '../src/CurrentUser.context.ts'
import { Cycling, CyclingHandlers } from '../src/Cycling.model.ts'
import { GetMe } from '../src/GetMe.query.ts'
import {
  RecordRide,
  RideRecorded,
  RideUnavailable,
} from '../src/Ride/RecordRide.command.ts'
import { Ride } from '../src/Ride/Ride.aggregate.ts'
import { RideId } from '../src/Ride/Ride.id.ts'
import { RideHistory } from '../src/Ride/RideHistory.stream.ts'
import { RideSummary } from '../src/Ride/RideSummary.view.ts'
import { UserId } from '../src/User.id.ts'

const story = Story.make(Cycling, { layer: CyclingHandlers })
const sam = { userId: UserId.make('sam'), name: 'Sam' }
const alex = { userId: UserId.make('alex'), name: 'Alex' }
const ride = {
  rideId: RideId.make('27ae95fb-354f-4d34-a1aa-e8923a343d05'),
  startedAt: '2026-03-01T08:00:00Z',
  durationSeconds: 1800,
  distanceMeters: 0,
}
const ref = Ride.ref(ride.rideId)
const recorded = new RideRecorded({ ...ride, ownerId: sam.userId })

it.effect('uses the current session for identity, ownership and history', () =>
  story(
    Story.provide(CurrentUser, sam),
    Story.query(GetMe, {}, sam),
    Story.when(new RecordRide(ride)),
    Story.then(ref, recorded),
    Story.view(RideSummary, ref, recorded),
    Story.streamed(RideHistory, sam.userId, recorded),
    Story.provide(CurrentUser, alex),
    Story.query(GetMe, {}, alex),
    Story.streamed(RideHistory, alex.userId),
  ),
)

it.effect(
  'refuses a second recording identically for the owner and another rider',
  () =>
    story(
      Story.given(ref, recorded),
      Story.provide(CurrentUser, sam),
      Story.when(new RecordRide({ ...ride, distanceMeters: 123 })),
      Story.rejected(new RideUnavailable()),
      Story.provide(CurrentUser, alex),
      Story.when(new RecordRide(ride)),
      Story.rejected(new RideUnavailable()),
      Story.then(ref),
      Story.view(RideSummary, ref, recorded),
    ),
)

it.each([
  { rideId: 'not-a-uuid' },
  { startedAt: '2026-03-01T08:00:00' },
  { startedAt: '2026-03-01T08:00:00+01:00' },
  { startedAt: '2026-02-29T08:00:00Z' },
  { startedAt: '2026-03-01T24:00:00Z' },
  { durationSeconds: 0 },
  { durationSeconds: 0.5 },
  { distanceMeters: -1 },
  { distanceMeters: 1.5 },
])('rejects invalid ride input %j', invalid => {
  const input = { _tag: 'RecordRide', ...ride, ...invalid }
  expect(Option.isNone(Schema.decodeUnknownOption(RecordRide)(input))).toBe(
    true,
  )
})
