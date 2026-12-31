import { expect } from 'bun:test'
import * as Effect from 'effect/Effect'

import * as Test from '@alchemy.run/test/Bun'

import Stack, { providers } from '../../../alchemy.run.ts'

process.env.ALCHEMY_TEST_DEV = '1'
const invalid = process.env.AGENT_TOKEN === 'short-token'
const { test, beforeAll, afterAll, deploy, destroy } = Test.make({
  providers,
  stage: invalid ? 'offline_short' : 'offline',
  dev: true,
})
const stack = beforeAll(deploy(Stack))
afterAll(destroy(Stack))

const run = (args: string[], env = process.env) =>
  Effect.promise(async signal => {
    const child = Bun.spawn([process.execPath, ...args], {
      env,
      signal,
      stdout: 'inherit',
      stderr: 'inherit',
    })
    expect(await child.exited).toBe(0)
  })

test(
  'USB bridge',
  Effect.gen(function* () {
    const { relay } = yield* stack
    const smoke = 'packages/web/src/Usb/relay/test/smoke.ts'
    if (invalid) {
      yield* run([smoke, relay, '--bad-token'])
      return
    }
    yield* run([smoke, relay])
    yield* run(['packages/dev/remote/test/e2e-relay.ts', relay])
    const dist = process.env.E2E_DIST
    if (dist) {
      yield* run(
        [
          'vite',
          'build',
          'packages/web/src/Usb/site',
          '--outDir',
          dist,
          '--emptyOutDir',
        ],
        {
          ...process.env,
          VITE_RELAY_URL: relay,
        },
      )
      yield* run(['packages/dev/remote/test/e2e-page.ts', relay])
    }
  }),
  { timeout: 240_000 },
)

test.skipIf(invalid)(
  'R2 sync',
  Effect.gen(function* () {
    const { sync } = yield* stack
    yield* run(['test', 'packages/web/src/Sync/test/sync.test.ts'], {
      ...process.env,
      SYNC_URL: sync,
    })
  }),
  { timeout: 120_000 },
)
