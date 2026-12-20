# GitHub Issues node

Use **GitHub Issues** in the editor to read one issue (**Get**) or one page
of a repository's issues (**List**). Set the literal owner or organization
and repository names. A public repository can be read without a token.
For private repositories, store a GitHub credential in Vault, then enter
its reference (for example, `vault:github-read`). Prefer a fine-grained
credential scoped to that repository with **Issues: read**. Never paste
the token into the workflow. Both operations use GET on
`https://api.github.com` only and never follow redirects.

- **Get** takes a positive issue number and outputs `{"issue":{...}}`.
- **List** takes a state filter (open, closed, or all), a page (1–100)
  and page size (1–50). It outputs `issues`, `page`, `per_page`, `next_page`,
  and `page_limit_reached`. `next_page` is null when GitHub reports no next page
  or the node's cap is reached. The node never fetches another page on its own.
- Each result contains the issue number, title, state, HTML URL, and body.
  GitHub uses issue endpoints for pull requests as well; the node filters
  them from List and rejects them for Get. A List page can be empty even
  when the next page exists.
- The **Error** port returns a structured code, a safe message, and upstream
  status when available. Unsuccessful responses, redirects, invalid JSON and
  responses over 1 MiB are not passed downstream. Configuration validation
  errors prevent the workflow from starting.

Supports GitHub.com only. No write operations, OAuth flow, or GitHub
Enterprise Server URL override. See the official
[GitHub Issues REST endpoints](https://docs.github.com/en/rest/issues/issues?apiVersion=2026-03-10).
