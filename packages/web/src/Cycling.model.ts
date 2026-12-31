import * as Domain from '@alchemy.run/domain'

import { GetMe, GetMeLive } from './Account/GetMe.query.ts'

export class Cycling extends Domain.Model('Cycling', {
  aggregates: [],
  queries: [GetMe],
}) {}

export const CyclingHandlers = GetMeLive
