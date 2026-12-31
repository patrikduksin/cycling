import { expect } from 'bun:test'
import * as Effect from 'effect/Effect'
import * as HttpClient from 'effect/http/HttpClient'

import * as Test from '@alchemy.run/test/Bun'

import Stack, { providers } from '../../../alchemy.run.ts'
import { badToken, RelayUrl } from './Relay.ts'

Object.assign(process.env, {
  AGENT_TOKEN: 'short-token',
  SYNC_TOKEN: 'short-token',
  ALCHEMY_TEST_DEV: '1',
})
const { test, beforeAll, afterAll, deploy, destroy } = Test.make({
  providers,
  stage: 'invalid_credentials',
  dev: true,
})
const stack = beforeAll(deploy(Stack))
afterAll(destroy(Stack))

test(
  'short credentials allow a waiting visitor but deny technicians and phone uploads',
  Effect.gen(function* () {
    const { relay, sync } = yield* stack
    yield* Effect.scoped(badToken).pipe(Effect.provideService(RelayUrl, relay))
    const response = yield* HttpClient.get(new URL('/v1/rides', sync), {
      headers: { authorization: 'Bearer short-token' },
    })
    expect(response.status).toBe(401)
  }),
)
