# Facebook Pages node

Use **Facebook Pages** in the editor to read basic information for a Page that
your Meta app and access token are authorized to access.

1. Obtain a Facebook **Page access token** using your own Meta app and normal
   Meta authorization. Use a Page you manage, with the appropriate Page task
   and Meta permissions (see the [Page Reading requirements](https://developers.facebook.com/docs/graph-api/reference/page/#Reading)).
   Read access commonly uses `pages_read_engagement`; production use or
   additional data may require Meta approval or more permissions.
2. Store the token in z8run Vault. In the node set **Token** to a reference such
   as `vault:facebook-page-read`, not the raw token.
3. Set **Page ID** to its numeric ID as text (not a profile name or URL). Start
   the workflow and wire **Page** or **Error** to the next node.

The connector sends one read-only request to the
[Graph API v26.0](https://developers.facebook.com/docs/graph-api/changelog/versions/):
`GET https://graph.facebook.com/v26.0/{page_id}?fields=id,name,category,link`.
The credential is sent in the Authorization header only. Redirects are refused.
On success the **Page** port emits `{"page":{"id":"…","name":"…","category":null,"link":null}}`
with category and link populated when available. It does not return provider
credentials, extra fields, or raw upstream errors. HTTP error output includes
a safe error code/message and numeric HTTP/Graph codes when present.
Responses are capped at 128 KiB; timeout is 100–15,000 ms (default 5,000 ms).

This first connector does not sign in or refresh tokens, read posts, publish,
or modify anything. It does not grant access to other Facebook Pages.
