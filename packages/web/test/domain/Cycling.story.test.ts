import { Story } from '@alchemy.run/domain/Story'
import { it } from '@effect/vitest'

import { CurrentUser } from '../../src/Account/CurrentUser.context.ts'
import { GetMe } from '../../src/Account/GetMe.query.ts'
import { UserId } from '../../src/Account/User.id.ts'
import { Cycling, CyclingHandlers } from '../../src/Cycling.model.ts'
const story = Story.make(Cycling, { layer: CyclingHandlers })
const sam = { userId: UserId.make('sam'), name: 'Sam' }
const alex = { userId: UserId.make('alex'), name: 'Alex' }

it.effect('GetMe follows the current rider on every request', () =>
  story(
    Story.provide(CurrentUser, sam),
    Story.query(GetMe, {}, sam),
    Story.provide(CurrentUser, alex),
    Story.query(GetMe, {}, alex),
    Story.provide(CurrentUser, sam),
    Story.query(GetMe, {}, sam),
  ),
)
