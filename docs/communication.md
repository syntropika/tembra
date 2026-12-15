# Data and remote calls

Tembra separates engine metadata from application data.

| Boundary                           | Data path                                                     |
| ---------------------------------- | ------------------------------------------------------------- |
| Rust to Rust                       | Typed local values. No codec conversion for the call.         |
| JS to JS in one runtime            | Local values and callbacks. No codec conversion for the call. |
| Isolated Wasm orb to its host      | WIT-validated values cross the Wasm boundary.                 |
| Swift or Kotlin to the Rust kernel | JSON metadata commands and result envelopes.                  |
| React Native JS to the Rust kernel | A TurboModule sends metadata through Swift or Kotlin.         |
| Host to host                       | RPC sends encoded frames through an application transport.    |

The internal bridge uses JSON commands for declarations, identities and control.
It also carries scalar context metadata.
Regular state values and method arguments stay outside this metadata protocol.

## Native bindings

`TembraKernel.request()` exchanges JSON strings with the Rust metadata bridge.
UniFFI generates the bindings. Swift uses the C interface; Kotlin uses JNA on the JVM and Android.
Each request waits for the kernel result.
Kernel errors stay in the JSON result envelope. Binding failures throw native errors or exceptions.

React Native sends these requests through its TurboModule and the shared native bindings.
Orb callbacks, state values and method arguments stay in the JavaScript runtime.
The native packages expose metadata commands. They do not provide Swift or Kotlin orb execution or RPC clients.

See [Swift](swift.md), [Kotlin](kotlin.md) and [React Native](react-native.md) for platform use.

## Codecs

A **codec** converts portable data to bytes and back.
The host selects it. Both sides of a boundary must use the same contract.

The default JSON codec uses explicit tags for BigInt and bytes.
Use JS `BigInt` for integers outside the safe `Number` range.
Rust provides `codec::Integer` for portable decimal integers.
The optional `@syntropika/tembra-sdk/msgpack` codec preserves BigInts with an extension type.
Typed WIT state observations also use an explicit tag for finite floating-point values such as
`1e20` that lie outside the safe integer range. Clients still receive `number` for WIT floats
and `bigint` for WIT 64-bit integers. Custom codecs receive the original domain values.
Ordinary untyped numbers outside the safe integer range remain refused by the JSON codec.
Binary encoding alone does not fix numeric precision.
Provide a custom codec for other data types.

## Remote references

`serve(host, transport, options)` exposes a host.
`new RemoteHost(transport, options)` connects a client.
Import both from `@syntropika/tembra-sdk/rpc`.
The transport supplies `send`, `listen` and `close` over byte frames.
Server infrastructure supplies the trusted principal and acquisition policy.

A connection owns its remote references and state mirrors.
Disconnect invalidates them. Reconnect with a new peer and acquire current state again.
A disconnected call can have an unknown outcome; it is not retried automatically.
RPC does not copy a local context or opaque storage reference to another host. Generated clients
can exchange owned WIT resources with native and compiled providers on the Rust server; see
[WIT resources over RPC](rpc-resources.md) for the API and ownership behavior.

## RPC flow control

Every connection uses RPC protocol version 2. The client starts with
`{"op":"hello","payload":{"version":2,"maxFrame":65536}}`. The server responds with its
configured receiving limits, for example
`{"event":"ready","payload":{"version":2,"maxPending":64,"maxFrame":65536}}`.
Application requests wait until the announcement is validated. The SDK's `remote.ready`
resolves then. A mismatched version, repeated greeting or announcement, or an application frame
before the required greeting or announcement closes the connection as a protocol error.
A silent peer leaves negotiation pending until the transport closes. The embedding sets any
negotiation deadline and closes the transport when it expires.

The JavaScript server defaults to 128 pending ordinary requests and 1 MiB per frame. The Rust
server defaults to 64 and 64 KiB. Limits must be positive safe integers. Both peers send frames
within the smaller of the two `maxFrame` values. Embeddings configure their frame limits to fit
every hop on the transport path, including any relay. Authorization and remote-reference limits
remain separate from flow control.

