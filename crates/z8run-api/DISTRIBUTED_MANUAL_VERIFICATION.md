# Verify the distributed manual queue across private network addresses

This destructive-to-its-own-fixture test is for a disposable **development**
Docker daemon, not production. It runs one API container, two independent
worker containers, one PostgreSQL instance and one in-memory HTTP mock sink.
Each role has its own container filesystem and network address. There are
no bind mounts, published ports, outbound service calls, shared application
directories or real credentials. All containers are connected only to a new
internal network. This is a reproducible cross-host-equivalent TCP check on one
Docker daemon, **not** a test on separate physical hosts or on production TLS.

With Node.js 24 and Linux containers on that daemon, build the z8run image
from the checkout to test and preload the two test images if absent:

```sh
docker build -t z8run:queue-test .
docker pull postgres:17-bookworm
docker pull node:24-bookworm-slim
node scripts/smoke-distributed-manual-docker.mjs z8run:queue-test
```

The script itself never pulls images. It uses the active Docker context and
creates its own database and unique label, ignoring any ambient z8run secrets
or database URL. Generated credentials stay in the temporary containers and
are not printed. It removes its containers, their anonymous volumes and the
network on success or test failure. If forcibly stopped, look for the exact
`org.z8run.smoke=<project>` label printed at startup, remove only that project's
containers (with anonymous volumes), then remove the matching network. Its
PostgreSQL uses clear TCP only on the private test network. Use your normal
TLS and security settings in real environments.

Checks:

1. API-only queues a job without taking a lease. Worker 1 calls the mock sink
   exactly once and then stays in a delay node.
2. Killing and recreating the API preserves worker 1's active lease and run
   history. Worker 2 finishes a different job while worker 1 is still alive.
3. PostgreSQL sees three different container client addresses, not local
   sockets or a shared-address proxy.
4. Hard-killing worker 1 after the sink sees its effect but before completion
   yields an interrupted job and stopped history after lease expiration; its
   effect is not emitted again, and the surviving worker can finish a new job.
5. After recreating the API and **both** workers against the original database,
   the interrupted state is retained, another job finishes, and the ledger
   still contains only the one interrupted effect plus three deliberate
   successful effects.

Expect roughly 45–75 seconds after images are ready. This checks the
opt-in manual queue, not direct Start, scheduled or webhook executions,
multi-API behavior, exactly-once external effects, network partitions or
PostgreSQL failover. It never automatically retries an interrupted job.

## Fallback when a Docker daemon is unavailable

Run the same job/lease/crash/restart assertions against Linux/macOS processes
with independent loopback TCP routes and data directories, all pointing to
one fresh disposable PostgreSQL database:

```sh
Z8_TEST_POSTGRES_URL=postgresql://test_user@127.0.0.1:5432/manual_workers_test \
  node scripts/smoke-distributed-manual-queue.mjs ./target/debug/z8run
node --test scripts/smoke-distributed-manual-docker.test.mjs
```

Use a disposable loopback `*_test` database with no URL options or production
data. This path verifies live PostgreSQL traffic on each route and the same
manual-queue fault behavior, but shares the host network namespace. The
Docker driver unit tests verify the private topology plan and HTTP bridge
without a daemon; they do not substitute for an actual Docker run.
