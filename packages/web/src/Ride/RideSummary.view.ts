import * as Effect from 'effect/Effect'
import * as Schema from 'effect/Schema'

import * as Domain from '@alchemy.run/domain'

import { CurrentUser } from '../Account/CurrentUser.context.ts'
import { Session } from '../Account/Session.middleware.ts'
import { RideRecorded } from './RecordRide.command.ts'
import { Ride } from './Ride.aggregate.ts'
import { RideNotFound } from './RideNotFound.rejection.ts'

export class RideSummary extends Domain.View(
  'RideSummary',
  {
    from: [Ride],
    key: Ride,
    middleware: [Session],
    rejects: [RideNotFound],
    state: Schema.NullOr(RideRecorded),
    initial: null,
    evolve: { RideRecorded: (_, event) => event },
  },
  { description: 'Get one of your private rides by its UUID.' },
) {}

export const RideSummaryLive = RideSummary.toLayer(
  Effect.succeed(
    Effect.fn(function* (_request, summary) {
      if (summary?.ownerId !== (yield* CurrentUser).userId)
        return yield* new RideNotFound()
    }),
  ),
)
