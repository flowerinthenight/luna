## Context

See proposal.md for motivation. The constraints that shape the approach:

- **DuckDB has no async API.** `Connection::execute` and `Statement::query_arrow` are blocking calls that can occupy a thread for seconds. Nothing in duckdb-rs returns a future, so there is no way to `.await` database work directly.
- **`duckdb::Connection` is `Send` but not `Sync`** (`unsafe impl Send for Connection {}`, duckdb-1.4.3 `src/lib.rs:231`, with no `Sync` impl). It can move between threads but cannot be shared by reference across them.
- **`try_clone()` opens a new connection to the same database instance**, so each clone is its own session with its own transaction state.
- **Arrow's `StreamWriter` requires `std::io::Write`**, which is synchronous. This is what forced `ipc_writer.rs` to bridge back into the runtime with `Handle::block_on`.
- **The wire protocol has no request identifier**, so responses must stay in request order. This bounds how much per-connection concurrency is even expressible.
- `luna-go` is a `database/sql` driver, so real-world concurrency arrives as many sockets, not many in-flight requests per socket.

## Goals / Non-Goals

**Goals:**

- One idiomatic tokio task per connection, with blocking database work isolated on the blocking pool.
- No `block_on` anywhere in the request path.
- Session state that matches the connection lifetime, as the specs require.
- An explicit, tunable bound on concurrent database work.
- Framing that consumes its buffer completely and refuses absurd lengths.

**Non-Goals:**

- Per-connection pipelining and request multiplexing. Responses stay strictly FIFO.
- Any change to the request or response wire format.
- Distributing queries across hedge-rs cluster members. `op_handler.rs` stays log-only. This is committed roadmap work rather than a hypothetical, but no part of it lands here, and the first decision below explains why it does not argue for this design either way.
- An idle-connection or long-transaction reaper. Noted under Risks as future work.

## Decisions

### Keep the server async rather than going thread-per-connection

Every other decision in this document answers "given an async server, how do we drive a synchronous database library?" That premise deserves an argument, because the alternative is real and is not obviously worse.

DuckDB is synchronous, and the protocol is strictly FIFO per connection, so a server built on `std::net::TcpListener` with one OS thread per connection and blocking I/O would work. In that design the `Connection` is an ordinary local variable living exactly as long as its thread, `StreamWriter` writes straight to the `TcpStream` because both sides are synchronous, and there is no `spawn_blocking`, no channel, no ownership hand-off through a `JoinHandle`, and no `block_on` anywhere. It is materially less code than what follows.

It also removes this design's worst risk rather than mitigating it. Because a blocking task cannot be cancelled, an async server whose client disconnects mid-query keeps running that query to completion while holding a permit, which is why the Risks section needs a `blocking_send` check plus `interrupt_handle()` as escalation. In a thread-per-connection server the next socket write fails with `EPIPE`, the error propagates immediately, and the loop ends. The problem is an artifact of the async boundary.

The argument that decides it is connection count against thread count.

**Idle connections are decoupled from active queries, by design.** `luna-go` is a `database/sql` driver, so clients hold pooled connections open between statements, and the concurrency bound below deliberately caps queries executing at once to roughly the CPU count. Those two facts together mean a healthy Luna has many connections and few running queries: most sockets at any instant are idle or waiting on a permit. Thread-per-connection prices that badly, spending an OS thread on every idle pooled connection, whereas the async design spends a task (hundreds of bytes) on an idle connection and a pool thread only for the duration of an actual query. The larger the ratio of connections to permits, the more that gap matters, and the concurrency cap guarantees the ratio is large.

**Paradigm risk against the change's purpose.** This change exists to fix a concurrency model and a session-scope bug in a codebase already built on tokio, under no test coverage. Converting to a synchronous server is a strictly larger rewrite than cleaning up the async one, for a benefit that is real but modest. That is a poor trade when the priority is fixing the transaction bug without introducing new ones.

Two arguments that do *not* hold, recorded so they are not reached for later.

