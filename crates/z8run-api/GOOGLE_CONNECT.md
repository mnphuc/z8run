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

The transient connections are held only in that API process's memory. They
expire when Google says they expire, after at most one hour, or when the process
restarts. This pilot does not support multi-instance routing, public hooks,
timers, schedules, queued jobs, error workflows or retries with Google Connect.
It does not request, retain or refresh an offline token. Existing Vault-token
flows keep their prior behavior. The editable canvas/export stores only the
connection ID, which cannot resolve from another z8run account and cannot be
retrieved with the Vault API. Reconnecting creates a distinct ID rather than
silently switching the account or replacing an older connection. Removing a
connection blocks future Starts but does not cancel already running work or
revoke the application's authorization at Google.

See [Google's OAuth web-server guide](https://developers.google.com/identity/protocols/oauth2/web-server),
[Sheets scopes](https://developers.google.com/workspace/sheets/api/scopes) and
[Calendar scopes](https://developers.google.com/workspace/calendar/api/auth).
