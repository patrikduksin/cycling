import * as Layer from 'effect/Layer'

import * as Domain from '@alchemy.run/domain'

import { GetMe, GetMeLive } from './Account/GetMe.query.ts'
import {
  AppendRideHistory,
  AppendRideHistoryLive,
} from './Ride/AppendRideHistory.projection.ts'
import { Ride } from './Ride/Ride.aggregate.ts'
import { RideHistory, RideHistoryLive } from './Ride/RideHistory.stream.ts'
import { RideSummary, RideSummaryLive } from './Ride/RideSummary.view.ts'

export class Cycling extends Domain.Model('Cycling', {
  aggregates: [Ride],
  views: [RideSummary],
  projections: [AppendRideHistory],
  streams: [RideHistory],
  queries: [GetMe],
}) {}

export const CyclingHandlers = Layer.mergeAll(
  GetMeLive,
  RideSummaryLive,
  RideHistoryLive,
  AppendRideHistoryLive,
)
