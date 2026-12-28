import { exportJWK, generateKeyPair, SignJWT } from 'jose'
import assert from 'node:assert/strict'

export async function providers() {
  const { privateKey, publicKey } = await generateKeyPair('RS256')
  const key = await exportJWK(publicKey)
  return async (req: Request) => {
    const url = new URL(req.url)
    if (url.pathname === '/oauth2/v3/certs' || url.pathname === '/auth/keys') {
      return Response.json({ keys: [{ ...key, kid: 'test' }] })
    }
    const provider = new URLSearchParams(await req.text()).get('code')
    assert.ok(provider)
    assert.equal(
      req.url,
      provider === 'google'
        ? 'https://oauth2.googleapis.com/token'
        : 'https://appleid.apple.com/auth/token',
    )
    const idToken = await new SignJWT({
      email: provider + '@example.com',
      email_verified: true,
      name: provider,
    })
      .setProtectedHeader({ alg: 'RS256', kid: 'test' })
      .setIssuer(
        provider === 'google'
          ? 'https://accounts.google.com'
          : 'https://appleid.apple.com',
      )
      .setSubject(provider)
      .setAudience(provider + '-test')
      .setIssuedAt()
      .setExpirationTime('5m')
      .sign(privateKey)
    return Response.json({
      access_token: 'mock',
      id_token: idToken,
      token_type: 'Bearer',
    })
  }
}
