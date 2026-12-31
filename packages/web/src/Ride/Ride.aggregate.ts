import * as Effect from 'effect/Effect'
import * as Schema from 'effect/Schema'

import * as Domain from '@alchemy.run/domain'

import { CurrentUser } from '../Account/CurrentUser.context.ts'
import { UserId } from '../Account/User.id.ts'
import {
  RecordRide,
  RideRecorded,
  RideUnavailable,
} from './RecordRide.command.ts'
import { RideId } from './Ride.id.ts'

export class Ride extends Domain.Aggregate('Ride', {
  id: RideId,
  state: Schema.Union([
    Schema.TaggedStruct('Unrecorded', {}),
    Schema.TaggedStruct('Recorded', { ownerId: UserId }),
  ]),
  initial: { _tag: 'Unrecorded' },
  commands: [RecordRide],
  keyOf: command => command.rideId,
  decide: {
    RecordRide: Effect.fn(function* (state, command) {
      if (state._tag === 'Recorded') return yield* new RideUnavailable()
      const ownerId = (yield* CurrentUser).userId
      return [
        new RideRecorded({
          rideId: command.rideId,
          startedAt: command.startedAt,
          durationSeconds: command.durationSeconds,
          distanceMeters: command.distanceMeters,
          ownerId,
        }),
      ]
    }),
  },
  evolve: {
    RideRecorded: (_, event) => ({
      _tag: 'Recorded' as const,
      ownerId: event.ownerId,
    }),
  },
  reply: {
    RecordRide: state => ({
      ownerId: state._tag === 'Recorded' ? state.ownerId : null,
    }),
  },
}) {}
