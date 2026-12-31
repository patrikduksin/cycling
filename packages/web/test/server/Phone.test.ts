import * as Effect from 'effect/Effect'
import * as Schema from 'effect/Schema'
import { afterEach, vi } from 'vitest'

import { expect, it } from '@effect/vitest'

import { mockProviders, signIn } from './AuthFixture.ts'
import { handler, origin, world } from './World.ts'

afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

it.live(
  'phone approval requires a fresh browser session and expires with the code or browser session',
  () =>
    Effect.gen(function* () {
      const handle = yield* handler
      yield* Effect.promise(() => mockProviders(handle))
      yield* Effect.promise(async () => {
        vi.useFakeTimers({ toFake: ['Date'] })
        const { cookie, token } = await signIn(handle, 'google')
        const verifier = crypto.randomUUID() + crypto.randomUUID()
        const digest = await crypto.subtle.digest(
          'SHA-256',
          new TextEncoder().encode(verifier),
        )
        const code_challenge = Buffer.from(digest).toString('base64url')
        const post = (
          path: string,
          headers: Record<string, string>,
          body: object,
        ) =>
          handle(
            new Request(origin + '/api/auth/' + path, {
              method: 'POST',
              headers: { ...headers, 'content-type': 'application/json' },
              body: JSON.stringify(body),
            }),
          )
        const approve = (headers: Record<string, string>) =>
          post('phone/approve', headers, { code_challenge })
        const approved = async () =>
          Schema.decodeUnknownSync(
            Schema.Struct({ code: Schema.NonEmptyString }),
          )(await (await approve({ cookie, origin })).json()).code
        const exchange = (code: string, headers: Record<string, string> = {}) =>
          post('phone/exchange', headers, { code, code_verifier: verifier })
        expect((await approve({ origin })).status).toBe(401)
        expect((await approve({ cookie })).status).toBe(403)
        expect(
          (await approve({ authorization: 'Bearer ' + token, origin })).status,
        ).toBe(403)
        const code = await approved()
        expect((await exchange(code, { cookie })).status).toBe(403)
        expect((await exchange(code, { origin })).status).toBe(403)
        vi.setSystemTime(Date.now() + 61000)
        expect((await exchange(code)).status).toBe(401)
        const revoked = await approved()
        expect((await post('sign-out', { cookie, origin }, {})).status).toBe(
          200,
        )
        expect((await exchange(revoked)).status).toBe(401)
      })
    }).pipe(Effect.scoped, Effect.provide(world())),
)
