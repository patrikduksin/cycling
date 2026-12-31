import { Stage } from 'alchemy/Stage'
import {
  APIError,
  createAuthMiddleware,
  freshSessionMiddleware,
} from 'better-auth/api'
import { bearer } from 'better-auth/plugins/bearer'
import * as Config from 'effect/Config'
import * as ConfigProvider from 'effect/ConfigProvider'
import * as Context from 'effect/Context'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Option from 'effect/Option'
import * as Redacted from 'effect/Redacted'
import * as Schema from 'effect/Schema'

import { BetterAuth } from '@alchemy.run/better-auth'

import { oauthPlugins } from './OAuthServer.ts'
import { passkeys } from './Passkeys.ts'
import { phoneAuth } from './Phone.ts'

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

const social = Effect.fn(function* (name: 'GOOGLE' | 'APPLE') {
  const id = yield* Config.option(
    Config.schema(Credential, name + '_CLIENT_ID'),
  )
  const secret = yield* Config.option(
    Config.schema(Schema.Redacted(Credential), name + '_CLIENT_SECRET'),
  )
  if (Option.isNone(id) && Option.isNone(secret)) return
  if (Option.isNone(id) || Option.isNone(secret))
    return yield* Effect.fail(
      new Config.ConfigError(
        new ConfigProvider.SourceError({
          message: `Set both ${name}_CLIENT_ID and ${name}_CLIENT_SECRET or omit both`,
        }),
      ),
    )
  return { clientId: id.value, clientSecret: Redacted.value(secret.value) }
})

const makeAuth = Effect.fn(function* ({
  prodHost,
  secret,
}: {
  prodHost: string
  secret?: Redacted.Redacted<string>
}) {
  const origin =
    (yield* Stage) === 'prod'
      ? 'https://' + prodHost
      : (yield* Config.schema(Origin, 'AUTH_BASE_URL').pipe(
          Config.withDefault(new URL('http://localhost:5173')),
        )).origin
  const google = yield* social('GOOGLE')
  const apple = yield* social('APPLE')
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
      apple &&
      request?.method === 'POST' &&
      new URL(request.url).pathname === '/api/auth/callback/apple'
        ? [origin, 'https://appleid.apple.com']
        : [origin],
    socialProviders: {
      ...(google ? { google } : {}),
      ...(apple ? { apple } : {}),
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
      phoneAuth(origin),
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
})

/** @effect-expect-leaking RuntimeContext */
export class Auth extends Context.Service<Auth>()('Cycling/Auth', {
  make: makeAuth,
}) {
  static layer = (options: Parameters<typeof makeAuth>[0]) =>
    Layer.effect(Auth, Auth.make(options))
}
