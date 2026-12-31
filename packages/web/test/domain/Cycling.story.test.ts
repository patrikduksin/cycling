import { Story } from '@alchemy.run/domain/Story'
import { it } from '@effect/vitest'

import { CurrentUser } from '../../src/Account/CurrentUser.context.ts'
import { GetMe } from '../../src/Account/GetMe.query.ts'
import { UserId } from '../../src/Account/User.id.ts'
import { Cycling, CyclingHandlers } from '../../src/Cycling.model.ts'
import {
  RecordRide,
  RideRecorded,
  RideUnavailable,
} from '../../src/Ride/RecordRide.command.ts'
import { Ride } from '../../src/Ride/Ride.aggregate.ts'
import { RideId } from '../../src/Ride/Ride.id.ts'
import { RideHistory } from '../../src/Ride/RideHistory.stream.ts'
import { RideSummary } from '../../src/Ride/RideSummary.view.ts'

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

const second = {
  rideId: RideId.make('4f49aa8f-3248-4865-b086-6402366bb624'),
  startedAt: '2026-03-01T10:15:00.123Z',
  durationSeconds: 3780,
  distanceMeters: 26359,
}
const secondRef = Ride.ref(second.rideId)
const alexRecorded = new RideRecorded({ ...second, ownerId: alex.userId })

it.effect(
  'switching riders routes the next ride to the new rider’s history',
  () =>
    story(
      Story.provide(CurrentUser, sam),
      Story.query(GetMe, {}, sam),
      Story.when(new RecordRide(ride)),
      Story.then(ref, recorded),
      Story.replied({ ownerId: sam.userId }),
      Story.state(ref, { _tag: 'Recorded', ownerId: sam.userId }),
      Story.view(RideSummary, ref, recorded),
      Story.streamed(RideHistory, sam.userId, recorded),
      Story.provide(CurrentUser, alex),
      Story.query(GetMe, {}, alex),
      Story.streamed(RideHistory, alex.userId),
      Story.when(new RecordRide(second)),
      Story.then(secondRef, alexRecorded),
      Story.replied({ ownerId: alex.userId }),
      Story.state(secondRef, { _tag: 'Recorded', ownerId: alex.userId }),
      Story.view(RideSummary, secondRef, alexRecorded),
      Story.streamed(RideHistory, alex.userId, alexRecorded),
      Story.provide(CurrentUser, sam),
      Story.query(GetMe, {}, sam),
      Story.streamed(RideHistory, sam.userId),
      Story.view(RideSummary, ref, recorded),
    ),
)

it.effect(
  'a duplicate from either rider leaves the original ride and both histories intact',
  () =>
    story(
      Story.given(ref, recorded),
      Story.streamed(RideHistory, sam.userId, recorded),
      Story.provide(CurrentUser, sam),
      Story.when(new RecordRide({ ...ride, distanceMeters: 123 })),
      Story.rejected(new RideUnavailable()),
      Story.provide(CurrentUser, alex),
      Story.when(new RecordRide(ride)),
      Story.rejected(new RideUnavailable()),
      Story.then(ref),
      Story.state(ref, { _tag: 'Recorded', ownerId: sam.userId }),
      Story.view(RideSummary, ref, recorded),
      Story.streamed(RideHistory, sam.userId),
      Story.streamed(RideHistory, alex.userId),
    ),
)
