import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { runDockerQueueSmoke } from "./lib/distributed-manual-docker.mjs";

assert.equal(process.argv.length, 3, "Usage: node scripts/smoke-distributed-manual-docker.mjs z8run:test-image");
const docker = (args, { env, input } = {}) => new Promise((resolve, reject) => {
  const child = spawn("docker", args, {
    env: { ...process.env, ...env },
    stdio: [input === undefined ? "ignore" : "pipe", "pipe", "ignore"],
    signal: AbortSignal.timeout(20_000),
  });
  let output = "";
  const failed = (suffix) => new Error("Docker " + args[0] + " failed (" + suffix + ")");
  // Do not log child stderr, command arguments, secret environment or HTTP responses.
  child.once("error", (error) => reject(failed(error.code ?? error.name)));
  child.once("close", (code) => code === 0 ? resolve(output) : reject(failed(code)));
  child.stdout.on("data", (chunk) => { output += chunk; });
  if (input !== undefined) {
    child.stdin.on("error", () => {}); // Underlying command's close reports failure.
    child.stdin.end(input);
  }
});

await runDockerQueueSmoke({ docker, image: process.argv[2] });
console.log("Isolated API and workers passed PostgreSQL TCP, lease/history, crash, full restart and no-replay checks.");
