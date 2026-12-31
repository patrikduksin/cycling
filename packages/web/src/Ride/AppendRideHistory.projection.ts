import * as Effect from 'effect/Effect'

import * as Domain from '@alchemy.run/domain'

import { UserId } from '../Account/User.id.ts'
import { RideRecorded } from './RecordRide.command.ts'
import { Ride } from './Ride.aggregate.ts'
import { RideHistory } from './RideHistory.stream.ts'

export class AppendRideHistory extends Domain.Projection('AppendRideHistory', {
  from: [Ride],
  key: UserId,
  keyOf: { RideRecorded: ({ event }) => event.ownerId },
  on: [RideRecorded],
  writes: [RideHistory],
}) {}

export const AppendRideHistoryLive = AppendRideHistory.toLayer(
  Effect.gen(function* () {
    const history = yield* RideHistory
    return Effect.fn(function* (batch) {
      for (const input of batch) yield* history.append(input, input.event)
    })
  }),
)
