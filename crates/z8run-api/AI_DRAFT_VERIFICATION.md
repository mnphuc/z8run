# Verify an AI draft model on a disposable workflow

The existing integration is an HTTPS Chat Completions endpoint supporting
`response_format: {"type":"json_object"}`, `max_tokens`, and a successful
`finish_reason: "stop"`. Passing a fixture is evidence for the model and
endpoint tested, not a general interoperability guarantee.

After supplying `Z8_DRAFT_MODEL_URL`, `Z8_DRAFT_MODEL_NAME`, and
`Z8_DRAFT_MODEL_API_KEY` in your shell, run (Node.js 22+):

```sh
node scripts/smoke-ai-draft-provider.mjs ./target/debug/z8run --live-provider
```

The flag authorizes one real request to the configured provider using that
provider's credential; the request may incur a charge. The model receives only
the synthetic instruction and operation catalog, not your saved workflows,
Vault, customer data, or workflow history. The probe suppresses child logs
and never prints the credential, provider URL or raw model response. It
starts a new process bound to loopback with its own temporary SQLite data,
ignores a configured production database, and removes the fixture data when
done. Strict egress remains enabled. The provider URL must use HTTPS and
trusted TLS; this probe does not bypass verification.

The default verifies that the API returned a validated preview for the same
revision and did not change or execute the fixture. It also reports whether
the proposal matched the exact synthetic graph, without printing the proposal.

To additionally save and run **only the exact recognized fixture**, pass
`--run-exact-fixture` along with `--live-provider`. This extra flag is
explicit permission to save and manually start that one synthetic graph on
the disposable process. It verifies both the reviewed proposal and the
compiled graph: exactly three local JSON nodes extract the built-in
`triggered` flag, encode it as JSON text and decode it back to `true`.
It refuses any changed node/edge, different data, arbitrary code, credentials,
network node or tools; there is no model-driven activation. It verifies a
WebSocket engine result, not just an HTTP success.

Repository tests exercise synthetic model output and local mocks. They do
not by themselves verify any live provider or account.
