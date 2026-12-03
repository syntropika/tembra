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

Every connection starts with a mandatory greeting. The SDK sends `{"op":"hello"}` once. The
server answers `{"event":"ready","payload":{"maxPending":64,"maxFrame":65536}}`, using its
configured receiving limits. Application requests wait until that announcement is validated.
`remote.ready` resolves then. A request without a greeting, a repeated greeting or announcement,
or a response before the announcement closes the connection as a protocol error. Both peers must
support this exchange; there is no fallback to the previous protocol.

Infrastructure chooses the server's limits; Tembra does not estimate them from CPU or memory.
The TypeScript server defaults to 128 pending ordinary requests and 1 MiB per frame. The Rust
server defaults to 64 and 64 KiB. Both announce their actual configured values. Limits must be
positive safe integers. Authorization and remote-reference limits remain separate from flow control.

The client sends at most the smaller of its `maxPending` and the advertised `maxPending`.
It also limits outgoing frames to the smaller frame size, while its own `maxFrame` still bounds
incoming frames. Further ordinary requests wait in a FIFO on the client; a reply frees a slot.
FIFO governs transmission, not completion order. Queued arguments are encoded at submission and
cannot change while waiting. Frames prepared before the announcement are size-checked again before
delivery. Servers retain their own admission checks against peers that exceed the announced window.

The queue defaults to 1,024 requests and eight times the client's `maxFrame` in encoded bytes.
Configure `maxQueued` and `maxQueuedBytes` on `RemoteHost` to change those bounds. For ordinary
requests, a full count budget rejects only the new request with `exhausted/pending_requests`; a full
byte budget or an oversized frame answers `exhausted/frame_size`. Neither retries a request or
closes a healthy channel.
Zero disables the respective waiting budget; await `remote.ready` before requesting with no queue.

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

Cancellation removes an unsent request without sending a frame or consuming a server slot.
After transport delivery begins, cancellation rejects the caller and sends `cancel`, but retains
the slot until the server replies. Late acquisitions and resource results are released through
the existing cleanup path. Closing rejects active and queued requests with the connection's cause.
Local encoding failures return their slot; uncertain transport failures close the connection without
replaying work. Server rejections are never retried.

Releases have a separate sending window and a byte-bounded queue, so ordinary requests cannot block
cleanup. Their active window uses the same negotiated bound; queued release bytes remain limited
to the client's `maxFrame`. High-level reference and resource release operations, including cleanup
of late replies, close the connection if their release cannot be queued. This prevents silently
discarding ownership cleanup.
Cancel and resource-acceptance messages bypass ordinary admission.
Transport implementations must still bound their own queued and in-flight output bytes.

## Native Rust server

Enable `tembra`'s `rpc` feature and use `tembra::rpc::serve(host, options, send)`.
Construct `Options::new(principal, allow)` from trusted infrastructure. The policy receives `None`
for catalog discovery and `Some(key)` for acquisition. Configure `max_frame`, `max_pending` and
`max_references` before serving. Enable `views` when using native service access policies.

Feed complete incoming frames to `Connection::receive`. The sender accepts an entire encoded frame
or returns an error; it must never block the host executor and must bound queued and in-flight bytes.
Perform blocking I/O elsewhere and refuse a full queue. The required greeting advertises this
server's receiving window before application requests. The SDK applies the advertised outgoing frame
limit; the embedding must still configure the client's incoming limit for the server's responses.
Monitor `Connection::closed()` in the same transport pump as input/output and propagate
`close_cause()` when closing the real channel.
Use `close_with(error)` on transport failure. One task may await closure at a time. The connection
releases observations and claims and signals cancellation; managed callbacks can settle later.

Oversized initial State and results return `exhausted/frame_size` when the error fits. Oversized live
State and send failures close the entire channel. On a later connection, consumers can refuse to
reacquire that oversized view and acquire unrelated services. The embedding must map a terminal
resource cause to the transport's agreed close/error notification; JSON RPC adds no close envelope.
A disconnected call or oversized result can
have an unknown or already performed effect; Tembra never replays it.

SDK transports implement optional `close(cause?: unknown)`. `Channel.close` passes its terminal cause
after detaching listeners, so the embedding must report ownership closure in that method even when
its socket callback is detached. Handle or ignore the cause and wrap native platform close methods
rather than passing the cause as a socket close code. Nonfatal observer reports through `onError`
do not imply closure.

Run `just test-native-rpc` for actual Rust/SDK byte conformance.

## Optional infrastructure

`HostManager` starts, stops or replaces named hosts. Replacement creates new host memory.
`router()` selects a host before acquisition.
`coordinate()` prepares direct participants and decides commit or abort in memory.
It does not persist that decision or provide a durable distributed transaction.

See [Rust codec](../crates/runtime/src/codec.rs), [SDK codecs](../packages/ts/sdk/src/codecs/json.ts)
and [RPC transport](../packages/ts/sdk/src/infrastructure/rpc/channel.ts).
