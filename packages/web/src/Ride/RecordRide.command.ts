import * as Schema from 'effect/Schema'

import * as Domain from '@alchemy.run/domain'

import { Session } from '../Account/Session.middleware.ts'
import { UserId } from '../Account/User.id.ts'
import { RideId } from './Ride.id.ts'

const StartedAt = Schema.String.check(
  Schema.isPattern(/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z$/),
  Schema.makeFilter(
    (value: string) => {
      // Reject invalid calendar dates that JavaScript would roll into the next month.
      const date = new Date(value)
      return (
        Number.isFinite(date.getTime()) &&
        date.toISOString().slice(0, 19) === value.slice(0, 19)
      )
    },
    {
      expected: 'a valid ISO 8601 UTC timestamp ending in Z',
      toJsonSchema: () => ({ format: 'date-time' }),
    },
  ),
).annotate({ examples: ['2026-03-01T08:00:00Z', '2026-01-21T19:11:23.123Z'] })

const fields = {
  rideId: RideId,
  startedAt: StartedAt,
  durationSeconds: Schema.Int.check(Schema.isGreaterThan(0)),
  distanceMeters: Schema.Int.check(Schema.isGreaterThanOrEqualTo(0)),
}

export class RideUnavailable extends Domain.Rejection('RideUnavailable') {}

export class RideRecorded extends Domain.Event('RideRecorded', {
  ...fields,
  ownerId: UserId,
}) {}

export class RecordRide extends Domain.Command(
  'RecordRide',
  {
    middleware: [Session],
    input: fields,
    reply: { ownerId: Schema.NullOr(UserId) },
    events: [RideRecorded],
    rejects: [RideUnavailable],
  },
  {
    description:
      'Record a private ride with a new UUID, UTC start time ending in Z, duration in seconds and distance in meters.',
  },
) {}
