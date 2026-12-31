import * as Effect from 'effect/Effect'

import * as Domain from '@alchemy.run/domain'

import { CurrentUser } from '../Account/CurrentUser.context.ts'
import { Session } from '../Account/Session.middleware.ts'
import { UserId } from '../Account/User.id.ts'
import { RideRecorded } from './RecordRide.command.ts'
import { RideNotFound } from './RideNotFound.rejection.ts'

export class RideHistory extends Domain.Stream(
  'RideHistory',
  {
    key: UserId,
    entries: [RideRecorded],
    middleware: [Session],
    rejects: [RideNotFound],
  },
  {
    description:
      'Page through your private rides using your user ID from GetMe.',
  },
) {}

export const RideHistoryLive = RideHistory.toLayer(
  Effect.succeed(
    Effect.fn(function* ({ key }) {
      if (key !== (yield* CurrentUser).userId) return yield* new RideNotFound()
    }),
  ),
)
