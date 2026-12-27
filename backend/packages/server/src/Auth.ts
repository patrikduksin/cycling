import type { RuntimeContext } from 'alchemy'
import type { HttpEffect } from 'alchemy/Http'
import { bearer } from 'better-auth/plugins/bearer'
import * as Config from 'effect/Config'
import * as Context from 'effect/Context'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Redacted from 'effect/Redacted'
import * as Schema from 'effect/Schema'

import { BetterAuth, type BetterAuthApiError } from '@alchemy.run/better-auth'

import { passkeys } from './Passkeys.ts'

const Origin = Schema.URL.check(
  Schema.makeFilter(
    url =>
      url.href === url.origin + '/' &&
      (url.protocol === 'https:' ||
        (url.protocol === 'http:' &&
          ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname))),
    { expected: 'an HTTPS origin or a loopback HTTP origin' },
  ),
)
const Credential = Schema.String.check(Schema.isPattern(/\S/))

/** @effect-expect-leaking RuntimeContext */
export class Auth extends Context.Service<
  Auth,
  {
    readonly origin: string
    readonly fetch: HttpEffect<RuntimeContext>
    readonly getSession: (headers: Headers) => Effect.Effect<
      {
        readonly user: { readonly id: string; readonly name: string }
        readonly session: { readonly expiresAt: Date }
      } | null,
      BetterAuthApiError,
      RuntimeContext
    >
  }
>()('Cycling/Auth') {}

export const authLayer = (secret?: Redacted.Redacted<string>) =>
  Layer.effect(
    Auth,
    Effect.gen(function* () {
      const { origin } = yield* Config.schema(Origin, 'AUTH_BASE_URL')
      const auth = yield* BetterAuth({
        basePath: '/api/auth',
        baseURL: origin,
        ...(secret ? { secret } : {}),
        // Apple's browser callback is a cross-site form POST.
        trustedOrigins: [origin, 'https://appleid.apple.com'],
        socialProviders: {
          google: {
            clientId: yield* Config.schema(Credential, 'GOOGLE_CLIENT_ID'),
            clientSecret: Redacted.value(
              yield* Config.schema(
                Schema.Redacted(Credential),
                'GOOGLE_CLIENT_SECRET',
              ),
            ),
          },
          apple: {
            clientId: yield* Config.schema(Credential, 'APPLE_CLIENT_ID'),
            clientSecret: Redacted.value(
              yield* Config.schema(
                Schema.Redacted(Credential),
                'APPLE_CLIENT_SECRET',
              ),
            ),
          },
        },
        account: { accountLinking: { disableImplicitLinking: true } },
        plugins: [bearer({ requireSignature: true }), passkeys(origin)],
        advanced: {
          disableOriginCheck: false,
          disableCSRFCheck: false,
          useSecureCookies: origin.startsWith('https://'),
        },
      })
      return { origin, fetch: auth.fetch, getSession: auth.getSession }
    }),
  )
