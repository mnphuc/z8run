import { createServer } from "node:http";
import { fileURLToPath } from "node:url";

// Inert in-memory ledger. Only counts the two fixed synthetic POSTs.
export function createMockSink() {
  const hits = [];
  return createServer((request, response) => {
    if (request.method === "POST" && ["/interrupted", "/survivor"].includes(request.url)) {
      hits.push(request.url);
    } else if (request.method !== "GET" || request.url !== "/hits") {
      response.writeHead(404).end();
      return;
    }
    response.writeHead(200, { "content-type": "application/json" });
    response.end(request.method === "GET" ? JSON.stringify(hits) : "{}");
  });
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  createMockSink().listen(8080, "0.0.0.0");
}
