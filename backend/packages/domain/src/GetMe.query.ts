import * as Effect from 'effect/Effect'

import * as Domain from '@alchemy.run/domain'

import { CurrentUser } from './CurrentUser.context.ts'
import { Session } from './Session.middleware.ts'

export class GetMe extends Domain.Query(
  'GetMe',
  { middleware: [Session], success: CurrentUser.schema },
  {
    description:
      'Get your signed-in user ID and name. Use this ID to list your ride history.',
  },
) {}

export const GetMeLive = GetMe.toLayer(Effect.succeed(() => CurrentUser))
