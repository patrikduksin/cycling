import * as Effect from 'effect/Effect'

import * as Verify from '@alchemy.run/domain/Verify'
import * as NodeServices from '@effect/platform-node/NodeServices'
import { it } from '@effect/vitest'

import { CurrentUser } from '../../src/Account/CurrentUser.context.ts'
import { Cycling, CyclingHandlers } from '../../src/Cycling.model.ts'
import { RiderApi } from '../../src/RiderApi.api.ts'

it.effect(
  'proves the ride transitions and checks summary and history routing',
  () =>
    Verify.model(Cycling, {
      apis: [RiderApi],
      contexts: [CurrentUser],
      real: { layer: CyclingHandlers },
      require: {
        proved: [
          'Ride.RecordedOnlyOnce',
          'Ride.KeepsRecordedOwner',
          'Ride.RecordsSubmittedRide',
        ],
      },
      lock: './Cycling.lock.json',
    }).pipe(Effect.provide(NodeServices.layer)),
  120_000,
)
