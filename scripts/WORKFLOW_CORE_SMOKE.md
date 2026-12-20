# Workflow core smoke

Run against a build of the current checkout, not a running z8run installation:

```sh
cargo build --locked -p z8run-cli
node scripts/smoke-workflow-core.mjs target/debug/z8run
```

The script starts its own loopback server and uses temporary SQLite data by default. To test PostgreSQL, set `Z8_TEST_POSTGRES_URL` to a **disposable** loopback database with a name ending in `_test`. The server runs normal database migrations and adds synthetic workflow and account records. Do not point this script at a database you want to keep. The workflow does not contact any provider.

The intake flow uses a POST Webhook Trigger, an If/Else checking whether `body.reference` is non-empty, and separate Function and HTTP Out nodes for an HTTP 201 acknowledgment or HTTP 422 validation response. The test asserts the complete JSON response and that saving the canvas does not publish it.

A second intake runs two simultaneous JSON requests on the same published
graph. A loopback mock holds both executions until they arrive, then releases
one branch before the other in both orders. Each client must receive its own
synthetic marker, branch, and 201 or 422 status. The test checks four distinct
completed execution and trace IDs, records that the runs had external
payloads, and verifies another user cannot read their history. The loopback
mock is test-only; no provider or real input data is used.

A separate manually started flow fails on a CSV parser input and reports the cause in execution history. After saving a corrected CSV input, the owner can explicitly retry using the current saved revision; a different user cannot. This test does not replay a webhook body or enable automatic retry. The intake's HTTP 422 branch is an intentional response, not a retryable manual failure.

The first intake is also saved with a new route and response as an unpublished
draft. After a clean stop of the disposable API process and restart using the
same database, its old published route and response still work, the new route
is not exposed, and the edited canvas is still saved. Another owner cannot read,
start or stop the flow. An explicit Start by the real owner replaces the route
and response; Stop removes the route and a second restart does not resurrect
it. The restart check uses completed requests only, not replay or durable
acknowledgment of requests in flight.
