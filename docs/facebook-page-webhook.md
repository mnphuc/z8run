# Facebook Page Webhook

This opt-in mode of a published Webhook receives **text** Messenger messages and
new text comments on the configured Page. It does not subscribe the Meta app for
you, validate access on a live Page, or publish replies.

1. In the flow owner's Vault, create separate values for the Meta App Secret
   and the callback's verification token. Keep both out of the exported flow.
2. In the editor, open a **Webhook Trigger**, choose **Facebook Page** under
   **Auth Type**, enter the numeric Page ID, and choose the **Meta App Secret**
   and **Facebook Verification Token** from Vault. The editor selects POST for
   receiving events and shows the URL to copy. For flow import/update via API,
   the equivalent configuration is:

   ```json
   {
     "method": "POST",
     "path": "/facebook-page",
     "authType": "facebook-page",
     "authToken": "vault:facebook_app_secret",
     "facebookVerifyToken": "vault:facebook_verify_token",
     "facebookPageId": "123456789"
   }
   ```

3. Wire the flow to an HTTP Response node returning a success status when it
   finishes and publish it. Use the published HTTPS callback URL for that flow
   and path. A GET request verifies the token and echoes the challenge without
   running the flow. Only a POST signed with the App Secret can run it.
4. Configure the Page object in the Meta app, enable `feed` and/or `messages`
   and install the app on that Page. The Page token for installation is not
   the App Secret. See [Meta's Page setup and required
   permissions](https://developers.facebook.com/docs/graph-api/webhooks/getting-started/webhooks-for-pages/).

The trigger payload has `body.page_id` and `body.events`. Each event includes
`kind`, `event_id` and `text`. A `message` includes `sender_id`, and a
`comment` includes `comment_id` and `post_id`. One run receives a batch.
The request signature and headers, query string and unrelated Page payloads
are not forwarded. Echoes, the Page's own comments, comments without a
recognizable actor, edits/deletes, and attachment-only events are ignored.
Duplicate event IDs **in one request** are suppressed.

The integration is synchronous, subject to the existing Webhook request and
execution limits. Meta may retry a request, including after side effects
already occurred. This mode has no durable cross-request deduplication: enforce
application-level idempotency on `(page_id, kind, event_id)` before writing data
or sending a reply. Do not log callback query strings at a reverse proxy because
they may contain the verification token. Use an isolated test Page before any
live adoption. The editor does not configure or verify the app in Meta.

```sh
cargo test --locked -p z8run-api --lib facebook_hook
node scripts/smoke-facebook-webhook.mjs ./target/debug/z8run
```
