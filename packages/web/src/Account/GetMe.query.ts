import * as Effect from 'effect/Effect'

import * as Domain from '@alchemy.run/domain'

import { CurrentUser } from './CurrentUser.context.ts'
import { Session } from './Session.middleware.ts'

export class GetMe extends Domain.Query(
  'GetMe',
  { middleware: [Session], success: CurrentUser.schema },
  {
    description: 'Get your signed-in user ID and name.',
  },
) {}

export const GetMeLive = GetMe.toLayer(Effect.succeed(() => CurrentUser))
