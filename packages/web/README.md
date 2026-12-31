# Cycling web

[Alchemy Domain](https://main.alchemy.run/domain) owns the ride model in
[`src/Cycling.model.ts`](src/Cycling.model.ts). The
[`RiderApi`](src/RiderApi.api.ts) serves rides through Effect RPC, MCP and
bike uploads. [`CyclingWorker`](src/CyclingWorker.ts) hosts that model on
Durable Objects and stores [Better Auth](https://main.alchemy.run/domain/better-auth)
accounts, passkeys and sessions in D1. The [Effect UI](https://main.alchemy.run/domain/effect-ui)
app in [`src/ui`](src/ui) serves rider sign-in, consent and [USB sharing](src/Usb/README.md). The
[root stack](../../alchemy.run.ts) binds its Worker to the API.

## Run locally

From the repository root in the Nix dev shell, run

```sh
bun install --frozen-lockfile
bun alchemy dev --stage "dev_${USER}_$(basename "$PWD")"
```

Open `/` for the rider app or `/connect` to share a USB device (`http://localhost:5173`
in development, `https://cycling.computer` in production). Use that
origin for provider callbacks and MCP connections. The app forwards
`/api`, `/mcp` and discovery requests to the API through a service binding.
The API verifies the signed request for `/oauth/login` or `/oauth/consent`
before the app displays the client, account or requested permissions.

Passkeys work without social provider credentials. To enable Google or Apple,
copy the relevant entries from [`.env.example`](../../.env.example) to
`.env`. Supply both a client ID and a secret for each enabled provider.
The server rejects incomplete pairs. The login page only offers configured
providers.

## Verify the app

Run `bun run check` from the root in `nix develop .#python`. Leave port
5173 free. This builds the site, runs the stories and checks
OAuth and passkeys in Chromium with a virtual authenticator. No cloud
credentials or physical device are needed.

Write each story around a rider, visitor or technician. Exercise a complete
operation, including what happens if the caller retries or loses access.

- [Domain stories](https://main.alchemy.run/domain/testing-models) use
  `Story.make` with the production handlers to check recorded events,
  replies, views and per-rider history. [API stories](https://main.alchemy.run/domain/testing-apis)
  use signed-in clients and Better Auth in memory.
- Use Effect UI `Story` for message sequences, `HtmlScene` for controls
  and rendered state, and `HtmlPlay` for mounted flows with live services.
- [Stack stories](https://main.alchemy.run/testing/testing-a-stack) run
  with `bun test packages/web/test/integ.test.ts`. One local deployment
  serves the rider API, the site, WebSockets and R2. The tests pair a bike,
  sync rides, revoke access, and run a simulated firmware update through
  Chromium and the remote agent. The harness tears the stack down afterward.
  A separate deployment checks that short credentials deny access.
- `sh packages/web/test/offline.sh` isolates the stack stories in a Linux
  loopback namespace with a temporary home. Set `E2E_SHOTS` to a directory
  to retain USB screenshots.

For a real Cloudflare deployment of the rider stories only, set
`CYCLING_TEST_CLOUD=1` and `AUTH_BASE_URL` to the test app's public origin
when running the integration file. It creates and destroys resources in
the `cycling_integ_cloud` stage.

## Sign in

### Passkeys

The OAuth UI uses [Alchemy’s Better Auth client](https://main.alchemy.run/domain/better-auth)
with the passkey and OAuth provider plugins. The provider plugin preserves the
signed `oauth_query` through sign-in and consent. Production uses the fixed origin
`https://cycling.computer`. Non-production stages accept an
`AUTH_BASE_URL` override. The hostname is the WebAuthn
relying party ID. Changing it can prevent existing passkeys from working.
Alchemy migrates the passkey table in D1 with the other auth tables.

```ts
import * as BetterAuthClient from '@alchemy.run/better-auth/Client'
import { oauthProviderClient } from '@better-auth/oauth-provider/client'
import { passkeyClient } from '@better-auth/passkey/client'

const auth = BetterAuthClient.make({
  plugins: [passkeyClient(), oauthProviderClient()],
})

// Run the chosen Effect from a UI command. The device asks for confirmation.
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

Register a Google web application or an Apple Services ID with the
corresponding production return URL. For a test stage substitute its app origin.

| Provider                                                     | Return URL                                          |
| ------------------------------------------------------------ | --------------------------------------------------- |
| [Google](https://better-auth.com/docs/authentication/google) | `https://cycling.computer/api/auth/callback/google` |
| [Apple](https://better-auth.com/docs/authentication/apple)   | `https://cycling.computer/api/auth/callback/apple`  |

Apple requires a registered HTTPS domain. Set `APPLE_CLIENT_SECRET` to the
signed client secret JWT and replace it before it expires. Keep the signing
key outside this workspace.

Signing in with the same email at another provider does not automatically
link the accounts. Alchemy generates a stable session signing secret per stage.

Start sign-in from a browser client on the same origin. Send a JSON
`POST /api/auth/sign-in/social` with `{"provider":"google","callbackURL":"/api/auth/get-session"}`
or use `"apple"`. Navigate to the returned `url` in the same browser so the
state cookie accompanies the callback.

The [session cookie](https://main.alchemy.run/domain/sessions) uses `HttpOnly`
and `SameSite=Strict`, plus `Secure` on HTTPS. Only local development can use
HTTP. The short-lived OAuth state cookie retains `SameSite=Lax` for top-level
callback navigation. The server trusts Apple's origin only for the form POST
to `/api/auth/callback/apple`. Better Auth redirects that POST to a callback GET.
For a successful callback navigation that sets the session,
the web Worker returns a non-cacheable page that refreshes to the same-origin
destination. This lets the browser send the Strict cookie on the consent request.

A client handling the API callback response can also read the signed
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
   `/.well-known/oauth-protected-resource/mcp`. The issuer is the app origin.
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

### MCP results

Each [external tool](https://main.alchemy.run/domain/mcp#limits) selects its
own response fields. A write returns a receipt with `stream`, `version` and an
optional `sig`. A summary returns `value`. A history page returns `entries`
and `cursor`. Each entry's `event` has the four submitted ride fields and
`ownerId`. Both reads accept `where` filters on those fields. Internal event
tags, envelopes and commit data stay private.

## Bike authorization

The backend supports [RFC 8628 with a companion app](https://www.rfc-editor.org/rfc/rfc8628.html#section-6.2).
Better Auth issues device codes and handles polling, token exchange and refresh.
The phone API below replaces browser verification. It requires a signed Better
Auth session in `Authorization: Bearer <signed-session>` and no cookies.
The current app and firmware do not call these endpoints yet.

The backend can verify the account, pairing ID and device code. Only the phone
can verify which Bluetooth peripheral sent the code. Start enrollment after
the rider confirms the existing Bluetooth bond and both devices have network
access. Associate the pending client ID with that bond and account. Accept a
code only from that peripheral over the encrypted link. Never accept a code
from a deep link, clipboard or a different connection. Cancel pending work on
account change or unpair. Do not silently restore a revoked bike on reconnect.

### Pair once

1. **Phone** sends JSON `{"name":"VANA"}` to `POST /api/auth/bike/pair`. Keep
   the returned `client_id` and send the returned `client_id`, `resource` and
   `scope` to the bonded bike. Each pairing gets its own public OAuth client
   with a ten-minute approval window. The phone keeps its session private.
2. **Bike** sends those three fields as a URL-encoded form to
   `POST /api/auth/device/code`. The resource is the public origin plus
   `/api/bike/rides`, and the scope is `rides:write offline_access`. Check the
   origin against the configured backend. Keep `device_code` private on the
   bike. Return only `user_code` over the same Bluetooth link. The 28-character
   code expires in five minutes. No QR code, browser or manual entry is needed.
3. **Phone** sends `{"client_id":"…","user_code":"…","accept":true}` as JSON
   to `POST /api/auth/bike/decision` using its original client ID. Use
   `false` to deny. The server accepts one decision for that pairing. If the
   server fails while writing the decision, retry with the same code and choice
   before expiry. Start a new pairing if the code expires.
4. **Bike** posts a URL-encoded form to `/api/auth/oauth2/token` with
   `grant_type=urn:ietf:params:oauth:grant-type:device_code`, `client_id`,
   `device_code` and `resource`. Respect the returned polling interval
   (initially five seconds). Retry `authorization_pending`, add five seconds
   to subsequent intervals on `slow_down`, and stop on denial or expiry.
   Store the access and refresh tokens privately. Refresh at the same endpoint
   with `grant_type=refresh_token`, `client_id`, `refresh_token` and the same
   `resource`. Persist the replacement refresh token.

### Upload and disconnect

Send the four fields inside the ride example's `input` directly as JSON to
`POST /api/bike/rides` with `Authorization: Bearer <access-token>`. The server
derives the owner from the token. It returns a receipt with HTTP 201, HTTP 400
for invalid fields and HTTP 409 for an existing ride ID. Keep the same ID on
retries. Bike credentials grant no reads, session access or MCP access.

The phone can `GET /api/auth/bike/list` to see bikes with active refresh tokens.
A bike appears after it collects its grant. Send
`{"client_id":"…"}` to `POST /api/auth/bike/revoke` to disable one. Revocation
blocks uploads and refreshes immediately, independently of other bikes. Phone
sign-out alone leaves existing offline grants active. Forgetting a device
should revoke the client and erase credentials on the bike.

## Tracing

Set `CYCLING_OTLP_TRACES_URL` to the collector's HTTPS traces endpoint
(HTTP is allowed on localhost). If required, set `CYCLING_OTLP_AUTHORIZATION`
to the full Authorization header value on the server. With no endpoint
configured, the stack does not export to an external OTLP collector.

The Effect UI sends spans to `/api/telemetry/v1/traces`. The Worker's
[telemetry relay](https://main.alchemy.run/domain/observability) accepts
same-origin requests with a valid browser session. Signed-out batches are
rejected. Browser actions propagate trace context to the Worker, and Domain
propagates it to Durable Objects. The server redacts query parameters from
HTTP spans and keeps collector credentials out of the web bundle.

## Deployment

The root `Cycling` stack also serves the [visitor USB page and relay](src/Usb/README.md)
and [companion sync](src/Sync/README.md). Use the Alchemy CLI directly. Only
`prod` binds public domains and uses remote state. Other stages use local state.

Run from the main checkout with the Cloudflare profile configured. Use the existing
bridge and sync credentials, each at least 32 characters. Rotating either one
requires updating the corresponding clients.

```sh
export AGENT_TOKEN="$(cat .local/bridge/token)"
export SYNC_TOKEN="$(cat .local/sync/token)"
bun alchemy plan --stage prod
bun alchemy deploy --stage prod
```
