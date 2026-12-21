# @shallabuf/core

The client for the Shallabuf realtime service:
one WebSocket connection, the channels joined on it and the presences in each.
It runs wherever a `WebSocket` exists: browsers, Deno, Node 22 and later.

## Usage

```ts
import { createClient } from "@shallabuf/core";

const client = createClient({
  url: "wss://realtime.shallabuf.com",
  // Ask your own backend, which issues the token for the signed-in user.
  // `signal` aborts when `disconnect` is called first.
  getToken: async (signal) => (await fetch("/api/token", { method: "POST", signal })).text(),
});

const canvas = client.channels.join("canvas:42");

canvas.presences.own.set({ x: 10, y: 20 });
canvas.presences.own.patch({ x: 11 });

await client.connect();

// every other connection's presence, by connection id: one user on two tabs has two
canvas.presences.others.byConnection;

canvas.leave();
await client.disconnect();
```

A channel can be joined and written to before `connect`:
the client sends everything once a connection is open.

## Options

| Option                | Default | Meaning                                                                                   |
| --------------------- | ------- | ----------------------------------------------------------------------------------------- |
| `url`                 |         | The service's `ws:` or `wss:` address. `createClient` throws a `TypeError` for any other. |
| `getToken`            |         | Fetches the access token for a connection.                                                |
| `maxConnectAttempts`  | 5       | How many tries opening a connection gets, and renewing its token.                         |
| `disconnectTimeoutMs` | 5000    | How long `disconnect` waits for the service to answer its close.                          |
| `batchWaitMs`         | 10      | How long messages wait for more before they're sent; each new one starts the wait again.  |
| `maxBatchWaitMs`      | 50      | How long the oldest message waits at most, however many keep coming.                      |
| `maxMessageBytes`     | 65536   | The most bytes one WebSocket message holds; more waiting are sent at once, in several.    |

`createClient` throws a `TypeError` for a timing that can't work:
one that isn't a positive number, or a `batchWaitMs` over `maxBatchWaitMs`.

## Status

`client.status` is one of:

- `idle`: no connection, and none under way: before the first `connect`, and after a `disconnect`.
- `connecting`: opening a connection on `connect`.
- `reconnecting`: opening a connection in place of one that ended.
- `open`: authenticated, and sending.
- `disconnecting`: `disconnect` closed the connection, and the service hasn't answered yet.
- `closed`: the client stopped trying; `connect` starts again.

| Call         | Resolves                                   | Rejects                                                                             |
| ------------ | ------------------------------------------ | ----------------------------------------------------------------------------------- |
| `connect`    | once `open`, however many tries that takes | with the last try's error once they are used up, or an `AbortError` on `disconnect` |
| `disconnect` | once `idle`                                | never                                                                               |

A second `connect` while one is under way gets the same promise,
and `connect` on an open client resolves at once.
`connect` while `disconnecting` rejects at once.
`disconnect` waits `disconnectTimeoutMs` at most for the service's answer:
on a dead network it never comes.

`client.on("status", listener)` hears every change of `client.status`,
and returns the function that stops it:

```ts
client.on("status", ({ status, previous }) => {
  // e.g. show "reconnecting…" while status is "reconnecting"
});
```

A listener runs in a microtask after the change, once the client has finished the step that made it,
so it may call `connect` or `disconnect`;
`client.status` may have moved on since, and the event says which change it reports.

## What the client does on its own

| Situation                                                              | Behaviour                                                                                                      |
| ---------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- |
| A socket opens                                                         | Sends the token alone, and waits for the service to accept it.                                                 |
| A try fails: the token fetch, the socket, the token                    | Tries again with backoff and a new token, up to `maxConnectAttempts` tries.                                    |
| The runtime refuses the socket, e.g. `ws://` from an `https://` page   | Stops at once: it refuses every time.                                                                          |
| The service closes for the client's fault (1003, 1008, 1009)           | Stops at once: another try would end the same way.                                                             |
| An open connection ends with 1001, 1006, 1011, 1012, 1013 or 4000–4002 | Reconnects with a new token.                                                                                   |
| An open connection ends with any other code                            | Stops: the status is `closed`.                                                                                 |
| A new connection opens                                                 | Joins again every channel the app is in, and sends each one's presence whole.                                  |
| The token nears its expiry                                             | Calls `getToken` at about half the lifetime left, with jitter, and renews on the same connection.              |
| A renewal fails                                                        | Tries again with backoff, up to `maxConnectAttempts` tries; then the connection lives until the token expires. |

## Sending

