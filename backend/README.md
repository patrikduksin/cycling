# Cycling backend

This Bun workspace runs independently of the site, USB bridge, sync Worker
and firmware. [Alchemy Domain](https://main.alchemy.run/domain) owns rides.
[Better Auth](https://main.alchemy.run/domain/better-auth) owns users, linked
provider accounts and sessions in D1. A Worker hosts the model on Durable
Objects and serves its typed API and [MCP tools](https://main.alchemy.run/domain/mcp).

## Run locally

From the repository's Nix dev shell, run these commands.

```sh
cd backend
bun install --frozen-lockfile
bun run check
```

The workspace pins all Alchemy packages to the same main snapshot. The
prepare script runs `skills-npm` to link that version's `alchemy-domain` skill.
Tests run with Vitest and need no Cloudflare account or provider credentials.

Copy `.env.example` to `.env` and set the service origin and OAuth credentials.
Run `bun run dev`. Use the printed Worker origin as `AUTH_BASE_URL` and restart
if the port differs. The dev stack keeps state under `.alchemy/`. The `prod`
stage uses Cloudflare state.

## Sign in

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

`RiderApi.clientHttp(origin + "/api")` speaks Effect RPC. Connect an MCP
client that supports sessionless HTTP protocol `2026-07-28` to `/mcp`.
Pass the signed session in `Authorization: Bearer <signed-session>` or
send the session cookie. The MCP client needs to supply these headers
itself. There is no separate OAuth authorization server for MCP.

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
