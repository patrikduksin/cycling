import type { RuntimeContext } from 'alchemy'
import type { HttpEffect } from 'alchemy/Http'
import {
  APIError,
  createAuthMiddleware,
  freshSessionMiddleware,
} from 'better-auth/api'
import { bearer } from 'better-auth/plugins/bearer'
import * as Config from 'effect/Config'
import * as Context from 'effect/Context'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Redacted from 'effect/Redacted'
import * as Schema from 'effect/Schema'

import { BetterAuth, type BetterAuthApiError } from '@alchemy.run/better-auth'

import { oauthPlugins, type Provider } from './OAuthServer.ts'
import { passkeys } from './Passkeys.ts'

const Origin = Schema.URL.check(
  Schema.makeFilter(
    url =>
      url.href === url.origin + '/' &&
      !url.hostname.startsWith('[') &&
      !/^\d+\.\d+\.\d+\.\d+$/.test(url.hostname) &&
      (url.protocol === 'https:' ||
        (url.protocol === 'http:' && url.hostname === 'localhost')),
    { expected: 'an HTTPS domain origin or HTTP on localhost' },
  ),
)
const Credential = Schema.String.check(Schema.isPattern(/\S/))

/** @effect-expect-leaking RuntimeContext */
export class Auth extends Context.Service<
  Auth,
  {
    readonly origin: string
    readonly provider: Effect.Effect<Provider, never, RuntimeContext>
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
      const { plugin, cleanup } = passkeys(origin)
      const metadataUrls = yield* Config.schema(
        Schema.String,
        'MCP_CLIENT_METADATA_URLS',
      ).pipe(Config.withDefault(''))
      const auth = yield* BetterAuth({
        basePath: '/api/auth',
        baseURL: origin,
        disabledPaths: ['/token', '/oauth2/register'],
        ...(secret ? { secret } : {}),
        // Apple's browser callback is a cross-site form POST.
        trustedOrigins: request =>
          request?.method === 'POST' &&
          new URL(request.url).pathname === '/api/auth/callback/apple'
            ? [origin, 'https://appleid.apple.com']
            : [origin],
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
        account: {
          accountLinking: {
            disableImplicitLinking: true,
            allowDifferentEmails: true,
          },
        },
        hooks: {
          before: createAuthMiddleware(async ctx => {
            if (ctx.path !== '/link-social') return
            // The bearer plugin runs after this hook. Link only the browser
            // session whose freshness we check here.
            if (ctx.headers?.has('authorization'))
              throw new APIError('BAD_REQUEST', {
                code: 'BROWSER_SESSION_REQUIRED',
                message: 'Link accounts from a signed-in browser.',
              })
            await freshSessionMiddleware(ctx)
          }),
          after: cleanup,
        },
        plugins: [
          bearer({ requireSignature: true }),
          plugin,
          ...oauthPlugins(origin, metadataUrls),
        ],
        advanced: {
          // Keep the short-lived OAuth state cookie Lax for provider redirects.
          cookies: {
            session_token: {
              attributes: { httpOnly: true, sameSite: 'strict' },
            },
          },
          disableOriginCheck: false,
          disableCSRFCheck: false,
          useSecureCookies: origin.startsWith('https://'),
        },
      })
      return {
        origin,
        provider: auth.auth,
        fetch: auth.fetch,
        getSession: auth.getSession,
      }
    }),
  )
