import {
  APIError,
  createAuthEndpoint,
  freshSessionMiddleware,
} from 'better-auth/api'
import { setSessionCookie } from 'better-auth/cookies'
import * as Schema from 'effect/Schema'

import type { Provider } from './OAuthServer.ts'

const challenge = Schema.String.check(Schema.isPattern(/^[\w-]{43}$/))
const proof = Schema.String.check(Schema.isPattern(/^[\w~-]{43,128}$/))
const uuid = Schema.String.check(Schema.isUUID())
const metadata = { noStore: true }

export async function phonePage(auth: Provider, url: URL, name?: string) {
  const params = url.searchParams
  if (
    params.size !== 2 ||
    !Schema.is(challenge)(params.get('code_challenge')) ||
    !Schema.is(uuid)(params.get('state'))
  )
    return new Response('Start sign-in from VANA.', { status: 400 })
  const { socialProviders } = await auth.$context
  return Response.json(
    name === undefined
      ? {
          _tag: 'Login',
          host: 'VANA on iPhone',
          providers: socialProviders.map(provider => provider.id),
        }
      : { _tag: 'Phone', name },
    { headers: { 'cache-control': 'no-store' } },
  )
}

export function phoneAuth(origin: string) {
  return {
    id: 'vana-phone',
    endpoints: {
      approvePhone: createAuthEndpoint(
        '/phone/approve',
        {
          method: 'POST',
          metadata,
          use: [freshSessionMiddleware],
          body: Schema.toStandardSchemaV1(
            Schema.Struct({ code_challenge: challenge }),
          ),
        },
        async ctx => {
          if (
            ctx.request?.headers.get('origin') !== origin ||
            ctx.request.headers.has('authorization')
          )
            throw new APIError('FORBIDDEN')
          const code = crypto.randomUUID()
          await ctx.context.internalAdapter.createVerificationValue({
            identifier: 'phone:' + code + ':' + ctx.body.code_challenge,
            value: ctx.context.session.session.token,
            expiresAt: new Date(Date.now() + 60_000),
          })
          return ctx.json({ code })
        },
      ),
      exchangePhone: createAuthEndpoint(
        '/phone/exchange',
        {
          method: 'POST',
          metadata,
          body: Schema.toStandardSchemaV1(
            Schema.Struct({ code: uuid, code_verifier: proof }),
          ),
        },
        async ctx => {
          if (
            ctx.request?.headers.has('cookie') ||
            ctx.request?.headers.has('origin') ||
            ctx.request?.headers.has('authorization')
          )
            throw new APIError('FORBIDDEN')
          const hash = await crypto.subtle.digest(
            'SHA-256',
            new TextEncoder().encode(ctx.body.code_verifier),
          )
          const key = btoa(String.fromCharCode(...new Uint8Array(hash)))
            .replaceAll('+', '-')
            .replaceAll('/', '_')
            .replace(/=+$/, '')
          const db = ctx.context.internalAdapter
          const grant = await db.consumeVerificationValue(
            'phone:' + ctx.body.code + ':' + key,
          )
          const browser = grant && (await db.findSession(grant.value))
          if (!browser || browser.session.expiresAt.getTime() <= Date.now())
            throw new APIError('UNAUTHORIZED')
          const { user } = browser
          const session = await db.createSession(user.id)
          await setSessionCookie(ctx, { session, user })
          return ctx.json({ id: user.id, name: user.name })
        },
      ),
    },
  }
}
