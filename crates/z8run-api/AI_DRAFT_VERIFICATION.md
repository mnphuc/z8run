# Verify an AI draft model on a disposable workflow

The existing integration is an HTTPS Chat Completions endpoint supporting
`response_format: {"type":"json_object"}`, `max_tokens`, and a successful
`finish_reason: "stop"`. Passing a fixture is evidence for the model and
endpoint tested, not a general interoperability guarantee.

After supplying `Z8_DRAFT_MODEL_URL`, `Z8_DRAFT_MODEL_NAME`, and
`Z8_DRAFT_MODEL_API_KEY` in your shell, run (Node.js 22+). The probe inherits the optional operator
setting `Z8_DRAFT_MODEL_TIMEOUT_SECS` (whole seconds from 5 to 90, default 20)
and waits seven additional seconds for z8run to return its result. A timeout
returns HTTP 502, which is not evidence of bad task understanding. For a
slow local CPU model, increase the deadline only if your deployment's
load, request-slot and proxy limits can accommodate it. The token limit
and draft validation do not change. The editor's Generate request allows up to
97 seconds so the server can return its own deadline response; all other
editor requests keep their existing limits. A client timeout stops waiting
for a response, but does not guarantee inference has stopped at the model.
No timeout outcome saves or starts a workflow.

Run:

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


## Local example: order filter

Create an AI draft with this synthetic prompt: “Start with a JSON text list
containing orders A001 (paid), A002 (Paid) and A003 (pending). Parse the list,
keep only orders whose status is exactly 'paid', then return JSON text.”
Review the proposed steps before saving. Saving changes the editable draft
without running or publishing it. Start separately to see the resulting list
containing A001. Use sample values only in instructions sent to a model.

`filter_array_eq` handles at most 256 rows and compares short case-sensitive
text at a dotted object-field path. Missing, non-string and differently cased
fields do not match. Non-array or oversized input fails instead of producing
an output. The operation has no network, tool, code or credential fields.
The existing opt-in live-provider smoke remains restricted to its separate
exact three-node fixture; it does not auto-run a provider's filter proposal.

## Vietnamese business-prompt acceptance, separate from the echo probe

First use the existing exact echo probe for endpoint compatibility. The
current adapter calls a Chat Completions-compatible endpoint, sends legacy
`max_tokens` and JSON object mode, and expects `finish_reason: "stop"`. Some
models do not support that option set; for example the [OpenAI Chat
Completions reference](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create)
documents legacy `max_tokens` as incompatible with o-series models. A gateway
error or unusable reply (HTTP 502) does not grade a model's Vietnamese
understanding. HTTP 400 means the proposal failed validation, not that a task
was executed. Neither parameter name nor gateway behavior is changed here.

Run this separate **preview-only** mode, if you deliberately want to send the
two synthetic order samples and the Vietnamese instructions to a preflighted
provider configured in your existing shell:

```sh
node scripts/smoke-ai-draft-provider.mjs ./target/debug/z8run --live-provider --vietnamese-preview
```

It starts its own isolated loopback z8run and uses a temporary SQLite store.
It never sends a graph to echo, scores graph names, prints the model response,
saves, starts or publishes anything. It refuses `--run-exact-fixture` in
Vietnamese mode. A pass only means two accepted, review-required drafts.
To evaluate a real provider's task quality later, use the same prompts from
`scripts/fixtures/ai-orders-vi.json` in a disposable editor, inspect the entire
local-only proposal, explicitly approve saving, then separately Start. Check
the actual terminal result: the mixed case retains A101 and A105 unchanged in
that order; the no-match case returns an empty array. Record rejected,
unsupported, or incorrect proposals separately. A provider's proposal
should not be automatically applied or run by this probe.

Without a provider account, run:

```sh
node --test scripts/smoke-ai-draft-provider.test.mjs
cargo test --locked -p z8run-api --test hook_security
```

The Rust acceptance uses the real API and execution engine with a model
double, tests both successful outcomes including no matches, and verifies
that a structurally valid wrong proposal can run yet fail the outcome check.
A successful local test does not prove that any live model understands the
request or can derive the correct workflow.

## Model admission limits

`Z8_DRAFT_MODEL_MAX_CONCURRENT` accepts one digit from 1 to 4, default 4
if unset or empty, and rejects invalid overrides at startup when model
assistance is enabled. It is scoped to one API process, not a shared
replica limit or the provider's capacity. Requests above the limit return
HTTP 429 without queuing in z8run or sending another prompt. Retry manually
after another preview has finished. For a one-slot local model, setting the
limit to 1 can avoid filling the model's own queue with extra previews.

If you close the editor or abort a client request, the model may continue
working and consuming its own resources. The API request deadline and
admission count do not mean inference has been canceled. Neither a busy
response nor an abandoned preview saves, starts, or publishes a workflow.
The provider smoke script makes sequential preview requests to its own API
process; it is not a concurrency or saturation test.