*"A tokio runtime is already in the process for hedge-rs, so async is free."* It is not. `hedge_rs` depends on `spindle_rs`, which constructs its own runtime on a thread it owns (`spindle_rs-1.2.27/src/spindle.rs:448`) that luna cannot share, and that path only runs when `--hedge-db` is set, which is off by default. The runtime in `main.rs` exists solely for the TCP server and would not exist in a sync design. What is true is narrower: the tokio crate stays in the dependency tree either way, since `hedge_rs` pulls it with `features = ["full"]`, so the sync design saves no compile-time dependency.

*"Distributed query routing is concurrent network fan-out, which favors async."* It does not, and the reverse is closer to true. Routing will be built on hedge-rs, which uses no tokio at all: it is `std::net` with thread-per-peer (`hedge_rs-1.2.15/src/hedge.rs:11,227,291,330,451`), its `send()` blocks on a crossbeam channel (`hedge.rs:535-549`), and its `broadcast()` streams replies through a `std::sync::mpsc::Sender` (`hedge.rs:554`). hedge-rs performs the fan-out internally with its own threads, so luna never writes concurrent fan-out logic; it makes one blocking call. From an async connection task that call needs `spawn_blocking` plus a bridge from a std channel into async, while a synchronous connection thread would simply call it. hedge-rs is staying synchronous, so this is settled rather than provisional: **routing fits the thread-per-connection design better, and async is chosen despite that, not because of it.**

The margin here is therefore narrower than it first appears, and it rests on connection-to-query ratio rather than on anything about cluster work. What would change the answer: if Luna's deployments turn out to hold only a handful of concurrent connections, the idle-cost argument largely evaporates and the synchronous design becomes the better one on simplicity alone.

### Spanner's async client does not reach this server

Recorded because the next reader will wonder what happens when two runtimes meet. `spindle_rs` talks to Cloud Spanner through `gcloud-spanner` 1.6.0, which is fully async, but it wraps that client in a runtime it constructs and owns on its own thread (`spindle_rs-1.2.27/src/spindle.rs:448-450`) and presents a blocking API outward. hedge-rs above it is synchronous throughout. So Spanner's executor is two layers below luna, never shares luna's runtime, and only runs at all when `--hedge-db` is set. There is no nested-runtime hazard in the request path and nothing here constrains this change.

### Use `spawn_blocking` rather than a hand-rolled thread pool

The blocking DuckDB call moves into `tokio::task::spawn_blocking`, called directly from the connection task. This is the standard translation of Go's "goroutine blocks, runtime handles it" model: Go detaches a blocked goroutine from its P automatically, tokio requires the handoff to be explicit.

*Alternatives considered.* Keeping `WorkPool` with the `block_on` calls replaced: retains a fixed thread count that cannot adapt, plus the channel round-trip, for no benefit over the built-in pool. `block_in_place`: only valid on the multi-thread runtime, and it evicts the current worker thread, which is worse than a purpose-built pool for calls this long. A true async DuckDB wrapper: does not exist, and writing one is out of proportion to this change.

### Thread connection ownership through the `JoinHandle`

Each connection task holds an `Option<Connection>`. Per statement it `take()`s the connection, moves it into the blocking closure, and recovers it from the closure's return value:

```
let conn = slot.take().expect("connection present between statements");
let handle = spawn_blocking(move || { let out = run(&conn, sql); (conn, out) });
let (conn, out) = handle.await?;
slot = Some(conn);
```

`Connection` is `Send`, so the move is sound, and no lock is involved. Because the protocol is FIFO, only one statement per connection is ever in flight, so the `Option` is never observed empty from elsewhere.

*Alternative considered.* `Arc<Mutex<Connection>>` locked inside the blocking task. It compiles and is slightly less fiddly, but it adds a lock that can never be contended given FIFO ordering, and it hides the invariant that the connection belongs to exactly one statement at a time.

### Stream Arrow batches over a bounded `tokio::sync::mpsc`

