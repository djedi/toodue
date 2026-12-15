# TooDue API and MCP

TooDue exposes a remote MCP server that AI agents connect to with browser OAuth, plus a REST API authenticated with account API keys.

- Public setup guide: [`docs/mcp.html`](mcp.html) (published at https://docs.toodue.com/mcp.html)
- REST reference: [`docs/openapi.yaml`](openapi.yaml) (published at https://docs.toodue.com)

## Remote MCP server (recommended)

URL: `https://app.toodue.com/mcp` (self-hosted: `<PUBLIC_URL>/mcp`; shown in **Settings → AI agents**).

Add the URL to any MCP client that supports remote/HTTP servers. On first use the client discovers TooDue's OAuth server, registers itself, and opens the browser to `/connect`, where the user logs in, picks permissions, and approves. Examples:

```sh
# Claude Code
claude mcp add --transport http toodue https://app.toodue.com/mcp
```

```json
// Cursor (~/.cursor/mcp.json)
{ "mcpServers": { "toodue": { "url": "https://app.toodue.com/mcp" } } }
```

Clients that only speak stdio can bridge with `npx -y mcp-remote https://app.toodue.com/mcp`. See `mcp.html` for Claude, ChatGPT, VS Code, and Codex.

### Scopes

| Scope    | Grants                                                                    |
| -------- | ------------------------------------------------------------------------- |
| `read`   | Always granted. View projects, tasks, sub-tasks, comments.                |
| `write`  | Create, update, complete, and comment on tasks; create projects.          |
| `delete` | Delete tasks.                                                             |

`tools/list` only returns tools the connection's scopes allow, and `tools/call` enforces them.

### Tools

| Tool                   | Scope  |
| ---------------------- | ------ |
| `toodue_me`            | read   |
| `toodue_list_projects` | read   |
| `toodue_get_project`   | read   |
| `toodue_agenda`        | read   |
| `toodue_list_tasks`    | read   |
| `toodue_search_tasks`  | read   |
| `toodue_get_task`      | read   |
| `toodue_create_task`   | write  |
| `toodue_update_task`   | write  |
| `toodue_complete_task` | write  |
| `toodue_add_comment`   | write  |
| `toodue_create_project`| write  |
| `toodue_delete_task`   | delete |

Tools call the same handlers as the app, so membership checks, validation, real-time SSE updates, and Google Calendar sync all apply.

### Endpoints

| Endpoint                                         | Notes                                                        |
| ------------------------------------------------ | ------------------------------------------------------------ |
| `POST /mcp`                                      | Streamable HTTP, stateless, JSON responses. `GET` → 405.     |
| `GET /.well-known/oauth-protected-resource[/mcp]`| RFC 9728 metadata; linked from `WWW-Authenticate` on 401.    |
| `GET /.well-known/oauth-authorization-server`    | RFC 8414 metadata.                                           |
| `POST /oauth/register`                           | RFC 7591 dynamic registration (public clients).              |
| `GET /oauth/authorize`                           | Code flow, PKCE S256 required; redirects to SPA `/connect`.  |
| `POST /oauth/token`                              | `authorization_code`, `refresh_token` (rotating).            |
| `POST /oauth/revoke`                             | RFC 7009.                                                    |

Client IDs from dynamic registration (`tdc_…`) that nobody has ever approved, with no pending authorization, are removed after a day; a client that cached one must register again. Metadata-document clients (an `https://` client ID) are pruned the same way but need nothing: `/oauth/authorize` fetches the document again. Clients someone approved are kept even after they're disconnected, and every client that existed before this rule was added counts as approved.

App endpoints backing the UI, which need a signed-in session (web cookie or the native app's session token; not an API key): `GET/POST /api/oauth/requests/:id` (consent), `GET /api/oauth/connections`, `DELETE /api/oauth/connections/:id`. `GET /api/mcp/info` is public.

Tokens: access tokens (`tdue_at_…`) last 1 hour; refresh tokens (`tdue_rt_…`) last 90 days and rotate on use. Only SHA-256 hashes are stored. OAuth tokens are accepted only at `/mcp`. Set `PUBLIC_URL` in production so metadata URLs are correct behind a proxy. Without it they're derived from the request's `Host`, and from `X-Forwarded-Proto`/`X-Forwarded-Host` only when `TRUST_PROXY_HEADERS=1`; Google Calendar sync also needs `PUBLIC_URL`. When `/oauth/authorize` names a `redirect_uri`, `/oauth/token` must send the same one.

API keys also work at `/mcp` as `Authorization: Bearer tdue_…` and grant the public MCP scopes.

## SowaHabit OAuth

SowaHabit uses the static confidential client `sowahabit` with the single scope `sowahabit_tasks`. The user must explicitly select that permission and approve it on TooDue's consent screen. The scope is reserved and omitted from public client discovery.

| Setting | Value |
| --- | --- |
| TooDue origin | `https://app.toodue.com` |
| Client ID | `sowahabit` |
| Redirect URI | `https://app.sowahabit.com/api/toodue/oauth/callback` |
| Resource | `https://app.toodue.com/mcp` |
| Grant | Authorization code with PKCE S256, followed by rotating refresh tokens |
| Client authentication | `client_secret_post` on `/oauth/token` and `/oauth/revoke` |

Send `response_type=code`, `client_id`, the exact `redirect_uri`, `scope=sowahabit_tasks`, `resource`, `state`, `code_challenge`, and `code_challenge_method=S256` to `GET /oauth/authorize`. Verify the returned `state` on the SowaHabit server. Exchange the code with an `application/x-www-form-urlencoded` POST to `/oauth/token` containing `grant_type=authorization_code`, `client_id`, `client_secret`, `code`, the same explicit `redirect_uri`, and `code_verifier`. Refresh with `grant_type=refresh_token`, `client_id`, `client_secret`, and the current `refresh_token`. If supplied on either token request, `scope` and `resource` must match the table and scope above.

The token response contains `access_token`, `token_type`, `expires_in`, `refresh_token`, `scope`, and `revocation_token`. Store all credentials server-side and treat them as opaque. The access token lasts one hour and refresh expiry advances to 90 days from each successful rotation. Serialize refreshes for a connection, persist the returned tokens together, and treat `invalid_grant` as terminal for the submitted credential. A new authorization creates a separate token family for the same user.

Save the `revocation_token` from the initial response. It stays the same across refreshes, including when a rotation response is lost. To disconnect or retire a replaced connection, form POST `token=<revocation_token>`, `client_id=sowahabit`, and `client_secret` to `/oauth/revoke`. This revokes every access and refresh token in that family. An unknown or previously revoked handle returns HTTP 200 after successful client authentication. Disconnecting SowaHabit from TooDue Settings removes all of that user's SowaHabit families.

### Scoped MCP contract

Send JSON-RPC `tools/call` to `POST /mcp` with a Bearer access token and `params.name` and `params.arguments`. The transport is stateless. A successful result has one text item in `result.content`. Parse its `text` as JSON.

| Tool | Arguments | Parsed result |
| --- | --- | --- |
| `toodue_sowahabit_me` | `{}` | `{id}` with the positive TooDue user ID |
| `toodue_sowahabit_inbox` | `{}` | `{id}` with the positive ID of the user's own Inbox |
| `toodue_sowahabit_create_task` | `{name, project_id}` | The standard full task-create object, including `creator_id`, `project_id`, and `name`. The project ID must be the user's own Inbox. |
| `toodue_sowahabit_get_task` | `{id}` | `{task: {id, completed_at}}`. The timestamp is ISO 8601 or `null`. Standard project membership applies, including for tasks linked earlier via an API key. |

IDs are signed 64-bit integers. Tool errors use the existing MCP error semantics. Task creation has no idempotency key. If a timeout or lost response leaves the result ambiguous, the caller should surface that uncertainty and avoid automatic retries that could create duplicates.

### Provider rollout

1. Set `PUBLIC_URL=https://app.toodue.com` on the provider. Keep `SOWAHABIT_OAUTH_CLIENT_SECRET` unset while staging the release. PostgreSQL and SQLite apply the additive schema at startup and provision the static client row. The new `oauth_sowahabit_families` and `oauth_sowahabit_tokens` tables store SHA-256 credential hashes, with cascading grant and family deletion. Existing OAuth grants, tokens and API keys keep their current permissions.
2. In an isolated environment, exercise browser consent, code exchange, the four MCP tools, refresh, and family revocation with mock credentials. Include the database engine used in production.
3. Generate a dedicated shared secret with `openssl rand -hex 32` and supply it server-side to both apps via their secret stores. TooDue reads `SOWAHABIT_OAUTH_CLIENT_SECRET` at startup. The SowaHabit client stays disabled with a missing or weak value. Configure reverse-proxy request logging to omit credential headers, bodies, and OAuth query strings.
4. Bring all provider instances onto the new release and secret configuration before enabling the SowaHabit consumer. To disable the connection path, stop new connections on the consumer and remove the provider secret from every instance. Disabling does not delete persisted families. Revoke affected connections if credentials are compromised.

## REST API with API keys

In the app: **Settings → API keys → Create**. Copy the key immediately; it is only shown once.

```sh
curl -H "Authorization: Bearer $TOODUE_API_KEY" https://app.toodue.com/api/me
```

See `openapi.yaml` for the canonical endpoints. The legacy `/api/ai/*` aliases remain for compatibility.

API keys work for projects, tasks, comments, attachments, templates and `/api/me`. They can't manage the account. These need a signed-in session (web cookie or the native app's session token) and return `401` for an API key:

- `GET/POST /api/api-keys`, `DELETE /api/api-keys/:id`
- `GET/POST /api/oauth/requests/:id`, `GET /api/oauth/connections`, `DELETE /api/oauth/connections/:id`
- `GET/POST /api/me/calendar`
- `GET /api/google/status`, `GET /api/google/connect`, `POST /api/google/disconnect` (Google's own callback and webhook are verified separately)
- `POST /api/auth/link-token`
- `DELETE /api/auth/me`

## Local stdio MCP script (legacy)

`mcp/toodue-mcp.mjs` is a dependency-free stdio wrapper around the REST API for clients without remote MCP support. Prefer the remote server or `mcp-remote`.

```sh
TOODUE_API_URL=https://app.toodue.com TOODUE_API_KEY=tdue_your_key_here node mcp/toodue-mcp.mjs
```
