import { jwt } from 'better-auth/plugins/jwt'
import type * as Effect from 'effect/Effect'

import { cimd } from '@better-auth/cimd'
import { mcp, requireMcpAuth } from '@better-auth/mcp'

import { bikeAuthorization, bikePath, bikeScopes } from '../Bike/BikeAuth.ts'
import type { Auth } from './Auth.ts'

export type Provider = Effect.Success<Auth['Service']['provider']>

export const scopes = {
  'rides:read': 'Read your rider profile',
  'fits:read': 'Download your FIT files, including location and sensor data',
  'rides:write': 'Upload FIT files to your account',
  offline_access: 'Keep access when you are away',
}
const tools = new Map([
  ['RiderApi_GetMe_ask', 'rides:read'],
  ['RiderApi_GetFit', 'fits:read'],
  ['RiderApi_ListFits', 'fits:read'],
  ['RiderApi_UploadFit', 'rides:write'],
])

export const toolScopes = (name: string) => {
  const scope = tools.get(name)
  return scope ? [scope] : ['rides:read', 'fits:read', 'rides:write']
}

export function oauthPlugins(origin: string, extraUrls: string) {
  // Only fetch operator-trusted HTTPS endpoints. A Worker cannot pin DNS
  // with the Node transport, and client documents can also point to JWKS.
  const allowed = new Set([
    'https://chatgpt.com/oauth/client.json',
    ...extraUrls
      .split(',')
      .map(url => url.trim())
      .filter(Boolean),
  ])
  const resources = new Set([...allowed, 'https://chatgpt.com/oauth/jwks.json'])
  return [
    jwt({ jwt: { issuer: origin }, disableSettingJwtHeader: true }),
    mcp({
      resource: origin + '/mcp',
      resources: [
        {
          identifier: origin + bikePath,
          allowedScopes: bikeScopes,
        },
      ],
      loginPage: '/oauth/login',
      consentPage: '/oauth/consent',
      grantTypes: ['authorization_code', 'refresh_token'],
      scopes: Object.keys(scopes),
      advertisedMetadata: {
        token_endpoint_auth_methods_supported: ['none', 'private_key_jwt'],
      },
      accessTokenExpiresIn: 900,
      clientPrivileges: () => false,
      resourcePrivileges: () => false,
    }),
    bikeAuthorization(origin),
    cimd({
      metadataProfile: 'mcp-2026-07-28',
      isMetadataDocumentUrlAllowed: url => allowed.has(url),
      async fetchClientMetadataResource(input, init) {
        const request = new Request(input, init)
        if (
          !resources.has(request.url) ||
          new URL(request.url).protocol !== 'https:' ||
          !['GET', 'HEAD'].includes(request.method)
        )
          throw new Error('Untrusted client metadata URL')
        return fetch(request, { redirect: 'error' })
      },
    }),
  ]
}

export type Rider = { id: string; name: string; expiresAt: Date }

export async function authenticateRider(
  auth: Provider,
  origin: string,
  path: '/mcp' | typeof bikePath,
  request: Request,
) {
  const bike = path === bikePath
  const method = request.headers.get('mcp-method')
  const name = request.headers.get('mcp-name') ?? ''
  let rider: Rider | undefined
  const verify = requireMcpAuth(
    auth,
    async (_, claims) => {
      const ctx = await auth.$context
      if (!claims.sub || !claims.exp || typeof claims.azp !== 'string')
        return new Response(null, { status: 401 })
      if (
        bike &&
        !(await ctx.adapter.findOne({
          model: 'oauthClient',
          where: [
            { field: 'clientId', value: claims.azp },
            { field: 'userId', value: claims.sub },
            { field: 'bikeState', operator: 'starts_with', value: 'approved:' },
            { field: 'disabled', value: false },
          ],
        }))
      )
        return new Response(null, { status: 401 })
      const user = await ctx.internalAdapter.findUserById(claims.sub)
      if (!user) return new Response(null, { status: 401 })
      rider = {
        id: user.id,
        name: user.name,
        expiresAt: new Date(claims.exp * 1000),
      }
      return new Response(null, { status: 204 })
    },
    {
      issuer: origin,
      resource: origin + path,
      challengeScopes: bike ? ['rides:write'] : Object.keys(scopes),
      // Effect validates both routing headers against the decoded RPC payload.
      requiredScopes: bike
        ? ['rides:write']
        : method === 'tools/call'
          ? toolScopes(name)
          : [],
    },
  )
  const response = await verify(request)
  if (rider) return rider
  if (!bike) return response
  const forbidden = response.status === 403
  return Response.json(
    { error: forbidden ? 'insufficient_scope' : 'invalid_token' },
    {
      status: forbidden ? 403 : 401,
      headers: {
        'cache-control': 'no-store',
        'www-authenticate': forbidden
          ? 'Bearer error="insufficient_scope", scope="rides:write"'
          : 'Bearer',
      },
    },
  )
}