Inside the blocking task, `StreamWriter` writes into a `Vec<u8>`. After the schema and after each record batch the buffer is drained and sent with `blocking_send` on a `tokio::sync::mpsc::Sender<Vec<u8>>` of small capacity (4). The connection task drains the receiver and `write_all`s each chunk.

This keeps the incremental streaming the current code has, satisfies the spec's backpressure requirement for free (a slow client fills the channel, `blocking_send` parks the producing thread), and deletes `ipc_writer.rs` outright because `StreamWriter` now targets plain memory.

Note that `Sender::blocking_send` is itself `block_on(self.send(value))` (tokio-1.49.0, `src/sync/mpsc/bounded.rs:1046-1048`) and panics if called from an asynchronous execution context, so this does not eliminate that hazard class outright. What it does is make the invariant local and structural: the call sits inside a `spawn_blocking` closure, and such threads are definitionally not async contexts. The hazard in `ipc_writer.rs` is that it is a generic `impl std::io::Write` whose correctness depends on which thread happens to invoke the trait method, so any future caller inherits it invisibly.

*Alternatives considered.*

*Serialize the whole response into one `Vec<u8>`* and write it after the blocking task returns. Much simpler, but buffers the entire result in memory, a real regression for an OLAP server whose stated purpose includes larger-than-memory workloads.

*Keep `IpcWriter`, swapping `std::sync::Mutex` for `tokio::sync::Mutex`.* Does not remove the `block_on`, which is the actual hazard.

*Use `tokio_util::io::SyncIoBridge`.* This is the ecosystem's answer to exactly this problem: it wraps an `AsyncWrite` as a `std::io::Write` specifically so it can be driven from `spawn_blocking`. It would let the blocking task take the socket's write half directly and hand it to `StreamWriter`, deleting the channel and the chunking logic entirely:

```
let bridge = SyncIoBridge::new(write_half);   // constructed in async context
spawn_blocking(move || {
    let mut sw = StreamWriter::try_new(bridge, &schema)?;
    for rb in batches { sw.write(&rb)?; }     // straight to the socket
});
```

It is worth being clear that this is the same mechanism as the code being deleted. Its `Write` impl is `self.rt.block_on(src.write(buf))` (tokio-util-0.7.16, `src/io/sync_bridge.rs:313-316`), and `new()` captures `Handle::current()`, so it panics if constructed outside a runtime and panics if used inside one. Its own documentation states the bridge *must* be moved onto a thread outside the runtime. So `SyncIoBridge` is `IpcWriter` done correctly, with the invariant documented and conventionally enforced rather than accidental.

Rejected because it puts the socket write inside the uncancellable blocking task. The async side then cannot apply a write timeout, react to shutdown, or abandon a stalled client, since none of those can interrupt a `spawn_blocking` call in progress. With the channel the connection task retains ownership of the socket and keeps all three options. `tokio-util`'s own docs additionally warn about blocking-pool saturation from this pattern, which matters here because the same pool runs every query.

This is a genuine trade-off rather than a clear win: `SyncIoBridge` is materially less code. If the timeout and shutdown controls turn out to be unnecessary in practice, switching to it later is a contained change to the response path alone.

### Replace the framing loop with a `tokio_util::codec::Decoder`

A `Decoder` implementation parses `$<len>\r\n<prefix><payload>\r\n` from a `BytesMut` and is driven by `FramedRead`. The decoder owns the leftover buffer between calls, which is precisely what the current loop lacks: it rebuilds `accum` each iteration and drops anything past `len + offset`. Length validation against the 16 MiB ceiling happens at header parse time, before any payload is accumulated.

`tokio-util` 0.7.16 is already in `Cargo.lock` transitively, so enabling the `codec` feature as a direct dependency adds no new crates to the tree.

*Alternative considered.* Patching the existing loop to carry a residual buffer. It would work, but reimplements what `Decoder` already provides and keeps the length check tangled with the read loop, where enforcing it pre-accumulation is easy to get wrong.

### Two-level concurrency bound

