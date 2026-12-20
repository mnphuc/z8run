# Facebook Pages node

Use **Facebook Pages** in the editor to read Page details or list published
posts for a Page you manage.

1. Obtain a Facebook **Page access token** using your own approved Meta app
   and normal authorization. Use a Page you manage, with an appropriate Page
   task and Meta permissions. Read access commonly uses
   `pages_read_engagement`; Meta app approval and other requirements depend
   on your app and Page. See the [Page Reading requirements](https://developers.facebook.com/docs/graph-api/reference/page/#Reading)
   and [Page Published Posts reference](https://developers.facebook.com/docs/graph-api/reference/v27.0/page/published_posts).
   The connector does not acquire permissions or bypass restrictions; it does
   not require any publishing permission.
2. Store the token in z8run Vault. In the node set **Token** to a reference such
   as `vault:facebook-page-read`, not the raw token.
3. Set **Page ID** to its numeric ID as text (not a profile name or URL).
   Choose an action, then wire **Result** (called **Page** on existing nodes)
   or **Error** to a downstream node.

### Get Page details

The default for new and existing nodes sends
`GET https://graph.facebook.com/v26.0/{page_id}?fields=id,name,category,link`.
The output remains `{"page":{"id":"…","name":"…","category":null,"link":null}}`;
category and link appear when present.

### List published posts

Uses the dedicated [Graph API v27.0 published posts edge](https://developers.facebook.com/docs/graph-api/reference/v27.0/page/published_posts),
not the mixed Page feed. It reads **one** page of 1–25 posts (default 10) in
the order returned by Meta. It is not a full history, a guaranteed most-recent
ordering, or a feed of visitor posts, drafts, comments, attachments or Reels.
A successful result has the shape:

```json
{
  "posts": [
    {
      "id": "123456_789012",
      "message": "Example post",
      "created_time": "2026-12-20T09:00:00+0000"
    }
  ],
  "has_more": false
}
```

Text and creation time may be null. `has_more` is only a signal that Meta
provided a next page (or returned more rows than requested); the connector does
not return pagination links/cursors or fetch the next page. Meta may impose
visibility and ranking restrictions.

Both actions use one fixed HTTPS Graph destination with the token in the
Authorization header only. Redirects are refused, the response is capped at
128 KiB, and timeout is 100–15,000 ms (default 5,000 ms). Safe error output
contains an HTTP/Graph code where available, not raw upstream bodies. There is
no Facebook sign-in, automatic token refresh, or write operation.
