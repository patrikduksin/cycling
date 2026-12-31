import * as Effect from 'effect/Effect'
import * as Schema from 'effect/Schema'
import * as HttpTraceContext from 'effect/http/HttpTraceContext'

import * as BetterAuthClient from '@alchemy.run/better-auth/Client'
import { isSafeUrlScheme } from '@better-auth/core/utils/url'
import { oauthProviderClient } from '@better-auth/oauth-provider/client'
import { passkeyClient } from '@better-auth/passkey/client'

import { Continue } from './OAuth.ts'

// The provider plugin adds the signed query to every sign-in and consent
// request. OAuth continuations also return a URL after a passkey ceremony.
const continuation = Schema.decodeUnknownEffect(
  Schema.Struct({
    url: Schema.NonEmptyString.check(Schema.makeFilter(isSafeUrlScheme)),
  }),
)

export const ContinueLive = Continue.toLayer(({ choice }) =>
  Effect.gen(function* () {
    const headers = yield* Effect.currentSpan.pipe(
      Effect.map(HttpTraceContext.toHeaders),
      Effect.orElseSucceed(() => ({})),
    )
    const phone = location.pathname === '/oauth/phone'
    if (choice === 'phone' && phone) {
      const params = new URLSearchParams(location.search)
      const payload = yield* Effect.tryPromise(async () => {
        const response = await fetch('/api/auth/phone/approve', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({
            code_challenge: params.get('code_challenge'),
          }),
        })
        if (!response.ok) throw new Error('Approval failed')
        return response.json()
      })
      const result = yield* Schema.decodeUnknownEffect(
        Schema.Struct({ code: Schema.String.check(Schema.isUUID()) }),
      )(payload)
      return {
        url:
          'computer.cycling.vana:/signin?' +
          new URLSearchParams({
            code: result.code,
            state: params.get('state') ?? '',
          }),
      }
    }
    const auth = BetterAuthClient.make({
      baseURL: location.origin,
      plugins: [passkeyClient(), oauthProviderClient()],
      disableDefaultFetchPlugins: true,
      fetchOptions: { headers: { ...headers, accept: 'application/json' } },
    })
    switch (choice) {
      case 'google':
      case 'apple':
        return yield* auth.signIn.social({
          provider: choice,
          callbackURL: location.href,
        })
      case 'allow':
      case 'deny':
        return yield* auth.oauth2.consent({ accept: choice === 'allow' })
      case 'create': {
        const result = yield* auth.passkey.addPasskey({
          context: 'sign-up',
          createSession: true,
        })
        return phone ? { url: location.href } : result
      }
      case 'passkey': {
        const result = yield* auth.signIn.passkey()
        return phone ? { url: location.href } : result
      }
      case 'phone':
        return yield* Effect.fail('Failed')
    }
  }).pipe(
    Effect.flatMap(continuation),
    Effect.flatMap(({ url }) => Effect.try(() => location.assign(url))),
    Effect.mapError(() => 'Failed' as const),
  ),
)
