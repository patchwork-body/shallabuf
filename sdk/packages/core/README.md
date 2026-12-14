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
  getToken: async () => (await fetch("/api/token", { method: "POST" })).text(),
});

client.connect();

const canvas = client.channels.join<{ x: number; y: number }>("canvas:42");

canvas.setPresence({ x: 10, y: 20 });
canvas.patchPresence({ x: 11 });

canvas.onChange(() => {
  // own: this connection's presence
  // others: every other connection's, by connection id
  console.log(canvas.own, canvas.others);
});

canvas.leave();
client.disconnect();
```

## What the client does on its own

| Situation                                    | Behaviour                                                              |
| -------------------------------------------- | ---------------------------------------------------------------------- |
| The socket opens                             | Sends the token first, and waits for the service to accept it.         |
| The connection is authenticated              | Joins every channel the app asked for.                                 |
| The connection is lost, or its token expired | Reconnects with a new token, after a random and growing wait.          |
| A new connection is authenticated            | Joins the channels again, and sends each one's own presence again.     |
| The token nears its expiry                   | Calls `getToken` and renews the session on the same connection.        |
| The app writes presences in quick succession | Sends one every 50 ms at most, with the result of all written since.   |
| The service refuses a presence               | Reports it as the channel's `error`, and puts `own` back as it was.    |
| The service closes for the client's fault    | Stops, with the close code in `client.error`: a retry would end alike. |

A presence written before its channel is joined is sent once it is,
so `join` and `setPresence` can follow each other directly.

## State

`client.status` is one of:

- `idle`: no connection, and none under way: before the first `connect`, and after a `disconnect`.
- `connecting`: about to open a socket, waiting for a token or for the next attempt's turn.
- `authenticating`: a socket exists, and the service has not accepted the token yet.
- `connected`: authenticated.
- `disconnecting`: `disconnect` was called, and the socket has not closed yet.
- `closed`: the client stopped trying, for the reason in `client.error`.

`client.attempt` is 0 for the first try and grows by one on each retry.
It is 0 again once a connection has stayed up for 10 seconds.

`client.error` is `{ code, reason }` in two cases, and `null` otherwise:

- while `closed`: the code the service closed the connection with, e.g. `4003` for an invalid token,
  or 0 when the runtime refused to open a socket at all.
- while `connected`: the refusal of the token's last renewal, until one is accepted.
  The connection carries on until the token it had expires.

`disconnect` asks the service to close the connection:
the status is `disconnecting` until it has closed, and `idle` after.
Before there is a socket, the status is `idle` at once.
The channels are no longer joined from the moment it is called.
`connect` starts a connection from `idle` and from `closed`.

## Waiting

`connect` and `disconnect` each return a promise, for an app that waits for the outcome.
Neither has to be awaited: `client.status` and `onStateChange` report the same outcome.

```ts
try {
  await client.connect();
  // connected
} catch (error) {
  // the client stopped trying: client.error says why, unless disconnect was called
}

await client.disconnect();
// idle
await client.connect();
```

| Promise of   | Resolves                                           | Rejects                                                                        |
| ------------ | -------------------------------------------------- | ------------------------------------------------------------------------------ |
| `connect`    | once `connected`, however many attempts that takes | when the status becomes `closed`, or `disconnect` is called before it resolves |
| `disconnect` | once `idle`                                        | never                                                                          |

A `connect` called while the status is `disconnecting` is rejected at once.
That status lasts 5 seconds at most:
on a dead network the close is never answered, and the client stops waiting for it.
The promise of `connect` stays pending while the client keeps trying:
an app with a deadline races it against a timer of its own.
A reconnection the client starts on its own is no call of the app's, and shows in `client.status` only.

## How a connection ends

A connection ends in one way, whoever closed it:
a `disconnecting` client becomes `idle`, and after any other close the client reconnects,
unless the close code says a new connection would end the same way.

## Listeners

`client.onStateChange` and `channel.onChange` call a listener after every change,
and return the function that stops it.
A channel's `others` is replaced by a new map on every change, never changed in place.
Changes to `others` that arrive together reach a listener as one:
the snapshot after a join is one call, however many presences it brings.

## What happened, and what is

A channel tells the app about the service's messages in two ways.

`onChange` and the channel's fields say what is true now: `joined`, `own`, `others`, `error`.
Rendering reads these.

The other listeners say what happened, one call for each message from the service:

```ts
canvas.onJoined(() => {});
canvas.onPresenceArrived((presence) => {}); // { connId, userId, payload }
canvas.onPresencePatched((presence, patch) => {}); // the presence after the patch, and the patch
canvas.onPresenceDeparted((presence) => {}); // the last presence of a connection that is gone
canvas.onError((error) => {}); // { code, message }
```

Each returns the function that stops it.
The fields are already up to date when a listener runs.

A reconnection joins the channel again, and the service sends every presence still in it again:
`onPresenceArrived` hears them a second time, and nothing is heard of the ones that left meanwhile.

## Pacing

The service reads 20 messages a second from a connection after a burst of 100,
and leaves a faster sender's messages unread until their turn.
The client sends one presence message every 50 ms at most, over all channels,
so `setPresence` and `patchPresence` can be called on every pointer event.
The presences written in between go out as one message, and `own` shows each at once.

## Tokens

`getToken` returns the access token as a string.
The client reads the token's `exp` claim to time its renewal, at 80% of the lifetime left,
and checks nothing else about it.

## Development

```sh
pnpm install
pnpm test
pnpm test:unit   # the module tests alone, without Docker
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
