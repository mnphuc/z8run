# Google Calendar: read events

The **Google Calendar** node reads one page through the
[Calendar v3 Events: list API](https://developers.google.com/workspace/calendar/api/v3/reference/events/list).
It cannot create, update, delete, or watch events. There is no Google sign-in,
refresh-token handling, or automatic pagination.

1. Supply a Google OAuth access token authorized for the specific calendar,
   using the least-privilege
   [calendar.events.readonly scope](https://developers.google.com/workspace/calendar/api/auth).
   Save it in the z8run Vault. An expired token must be replaced in the Vault.
2. Add **Google Calendar** on a workflow canvas. Set `token` to the Vault
   reference and provide the calendar and time window:

   ```json
   {
     "calendarId": "primary",
     "timeMin": "2026-12-20T00:00:00+07:00",
     "timeMax": "2026-12-21T00:00:00+07:00",
     "pageSize": 50,
     "token": "vault:google-calendar-read"
   }
   ```

   Use two whole-second RFC3339 timestamps with offsets, no more than 31 days
   apart. The lower bound is exclusive for event ends and the upper bound is
   exclusive for event starts, so events that overlap the window can appear.
   `primary` means the primary calendar of the token's user; a literal calendar
   ID works too. Recurring events are expanded and ordered by start time.
3. Consume `output` as `{"events":[...],"nextPageToken":null}`. Event records
   contain only ID, title, status and start/end data. Titles and times may
   still be sensitive. If `nextPageToken` is non-null, put it into `pageToken`
   in a later run with the same filters; even an empty page can have a token.
   Request failures sent to the `error` port expose a generic code and status,
   not upstream bodies, credentials, URLs or parameters.

Each invocation makes one GET to `https://www.googleapis.com` without
redirects, with a 10-second timeout and a 256 KiB response limit. Page size
is 1–100. No request runs until the saved workflow is executed.