A `tokio::sync::Semaphore` sized to `--max-concurrent-queries` (default: CPU count) is acquired around the `spawn_blocking` call. Separately, the runtime is built with `max_blocking_threads` set a modest amount above that value, so the blocking pool cannot balloon toward its 512 default.

The semaphore is the meaningful limit. DuckDB parallelizes *within* a query, so N concurrent queries already multiply into far more than N threads of actual work. Tokio's semaphore is FIFO-fair, which gives the spec's "requests wait, they are not rejected" behavior without extra queueing logic.

*Alternative considered.* Relying on `max_blocking_threads` alone. It bounds threads but not queued work, and it conflates "how many blocking tasks may run" with "how much database parallelism is healthy", which are different numbers.

### Authentication stays a per-connection state machine

The `AUTH` exchange remains inside the connection task as a local `bool`, checked before dispatching any statement. It is not database work, so it does not go through `spawn_blocking`, with one exception: `bcrypt::verify` is deliberately expensive CPU work and belongs on the blocking pool. It does not take a semaphore permit, since it is not database work and gating it behind query slots would let a query backlog stall logins.

### Error handling at the listener

`accept()` errors are logged and the loop continues, with a short backoff on repeated failures so an `EMFILE` condition does not spin. `bind()` moves out of the spawned thread so its error returns to `main` and the process exits non-zero, per the spec's startup requirement.

## Risks / Trade-offs

**A slow client holds a semaphore permit for the duration of its read.** The producing blocking task parks on `blocking_send`, keeping its permit, so a handful of slow readers could occupy every slot. → Not a regression: today a slow client pins one of the `num_cpus * 2` pool threads the same way. The bounded channel gives a few batches of slack. If this proves real in practice, the follow-up is a write timeout or a permit released at first-batch rather than last, both of which are additive.

**`spawn_blocking` tasks cannot be cancelled.** If a client disconnects mid-query, dropping the connection task does not stop the running DuckDB call, which continues to completion holding a permit. → Two mitigations, in order: the blocking closure checks the result of each `blocking_send` and returns early once the receiver is gone, which bounds the waste to one batch; and `Connection::interrupt_handle()` (duckdb-1.4.3 `src/lib.rs:627`) returns a `Send + Sync` handle that can be fired from the connection task's drop path to abort the query outright. Implement the send check now, since it is nearly free; treat the interrupt handle as the escalation if abandoned queries show up in practice.

**A client can now hold a transaction open indefinitely.** Per-connection sessions make long-lived transactions possible where they previously could not work at all. Under DuckDB's optimistic concurrency, a long reader raises the chance of write conflicts for others. → Accepted for this change and called out as a Non-Goal. It is the correct semantics; an idle-transaction timeout is a separate proposal if it becomes a problem.

**Per-connection DuckDB connections cost more than per-request clones at rest.** Many idle clients each pin a connection. → The per-connection overhead is small, the client is a pooling `database/sql` driver so socket counts stay modest, and the alternative is the transaction bug this change exists to fix.

**No existing test coverage for the TCP server.** A rewrite of the read path with no regression net is the largest practical risk in this change. → The task breakdown puts integration tests for framing, auth, ordering, and session scope ahead of deleting the old path, so the new implementation is validated against the old behavior rather than against assumptions.

## Migration Plan

Single-process change, no persistent state, no protocol change, so deployment is a binary replacement with no coordination. The in-memory database is empty at startup either way.

Rollback is reverting the commit and redeploying. Clients require no change in either direction; `luna-go` and `lunactl` are unaffected.

The one behavior a rollback would reintroduce is the transaction bug, so any client code written to depend on working multi-statement transactions would break on downgrade. Worth noting in the release notes.

## Open Questions

- The exact value for `max_blocking_threads` relative to `--max-concurrent-queries`. It only needs headroom for `bcrypt` verification and any non-query blocking work, so a small constant above the semaphore size is sufficient. Safe to settle during implementation.
- Whether the startup log should report the resolved concurrency limit alongside the existing `api=`/`node=` line or on its own. Cosmetic.