Every message but `auth` goes through one queue, which sends them as JSON arrays:
once nothing new has come for `batchWaitMs`, `maxBatchWaitMs` after the oldest at most,
or at once when they're over `maxMessageBytes`.
A batch saves round trips, not rate:
the service charges each message in it against the connection's rate,
so an app throttles writes that come as often as pointer events.
A message over `maxMessageBytes` goes out on its own,
and the service closes the connection with 1009 for it.
That is a bug in the app, e.g. a presence too large for one message,
so the client stays `closed`: a new connection would send the presence again.

The queue holds messages while no connection is open,
and drops them when a connection closes:
a new connection starts from the channels and their presences, not from what the last one had yet to send.

## Channels

`client.channels.join(name)` returns the channel for `name`,
the same one every time while the client has it.
It throws a `TypeError` for an empty name, or one over 256 bytes of UTF-8.
`channel.leave()` takes the connection out of it.
Once the service confirms, or the connection ends while leaving,
the client drops the channel, and `channel.on("left", listener)` hears of it:

```ts
canvas.on("left", ({ message }) => {
  // message: the `left` as it came, or `null` when the connection ended while leaving
  // joining the name again makes a new channel
});
```

A channel asks the service for one change at a time, and the service answers each:

- A `leave()` made while joining goes out once the service has joined the channel.
- A `join(name)` made while leaving goes out once the service has left it.
- The last call wins: `join`, `leave`, `join` before any answer leaves the channel joined.

`channel.id` is the id the service gave the channel, `null` until it's joined and once it's left.
A channel the service refuses to join is dropped: no later connection joins it.
`channel.on("refused", listener)` hears of it, with the `join_refused` as it came:

```ts
canvas.on("refused", ({ message }) => {
  // message.code, e.g. `limit_exceeded`; joining the name again makes a new channel
});
```

`disconnect` drops every channel, and leaves each one as `left` would, without the event:
its own presence stops sending, and its others depart with `message: null`.

## Presences

`channel.presences.own` is this connection's presence in the channel:

- `value`: the presence as the app last wrote it, `null` before any write.
- `set(payload)`: replaces it.
- `patch(payload)`: merges into it, as [RFC 7396](https://www.rfc-editor.org/rfc/rfc7396) defines: `null` removes a member.

Writes are sent once the channel is joined, and only then;
writes made before go out whole, as one message.
When the service refuses a write, `value` becomes what the service holds,
and `own.on("refused", listener)` hears of it:

```ts
canvas.presences.own.on("refused", ({ value, message }) => {
  // value: the presence now, as the service holds it
  // message: the `presence_refused` as it came, e.g. its `code`, `limit_exceeded`
});
```

`channel.presences.others` holds every other connection's presence,
the same user's other connections included:
`byConnection` maps each connection id to its presence.
They are cleared once the channel is left, and when the connection ends;
the next join brings every presence in the channel again.

`others.on(event, listener)` calls `listener` after each change, once `byConnection` shows it,
and returns the function that stops it:

```ts
const stop = canvas.presences.others.on("updated", ({ presence, message }) => {
  // presence: the presence after the change
  // message: the service's message as it came, e.g. a `presence_patched` and its patch
});
```

| Event      | When                                                   | `message`                                                                           |
| ---------- | ------------------------------------------------------ | ----------------------------------------------------------------------------------- |
| `arrived`  | a connection's presence appears                        | the `presence_arrived`                                                              |
| `updated`  | a presence held changes: replaced whole, or patched    | the `presence_arrived` or `presence_patched`                                        |
| `departed` | a presence goes away, and `presence` is as it last was | the `presence_departed`, or `null` when the connection itself is out of the channel |

When the channel is left, or the connection ends, every presence departs with `message: null`,
and after a reconnect each one arrives again.
A listener that throws doesn't stop the others:
its error is reported like any uncaught one, to `window`'s `error` event in a browser,
and as `uncaughtException` in Node, which ends the process unless the app handles it.

## Tokens

`getToken` returns the access token as a string.
The client reads the token's `exp` claim to time its renewal, and checks nothing else about it.
The renewal comes at half the lifetime left, a tenth of it earlier or later at random,
so clients that connected together don't all renew together.
A token without `exp` is never renewed.

## Development

```sh
pnpm install
pnpm test
pnpm test:unit   # the module tests alone, without Docker
pnpm test:e2e    # the client's tests, against the service in Docker
pnpm test:cov
pnpm typecheck   # the library's source is checked a second time without Node's types
pnpm lint
pnpm fmt
pnpm build
```

Tests of one module sit beside it in `src/`.
Tests of the client through its public API are in `tests/`,
against the realtime service and its dependencies in Docker,
reached through a proxy in `tests/helpers/` that adds the faults the service never produces on demand.
They need Docker, and the service's image, built from the repository root:

```sh
just image realtime   # again after changing the service
```

The files in `src/protocol/` are generated from the Rust protocol crate.
Regenerate them from the repository root after changing a message:

```sh
cargo run -p protocol --bin gen-ts
```
