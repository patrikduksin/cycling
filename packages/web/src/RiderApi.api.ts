import * as Domain from '@alchemy.run/domain'

import { Cycling } from './Cycling.model.ts'

export class RiderApi extends Domain.Api(
  'RiderApi',
  {
    model: Cycling,
    commands: ['RecordRide'],
    queries: ['GetMe'],
    views: ['RideSummary'],
    streams: ['RideHistory'],
  },
  { description: 'Record and read your private cycling rides.' },
) {}
