import * as Schema from 'effect/Schema'

import * as Domain from '@alchemy.run/domain'

import { UserId } from './User.id.ts'

export class CurrentUser extends Domain.RequestContext<CurrentUser>()(
  'Cycling/CurrentUser',
  Schema.Struct({ userId: UserId, name: Schema.String }),
) {}
