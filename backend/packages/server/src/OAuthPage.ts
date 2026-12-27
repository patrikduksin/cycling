import { verifyOAuthQueryParams } from '@better-auth/oauth-provider'

import { type Provider, scopes } from './McpAuth.ts'

const script = `
const query = location.search.slice(1)
async function post(path, body) {
  const result = await fetch('/api/auth/' + path, {
    method: 'POST',
    headers: {'Content-Type': 'application/json', Accept: 'application/json'},
    body: JSON.stringify({...body, oauth_query: query})
  })
  if (!result.ok) throw Error()
  const { url } = await result.json()
  if (!url) throw Error()
  location.assign(url)
}

async function act(choice) {
  if (choice === 'allow' || choice === 'deny') {
    return post('oauth2/consent', {accept: choice === 'allow'})
  }
  if (choice === 'google' || choice === 'apple') {
    return post('sign-in/social', {provider: choice, callbackURL: location.href})
  }
  const register = choice === 'create'
  const response = await fetch('/api/auth/passkey/' + (register
    ? 'generate-register-options?context=sign-up' : 'generate-authenticate-options'))
  if (!response.ok) throw Error()
  const options = await response.json()
  const credential = register
    ? await navigator.credentials.create({publicKey: PublicKeyCredential.parseCreationOptionsFromJSON(options)})
    : await navigator.credentials.get({publicKey: PublicKeyCredential.parseRequestOptionsFromJSON(options)})
  await post(register ? 'passkey/verify-registration' : 'passkey/verify-authentication',
    {response: credential.toJSON(), createSession: register})
}

const buttons = document.querySelectorAll('button')
for (const button of buttons) button.onclick = async () => {
  for (const item of buttons) item.disabled = true
  try { await act(button.value) }
  catch {
    document.querySelector('[role=alert]').textContent = 'Could not continue. Try again or restart the connection from your client.'
    for (const item of buttons) item.disabled = false
  }
}
`

const login = `
<button value="passkey">Sign in with a passkey</button>
<button value="google">Continue with Google</button>
<button value="apple">Continue with Apple</button>
<button value="create">Create an account with a passkey</button>`

const escape = (value: string) =>
  value.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;')

export async function oauthPage(auth: Provider, url: URL, name?: string) {
  const { secret } = await auth.$context
  const client = url.searchParams.get('client_id')
  if (!client || !(await verifyOAuthQueryParams(url.search.slice(1), secret)))
    return new Response('Invalid or expired connection request.', {
      status: 400,
    })
  const consent = url.pathname === '/oauth/consent'
  if (consent && !name)
    return new Response('Sign in again from your client.', { status: 401 })
  const permissions = new Set(url.searchParams.get('scope')?.split(' '))
  const list = Object.entries(scopes)
    .filter(([id]) => permissions.has(id))
    .map(([, label]) => `<li>${label}</li>`)
    .join('')
  const nonce = crypto.randomUUID()
  const title = consent ? 'Allow access?' : 'Sign in to Cycling'
  const host = escape(new URL(client).host)
  const body = consent
    ? `<p>Signed in as <strong>${escape(name ?? '')}</strong></p>
       <p><strong>${host}</strong> wants permission to</p><ul>${list}</ul>
       <button value="allow">Allow access</button><button value="deny">Cancel</button>`
    : `<p>Connect your rider account to <strong>${host}</strong>.</p>${login}`
  return new Response(
    `<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>${title} · Cycling</title>
<style nonce="${nonce}">
body{background:#f4f6f1;color:#172019;font:1rem/1.5 system-ui;margin:0}
main{max-width:23rem;margin:10vh auto;padding:2rem} h1{line-height:1.15;letter-spacing:-.04em}
small{font-weight:750;letter-spacing:.13em} strong{overflow-wrap:anywhere}
button{color:inherit;background:white;font:inherit;font-weight:600;cursor:pointer;width:100%;padding:.85rem;border:1px solid #ccd4ca;border-radius:.8rem;margin:.35rem 0}
button:first-of-type{background:#18432e;color:white} button:disabled{opacity:.55}
[role=alert]{color:#92350e}
</style><main><small>CYCLING</small><h1>${title}</h1>${body}
<p role="alert"></p></main><script nonce="${nonce}">${script}</script></html>`,
    {
      headers: {
        'Content-Type': 'text/html; charset=utf-8',
        'Cache-Control': 'no-store',
        'Referrer-Policy': 'no-referrer',
        'Content-Security-Policy': `default-src 'none'; script-src 'nonce-${nonce}'; style-src 'nonce-${nonce}'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'`,
      },
    },
  )
}
