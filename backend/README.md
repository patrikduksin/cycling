# Cycling backend

This Bun workspace runs independently of the site, USB bridge, sync Worker
and firmware. [Alchemy Domain](https://main.alchemy.run/domain) owns rides.
[Better Auth](https://main.alchemy.run/domain/better-auth) stores users, passkeys,
linked provider accounts and sessions in D1. A Worker hosts the model on Durable
Objects and serves its typed API and [MCP tools](https://main.alchemy.run/domain/mcp).
The [Effect UI](https://main.alchemy.run/domain/effect-ui) app in
`packages/web` serves login and consent through a second Worker. Both Workers
are part of the same [Alchemy stack](https://main.alchemy.run/domain/frontends).

## Run locally

From the repository's Nix dev shell, run these commands.

```sh
cd backend
bun install --frozen-lockfile
bun run check
```

The workspace pins all Alchemy packages to the same main snapshot. The
prepare script runs `skills sync -y` to install that version's `alchemy-domain` skill.
`bun run check` type-checks all packages and the stack with `tsc -b`, runs
Vitest (including Effect UI Stories, Scenes and Plays), and builds the web
package with Vite. These checks need no Cloudflare account or provider credentials.

Copy `.env.example` to `.env` and set the service origin and OAuth credentials.
Run `bun run dev`. Use the printed **app** origin (`http://localhost:5180`
in development) for `AUTH_BASE_URL`, provider callbacks and MCP connections.
The web Worker forwards `/api`, `/mcp` and discovery requests to the server
through a service binding. The **api** URL is the underlying server.
The dev stack keeps state under `.alchemy/`. The `prod` stage uses Cloudflare
state.

In production, keep the same public HTTPS hostname on the web Worker so
existing passkeys and OAuth clients continue to work. Start a connection
from an OAuth client. The server verifies the signed request for
`/oauth/login` or `/oauth/consent` and checks the session for consent. Only
then does the web Worker supply display data to the app. Better Auth handles
sign-in, the consent decision and redirects on that same origin.

## Sign in

### Passkeys

Use the [Better Auth passkey client](https://better-auth.com/docs/plugins/passkey)
on the web origin. Set `AUTH_BASE_URL` to a stable HTTPS origin
or use `http://localhost:5180` for development. The hostname is the WebAuthn
relying party ID. Changing it can prevent existing passkeys from working.
Alchemy migrates the passkey table in D1 with the other auth tables.

```ts
import { createAuthClient } from 'better-auth/client'

import { passkeyClient } from '@better-auth/passkey/client'

const auth = createAuthClient({ plugins: [passkeyClient()] })

// The device asks the rider to confirm.
const signUp = () =>
  auth.passkey.addPasskey({ context: 'sign-up', createSession: true })
const signIn = () => auth.signIn.passkey()
const addAnotherKey = () => auth.passkey.addPasskey()
```

Registration creates a rider and signs them in after device verification.
The response sets the same session cookie and signed `set-auth-token` header
as social sign-in. Registration requires no email or social account. Better
Auth stores a generated rider name and an unverified, non-deliverable
`@passkey.invalid` email.

Only signed-out riders can start `signUp`. Adding another passkey requires a
recent sign-in. If the session has expired, sign in again before adding the
key. Never retry enrollment as signup, which creates a separate account.

For recovery, keep a second key or explicitly link a provider after a fresh
browser sign-in with `auth.linkSocial({ provider: 'google', callbackURL: '/' })`
or its Apple equivalent. This works even when the provider email differs.
A passkey-only account has no email recovery if all its keys are lost.

### Google and Apple

Register a Google web application and an Apple Services ID. Use these exact
return URLs, replacing the example origin with the one in `AUTH_BASE_URL`.

| Provider                                                     | Return URL                                           |
| ------------------------------------------------------------ | ---------------------------------------------------- |
| [Google](https://better-auth.com/docs/authentication/google) | `https://rides.example.com/api/auth/callback/google` |
| [Apple](https://better-auth.com/docs/authentication/apple)   | `https://rides.example.com/api/auth/callback/apple`  |

Apple requires a registered HTTPS domain. Set `APPLE_CLIENT_SECRET` to the
signed client secret JWT and replace it before it expires. Keep the signing
key outside this workspace.

Signing in with the same email at another provider does not automatically
link the accounts. Alchemy generates a stable session signing secret per stage.

Start sign-in from a browser client on the same origin. Send a JSON
`POST /api/auth/sign-in/social` with `{"provider":"google","callbackURL":"/api/auth/get-session"}`
or use `"apple"`. Navigate to the returned `url` in the same browser so the
state cookie accompanies the callback. Better Auth sets an HttpOnly session
cookie. A client handling the callback response can also read the signed
session from its `set-auth-token` header. Treat that value as a secret.
`POST /api/auth/sign-out` revokes the session.

## Use the API

`RiderApi.clientHttp(origin + "/api")` speaks Effect RPC. Use the Better
Auth session cookie or `Authorization: Bearer <signed-session>` for RPC.

### Connect an MCP client

Use the web app's HTTPS origin plus `/mcp` as the server URL in the
[OpenAI plugin builder](https://developers.openai.com/plugins/build/auth).
Choose OAuth with Client ID Metadata Documents (CIMD). The Worker supports
only [MCP 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization)
over sessionless HTTP. The older registration endpoint (DCR) is disabled.

The Worker trusts [ChatGPT's client document](https://chatgpt.com/oauth/client.json)
and its signing keys by default. It validates the document dynamically,
including the registered callback. No OpenAI client secret is needed.
For another client, add its exact public HTTPS document URL and, for signed
assertions, its same-origin JWKS URL to `MCP_CLIENT_METADATA_URLS`, separated
by commas. Only list endpoints you trust. The Worker refuses redirects and
never fetches arbitrary URLs supplied by a caller.

1. An unauthenticated request gets a 401 challenge pointing to
   `/.well-known/oauth-protected-resource/mcp`. The issuer is `AUTH_BASE_URL`.
   Discover its endpoints at `/.well-known/oauth-authorization-server`.
2. The client starts authorization with PKCE S256 and passes the full MCP URL
   as `resource` at authorization and token exchange. The Worker hosts sign-in
   and consent. The client checks the returned issuer and state.
3. Use `Authorization: Bearer <access-token>` on every MCP request. The
   Worker validates the issuer, audience, expiry and tool permissions.
   MCP rejects browser sessions and signed RPC session tokens.

`rides:read` covers the rider profile, summary and history. `rides:write`
allows recording a ride. Access tokens last 15 minutes. Request
`offline_access` for rotating refresh tokens. Signing out of the browser
does not disconnect offline clients. Use the discovered revocation endpoint
to revoke a refresh token. An issued access token can remain valid until expiry.

### MCP tools

Use `RiderApi_GetMe_ask` with `{"input":{}}` to get your user ID and name.
Call `RiderApi_RecordRide_send` with a fresh UUID for each ride.

```json
{
  "input": {
    "rideId": "306ae780-63c6-40ca-aaa2-ff8555c5b067",
    "startedAt": "2026-01-02T10:00:00.000Z",
    "durationSeconds": 1800,
    "distanceMeters": 9500
  }
}
```

The signed-in user owns the ride. Only the summary is stored.
Use `RiderApi_RideSummary_get` with `{"key":"<rideId>"}` to read it.

Use `RiderApi_RideHistory_list` with
`{"key":"<userId>","order":"desc","take":20}` to page through your rides.
History follows the order in which the stream receives entries. To include a
recent write, pass its returned `stream` and `version` together as `atLeast`.
Pass the previous page’s non-null `cursor` as `after` to continue.
