import { verifyOAuthQueryParams } from '@better-auth/oauth-provider'

import { type Provider, scopes } from './OAuthServer.ts'

export async function oauthContext(auth: Provider, url: URL, name?: string) {
  const { secret, socialProviders } = await auth.$context
  const client = url.searchParams.get('client_id')
  if (!client || !(await verifyOAuthQueryParams(url.search.slice(1), secret)))
    return new Response('Invalid or expired connection request.', {
      status: 400,
    })
  const consent = url.pathname === '/oauth/consent'
  if (consent && !name)
    return new Response('Sign in again from your client.', { status: 401 })
  const permissions = new Set(url.searchParams.get('scope')?.split(' '))
  return Response.json(
    consent
      ? {
          _tag: 'Consent',
          host: new URL(client).host,
          name,
          permissions: Object.entries(scopes)
            .filter(([id]) => permissions.has(id))
            .map(([, label]) => label),
        }
      : {
          _tag: 'Login',
          host: new URL(client).host,
          providers: socialProviders.map(provider => provider.id),
        },
    { headers: { 'Cache-Control': 'no-store' } },
  )
}
