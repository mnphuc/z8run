# Remove Duplicates

Use this node on a JSON array, not on a sequence of messages. It returns
one array and preserves the order and full value of the first occurrence.

- Leave `dedupeField` blank to compare entire items. JSON object key order
  does not matter; element order within nested arrays does.
- Set `dedupeField` to one literal top-level field name to compare by that
  field. A name containing a dot is still literal, not a nested path.
  If any item lacks the field, the node fails rather than silently discarding
  that item. Explicit `null` is a present value.
- Values use exact typed JSON equality without coercion or case folding.
  A number and its string representation do not match.
- An empty array returns an empty array. Each input is limited to 10,000
  items and the field name to 256 UTF-8 bytes.

This is a native z8run node for a subset of
[n8n's deduplication use case](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.removeduplicates/).
It does not read or store state from earlier messages or executions. It has no
automatic n8n import mapping, cross-node item linking, or multi-field comparison.

To test local HTTP deployment and execution with disposable data:

```sh
node scripts/smoke-remove-duplicates.mjs /path/to/z8run
```

Node.js runs only the smoke harness, not the z8run service or workflow.