Clients default to 64 active ordinary requests and use the smaller of their own limit and the
server's announcement. Further requests wait for credit. A reply frees a request slot, including
the initial result of a streaming call. Clients send the oldest eligible request first. A full
stream window can delay stream calls while other requests proceed. Clients capture arguments at
submission and assign request IDs as frames enter transport. Servers enforce their announced
limits independently.

The ordinary queue defaults to 1,024 entries. The encoded byte budget defaults to eight times
the default frame size (65,536 bytes) in Rust and eight times the configured `maxFrame` in the
SDK. Configure
`maxPending`, `maxQueued` and `maxQueuedBytes` on `RemoteHost`, or `max_pending`, `max_queued`
and `max_queued_bytes` on Rust's `ClientOptions`. When either queue budget is full, submissions
keep their captured arguments while waiting for credit. Memory held by those submissions
depends on how many calls the application issues concurrently. An empty queue can admit one
frame larger than its byte budget. A zero entry budget means submissions wait directly for a request
slot. If the encoded request exceeds the negotiated frame limit, it returns
`exhausted/frame_size` before delivery. Frames captured before the announcement are checked
again against the negotiated limit. Use a WIT [byte stream result](#rpc-byte-streams) for binary
payloads that do not fit a single frame.

```ts
serve(host, serverTransport, {
  principal: "reader",
  maxPending: 32,
  maxFrame: 65536,
});
const remote = new RemoteHost(clientTransport, {
  maxPending: 128,
  maxQueued: 512,
  maxQueuedBytes: 2 * 1024 * 1024,
});
await remote.ready; // This connection sends at most 32 ordinary requests concurrently.
```

Cancellation removes an unsent request before delivery. No request or `cancel` frame is sent for
it, and it consumes no server slot. The SDK can send `release` to clean up owned WIT arguments
the call already consumed.
After transport delivery begins, cancellation rejects the caller and sends `cancel`, but retains
the slot until the server replies. Late acquisitions and resource results are released through
the existing cleanup path. Closing rejects active and queued requests with the connection's cause.
Local encoding failures return their slot; uncertain transport failures close the connection without
replaying work. Server rejections are never retried.

Releases have a separate sending window with the same negotiated bound and a queue limited to
the client's `maxFrame` bytes. Negotiation, releases, cancellation, resource acceptance and
stream credit use reserved write capacity. Buffered transports can provide
`Transport.sendControl` in the SDK or `Client::with_control_sender` in Rust. A shared sender
must provide the same capacity for control work. Classify control by the validated RPC message
type. Give transport-native pings and pongs the same independent capacity after validating them
at the transport layer. Preserve the order of frames already accepted by the writer; controls
can bypass ordinary frames still waiting for capacity. A valid cancel can use the reserve at any
size within the negotiated frame limit. Malformed controls fail with a typed protocol error and
frames above the negotiated limit fail with `exhausted/frame_size`.

Each client caps concurrent control writes at 16, including reentrant Rust sender calls.
In the SDK, asynchronous release writes can occupy up to half of these slots, leaving capacity
for one-way messages. This reserve lets cleanup and credit reach the peer under ordinary
saturation and bounds memory when control writes stall. Transport implementations must bound their own
queued and in-flight output bytes after accepting a frame. If release cleanup exhausts its
own capacity or delivery fails, the connection closes and the host drains its claims.
With the Rust server, use each request ID once per connection, including releases and refused
requests. IDs may arrive out of order. The server coalesces adjacent IDs and closes the
connection with `exhausted/request_ids` if the history would require more than 4,096 ranges.

## Native Rust server

Enable `tembra`'s `rpc` feature. Use `tembra::rpc::serve_with_backpressure(host, options, ready, send)`
for a bounded carrier, or `serve(host, options, send)` for a synchronous sender with capacity
guaranteed at handoff.
Construct `Options::new(principal, allow)` from trusted infrastructure. The policy receives `None`
for catalog discovery and `Some(key)` for acquisition. Configure `max_frame`, `max_pending`,
`max_references` and `max_streams` before serving. Enable `views` when using native service access policies.

Feed complete incoming frames to `Connection::receive`. A carrier that allocates input capacity
by lane can call `classify_request(bytes, frame_limit)` on complete frames, using
`Connection::frame_limit()` on the host executor or the same negotiated limit in its reader.
Classification validates wire shape and size. The connection checks sequencing, stream credit and
authority. Keep control input available while ordinary dispatch is paused. On one ordered byte
stream, stage ordinary frames within the announced request window so the reader can reach controls.

The `ready(kind, bytes)` future waits for room for the entire frame in the indicated lane. A zero
byte count probes ordinary capacity for admission without reserving it. Wake all eligible waiters
when the carrier drains and ensure a nonzero readiness result guarantees the immediately following
`send(kind, frame)`. Track queued and in-flight bytes until the transport finishes writing. Use
separate count and byte capacity for control, sized for a complete negotiated frame. The server
holds ready replies until handoff, pauses ordinary admission while the carrier is full, and returns
request credit when it publishes a reply. Report a terminal write failure through `send` or
`Connection::close_with`.

Carry complete, ordered byte frames in both directions. Metadata frames use JSON on the Rust server,
and stream chunks carry raw bytes.
Monitor `Connection::closed()` in the same transport pump as input/output and propagate
`close_cause()` when closing the real channel.
Use `close_with(error)` on transport failure. One task may await closure at a time. Close the
connection before awaiting host shutdown so stalled carrier writes can settle. The connection
releases observations and claims and signals cancellation; managed callbacks can settle later.

Oversized initial State and results return `exhausted/frame_size` when the error fits. Oversized live
State and send failures close the entire channel. On a later connection, consumers can refuse to
reacquire that oversized view and acquire unrelated services. The embedding must map a terminal
resource cause to the transport's agreed close/error notification; JSON RPC adds no close envelope.
A disconnected call or oversized result can
have an unknown or already performed effect; Tembra never replays it.

SDK servers serialize ordinary writes and pause ordinary admission while a write is stalled. A
buffered SDK transport can implement `waitForCapacity()` to pause admission as soon as its ordinary
lane fills, and must await room for the entire frame in `send`. Use `sendControl` for independent
output and settle outstanding writes and capacity waits on transport closure. A peer exceeding
the advertised request window receives a typed terminal error on the buffered Rust server or SDK
server.

SDK transports implement `close(cause?: unknown)`. `Channel.close` passes its terminal cause
after detaching listeners, so the embedding must report ownership closure in that method even when
its socket callback is detached. Handle or ignore the cause and wrap native platform close methods
rather than passing the cause as a socket close code. Nonfatal observer reports through `onError`
do not imply closure.

Run `just test-native-rpc` for actual Rust/SDK byte conformance.

RPC call deadlines travel as relative budgets measured at send time and started on receipt, so
transit time does not consume that budget on peers that share no clock. When its deadline expires,
the caller sends cancellation through the reserved control path.

## RPC byte streams

A checked WIT call to the Rust server can publish a byte stream as the whole result of an async
freestanding function. The result arrives while the producer still owns its physical work.
The SDK's generated client returns a `Promise<AsyncIterableIterator<Uint8Array>>`:

```wit
read-file: async func(path: string) -> stream<u8>;
```

```ts
const chunks = await files.readFile(path);
for await (const chunk of chunks) {
  await destination.write(chunk);
}
```

The call deadline covers opening the stream through its initial reply. After that reply the
stream remains open until the producer ends or the consumer cancels or closes it.

Breaking the loop or calling `chunks.return?.()` cancels the stream. Call `return()` explicitly
when abandoning an iterator before the first read. A context signal supplied
to the generated call also cancels it, including after the result arrives. Each iterator has
one pending read at a time. A producer failure rejects a read with the typed code, reason and
message, even after earlier reads succeeded. A transport loss fails pending reads and requests.

The Rust caller uses `tembra::rpc::Client`. Create it with a bounded sender, attach its
`receive` callback to the transport, and call `start` to send its greeting. Use
`request("get", ...)` with `resources: 1` to acquire the reference and signature. Pass the
[captured WIT call payload](rpc-resources.md#protocol) to `call_stream`. The resulting
`RemoteByteStream` implements `futures::Stream<Item = tembra::Result<Vec<u8>>>`. Dropping it
cancels the remote call. Call `Client::close_with` when the transport fails and monitor
`Client::closed` for terminal failures detected by Tembra.

### Stream limits and wire frames

- A stream result uses the ordinary reply `{"id":17,"ok":{"stream":17}}`. The originating request
  ID identifies the stream for its lifetime. The Rust server reserves one slot before producer
  entry and returns the ordinary request slot before sending the stream result. The stream slot
  stays reserved through producer settlement. The server's `Options::max_streams` defaults to 32
  per connection. It refuses excess submissions with `exhausted/streams`.
- Clients independently default to 32 pending or open stream results per connection. Set Rust's
  `ClientOptions::max_streams` or the SDK client's `maxStreams` to configure the limit. A stream call
  reserves its slot before delivery and gives it back after an initial refusal or a `stream-end`
  event. Returning an iterator, aborting it, or dropping a Rust stream sends cancellation and keeps
  the slot until the terminal event. Zero disables stream calls with `exhausted/streams`.
- While stream slots are full, further stream calls wait in call order using the ordinary
  queue. Other requests can use available request slots while stream calls wait. Dropping
  a waiting Rust future or aborting a waiting SDK call removes its submission and returns any
  queue credit it held. No `call` or `cancel` frame is sent for that submission. SDK cleanup
  can send `release` for owned WIT arguments through the reserved write path. Connection close
  rejects waiting calls with its cause.
- A compiled producer holds its revision's Store until it physically settles. While that
  producer depends on remote reads, calls and factory admission on the same revision return
  `unavailable/wasm_executor_busy`. Calls on other revisions can proceed. Drain or close the
  stream before retrying against its revision.
- Each read sends `{"op":"pull","payload":{"id":17,"bytes":65527}}` for one data frame.
  The available byte credit is at most `min(negotiated maxFrame, 65536) - 9`. A shorter frame
  consumes the entire grant. The sender waits for fresh credit, letting requests and notifications
  use the transport between chunks. The receiver holds at most one granted chunk. The sender
  holds at most one portable producer chunk of up to 64 KiB and splits it across grants as needed.
  The native and compiled producer paths use the same flow control.
- Each chunk starts with byte `0xff`, followed by the unsigned 64-bit little-endian stream ID
  and the raw bytes. The ID is a positive JavaScript safe integer. RPC metadata uses the peer's
  codec, which must reserve `0xff` as a leading byte. Raw bytes use the existing byte transport
  directly and add nine bytes of framing per chunk.
- A clean end sends `{"event":"stream-end","payload":{"id":17}}`. A failure adds an `error` field
  inside `payload` with the usual `code`, `reason` and `message`. The server ends the stream
  after physical settlement. A consumer's ordinary one-way `cancel` with that ID closes the
  portable end and signals the producer's existing call context. Connection closure cancels
  all stream calls and releases their state as callbacks settle. Transport writes are never replayed.
  Between pulls, a settled producer failure ends the stream and releases its slot. A successful
  producer's buffered bytes remain available to read. A chunk or terminal preceding its stream
  result fails the receiving client. The Rust server ignores valid late pulls and cancels after
  the stream has settled and released its registration.

## Optional infrastructure

`HostManager` starts, stops or replaces named hosts. Replacement creates new host memory.
`router()` selects a host before acquisition.
`coordinate()` prepares direct participants and decides commit or abort in memory.
It does not persist that decision or provide a durable distributed transaction.

See [Rust codec](../crates/runtime/src/codec.rs), [SDK codecs](../packages/ts/sdk/src/codecs/json.ts)
and [RPC transport](../packages/ts/sdk/src/infrastructure/rpc/channel.ts).
