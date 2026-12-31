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

it.effect('uses the current session for identity, ownership and history', () =>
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
