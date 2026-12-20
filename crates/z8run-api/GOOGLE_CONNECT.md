# Google Connect pilot

Google Connect is off by default and is separate from z8run's Credential Vault.
It gives a signed-in z8run user a short-lived Google authorization for exactly
one read-only capability: Google Sheets or events on calendars the Google
account owns. Neither capability grants write access. Sheets read-only scope is
broader than one spreadsheet: specifying a range in your node limits the
request, not what Google authorizes.

## Operator setup

1. In your Google Cloud project, enable the corresponding Google API and
   configure your OAuth consent screen. Use a **Web application** OAuth client.
   Register the exact HTTPS callback, e.g.
   `https://z8run.example.com/api/v1/google-connect/callback`. The same origin
   must serve the editor and protected API. Follow Google's requirements for
   OAuth consent, scope verification, and any Workspace admin restrictions.
2. For one API process, supply these environment variables **server-side**:

   ```
   Z8_COOKIE_SECURE=true
   Z8_GOOGLE_CONNECT_ENABLE=1
   Z8_GOOGLE_CONNECT_CLIENT_ID=...
   Z8_GOOGLE_CONNECT_CLIENT_SECRET=...
   Z8_GOOGLE_CONNECT_CALLBACK=https://z8run.example.com/api/v1/google-connect/callback
   ```

   Supply actual secrets through your deployment's secret store, never in
   the canvas. Use HTTPS. Exclude the callback query and Authorization/Cookie
   header values from access and error logs at **each** ingress, CDN, proxy,
   and telemetry layer. The included Nginx location and app router omit
   callback request logging; they cannot configure an upstream proxy.
3. Sign in to z8run, open **Credential Vault → Google Connect**, and choose one
   read-only capability. Authorize it in Google, then return in the **same**
   z8run browser session. A new z8run login requires a new attempt. Do not
   share the consent link or callback URL. Copy the new opaque connection ID,
   paste it into the matching node's **Connection Id** field, and leave its
   separate **Token** field blank. Use an interactive **Start**.

## Optional encrypted online-grant storage

The default remains volatile, with no grant surviving a restart. To opt into
durable short-lived access grants, set `Z8_GOOGLE_CONNECT_PERSIST=1` and
`Z8_GOOGLE_CONNECT_STORAGE_KEY` to an independently generated standard-base64
encoding of exactly 32 cryptographically random bytes. Use a deployment secret
manager, never a handwritten password, the JWT key, the OAuth client secret, or
the generic Vault key. For example, generate a key once using
`openssl rand -base64 32` in your provisioning system and deliver it directly
to the secret manager without writing it to logs or the repo.

SQLite and PostgreSQL schema V12 store these grants in dedicated tables that
are inaccessible through Credential Vault. AES-256-GCM authenticates the opaque
connection ID, owner, capability and expiry as well as encrypting the access
token. Changing those metadata fields or swapping ciphertext causes
authentication to fail. The key marker must authenticate at startup; a missing,
malformed or wrong key disables Google Connect rather than falling back to
memory. Ordinary workflows and existing Vault references are unaffected.

Durability preserves only unexpired online access tokens after an API restart.
It does not extend their lifetime or migrate active memory-only connections.
Keep application and database clocks synchronized. The cap is one hour and
never later than the provider lifetime; expired grants are refused and pruned.
No refresh token is stored, used or transferred to a newly authorized account.
A new authorization creates a distinct connection ID. There is no automatic
key rotation. If rotation is required, stop all API processes, clear only the
dedicated Google grant and key-marker tables in a controlled maintenance, set
a fresh key, and ask holders to authorize again. Do not clear the generic Vault.

The consent attempt itself remains volatile and browser-session bound; finish it
on the process that started it. This pilot does not support multi-instance
routing, public hooks, timers, schedules, queued jobs, error workflows, retries
with a Google Connect grant, or any other unattended execution. The editable
canvas/export contains only the opaque connection ID. It cannot resolve from
another z8run account and is not a Vault key. Removing a connection blocks
future Starts but does not cancel already-running work or revoke authorization
at Google.

See [Google's OAuth web-server guide](https://developers.google.com/identity/protocols/oauth2/web-server),
[Sheets scopes](https://developers.google.com/workspace/sheets/api/scopes) and
[Calendar scopes](https://developers.google.com/workspace/calendar/api/auth).

## Optional renewal on manual Start

Operators can enable `Z8_GOOGLE_CONNECT_REFRESH=1` alongside durable storage.
This is off by default. New connections explicitly ask Google for offline
consent to the same single read-only scope, but **z8run uses renewal only when
a signed-in owner presses Start from the configured browser origin**. Bearer-only
API requests, hooks, schedules, retries and workers cannot renew or use these
connections. Existing one-hour connections remain online
only; consent creates a new opaque ID and cannot replace or inherit another
account's authorization. A successful callback without a refresh token is not
accepted in this mode; start consent again.

V13 encrypts both access and refresh tokens separately from the generic Vault.
Secrets, raw provider errors and renewal state stay server-side. Explicitly
different scopes in refresh replies are rejected; Google can omit the scope
when unchanged. Google can shorten a grant at any time. z8run limits renewal to
30 days from consent (or Google's shorter lifetime), and never extends that
deadline. When Google rejects a grant, connect again and replace the ID on the
node. Temporary service errors leave the connection unchanged; wait a minute
before retrying Start. The database serializes concurrent renewal attempts
and a late response cannot restore a locally removed connection. If Google
rotates a token but the server loses the response before committing, reconnect
may still be required. Removing a connection is local, not revocation at
Google. Disabling refresh prevents use of refresh grants; existing encrypted
rows remain until removed or expired. Include the V13 grant table in any key
rotation or removal maintenance. The browser consent handshake still requires
the same API process; the shared renewal lease is not multi-instance consent
routing or unattended execution support.
