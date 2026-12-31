import * as Domain from '@alchemy.run/domain'

import { Cycling } from './Cycling.model.ts'

export class RiderApi extends Domain.Api(
  'RiderApi',
  { model: Cycling, queries: ['GetMe'] },
  { description: 'Read your signed-in rider profile.' },
) {}
