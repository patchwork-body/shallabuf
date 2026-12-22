# 0005. Ephemeral channels

> We often discussed his notions on objective reality.
> I recall that during one walk Einstein suddenly stopped, turned to me
> and asked whether I really believed that the moon exists only when I look at it.
>
> — Abraham Pais, [*Einstein and the quantum theory*](https://eclass.aegean.gr/modules/document/file.php/511165/projects/einstein_quantum.pais.pdf), Reviews of Modern Physics, 1979

- **Proposed:** 2026-11-15

## Context

Each WebSocket connection has its own state, scoped by a channel:
only the connection that owns a state has a write access,
and the other connections in the same channel have read-only access.
A connection can join a channel at any time
and must catch up on every state already in it.

The forces:

- **Changes could be frequent.**
  e.g. A user's cursor that moves many times a second, so every change must be cheap.
- **Connections may vanish without closing** (a closed laptop, a dropped network).
- **One user can have several connections at once,**
  e.g. several tabs or devices.
- **Clients can't be trusted:**
  none may write another's state or reach another app's channels.
- **Messages are bounded** in size ([0002](0002-bounded-uncompressed-websocket-traffic.md)), snapshots included,
  and the messages a client sends are bounded in rate ([0003](0003-throttled-message-rate.md)).

## Decision

1. **Joining a channel creates it, and it exists while someone listens.**
   The first `join` to a named channel brings the channel into being,
   and once its last listener leaves, nothing of it remains.
   There's no separate step to create or delete an ephemeral channel.
   A channel name is UTF-8, isn't empty, is at most 256 bytes long, and is unique within its app.
   Names are compared byte for byte: case, whitespace and Unicode normalization all count.
   The original channel name (defined by client) appears only in `join` and its reply:
   `joined` gives the channel's id in `as`, derived from its name,
   and every other message about the channel carries that id.

2. **Each connection has one presence per channel.**
   A presence is the connection's own state in the channel, a JSON object.
   Its serialized size has a ceiling,
   and a single presence always fits in one message ([0002](0002-bounded-uncompressed-websocket-traffic.md)),
   the node refuses to start otherwise.
   Only the connection that owns a presence can change it, (one writer many readers).
   The realtime service doesn't read or validate what's inside.

3. **A channel has a capacity.**
   Three ceilings bound it:
   - A *listener cap*, counts every listener including silent ones.
     Every listener receives every change, so it bounds the channel's fan-out.
   - A *state cap* on the size of all its presences together.
     Every new listener receives all of them, so it bounds the total snapshot size.
   - A *leeway* above the *state cap*, as headroom for presences that already exist.
     Once the channel is full, they can still grow until the channel reaches the state cap plus the leeway.

   How each request is checked:
   - A `join` is refused with `join_refused`, code `limit_exceeded`,
     when the channel has reached the listener cap.
   - A write that creates a presence is refused with `presence_refused`, code `limit_exceeded`,
     when the channel has reached the state cap.
   - A write that grows a presence is refused with `presence_refused`, code `limit_exceeded`,
     when the channel has reached the state cap plus the leeway.
   - A write that keeps a presence's size or shrinks it is never refused for capacity.

   A channel may briefly go past its caps.
   All ceilings are set in the node's configuration.

4. **Each connection has an id.**
   The node assigns the connection a random id after authentication.
   Every presence is identified by its owner's user id and connection id,
   so one user with two connections has two presences.

5. **Messages from the client:**

   | Message          | Fields                        | Effect                                              |
   |------------------|-------------------------------|-----------------------------------------------------|
   | `join`           | `channel` (its name)          | start listening                                     |
   | `presence_set`   | `channel`, `payload`, `epoch` | replace the connection's presence                   |
   | `presence_patch` | `channel`, `payload`, `epoch` | merge into the connection's presence (RFC 7396)     |
   | `leave`          | `channel`                     | stop listening and remove the connection's presence |

   In `join`, `channel` is the channel's name;
   in every later message, it's the id the server gave as `as` in `joined`.
   The `payload` of a `presence_set` or `presence_patch` must be a JSON object.
   A presence appears only once its owner writes it:
   joining alone shows nothing to the other members.

   Every message that modifies a presence carries the epoch,
   which starts at 0 when the connection joins the channel
   and lasts as long as the connection stays in it:
   a `join` to a channel the connection is already in keeps it (rule 10).
   Only the node moves the epoch on, by one with every refused write,
   and the client adopts it from the refusal,
   so the client's epoch is never ahead of the node's.
   The node silently ignores a write from an earlier epoch:
   the client sent it before hearing of the refusal,
   which is already on its way and either arrives or ends the connection
   ([0002](0002-bounded-uncompressed-websocket-traffic.md), rule 4).
   A write from a later epoch breaks the protocol (rule 11).
   The client adopts the epoch and the value the refusal carries (rule 11),
   and drops the writes it sent in between, as the node does.

   ```text
   client                                                        node
   epoch  presence                                               epoch  presence
   0      {x: 1}                                                 0      {x: 1}

   0      {x: 2}         patch {x: 2},   epoch 0  ───────────▶   0      {x: 2}         applied
   0      {x: 2, pad}    patch {pad},    epoch 0  ───────────▶   1      {x: 2}         refused: too large
   0      {x: 3, pad}    patch {x: 3},   epoch 0  ───────────▶   1      {x: 2}         ignored: epoch 0 isn't 1
   1      {x: 2}         ◀───────────  presence_refused, epoch 1, presence {x: 2}
                         the client adopts both, and with them drops {x: 3}, as the node did
   1      {x: 4}         patch {x: 4},   epoch 1  ───────────▶   1      {x: 4}         applied

   both hold {x: 4}
   ```

6. **Messages from the server:**

   | Message             | Fields                                            | Meaning                                                        |
   |---------------------|---------------------------------------------------|----------------------------------------------------------------|
   | `presence_arrived`  | `channel`, `from`, `payload`                      | a presence appeared or its whole value changed; its full value |
   | `presence_patched`  | `channel`, `from`, `payload`                      | a presence changed; merge the change (RFC 7396)                |
   | `presence_departed` | `channel`, `from`                                 | a presence's owner left the channel; the presence is gone      |
   | `joined`            | `channel`, `as`                                   | your `join` is done; the channel's presences follow            |
   | `left`              | `channel`                                         | your `leave` is done                                           |
   | `join_refused`      | `channel`, `code`, `message`                      | your `join` was refused                                        |
   | `presence_refused`  | `channel`, `code`, `message`, `epoch`, `presence` | your write was refused; adopt `epoch` and `presence`           |
   | `not_a_member`      | `channel`                                         | your write names a channel the connection isn't in             |

   - In `joined` and `join_refused`, `channel` is the name from the `join`,
     and `as` in `joined` is the channel's id.
     In every other message with a `channel`, it's the id.
   - `from` is `{ userId, connId }`.
   - A `presence_arrived` replaces whatever the client holds for `from`,
     so the same one received twice changes nothing.
   - A server message can be larger than the client message it answers or forwards,
     e.g. `join_refused` sends back the name from the `join`,
     and `presence_patched` adds `from` to the patch.
   - On `join`, the server sends `joined`,
     then one `presence_arrived` for every presence already in the channel.
     Nothing about a channel comes before its `joined`.
   - After that, the server sends
     `presence_arrived`, `presence_patched` or `presence_departed`
     whenever another connection's presence in the channel appears, changes or goes away.
     A presence that was there before the `join` arrives the same way as one that appears later.
     A lone message is sent as a JSON object.
   - On `leave`, the server removes the connection's presence,
     stops accepting or sending anything for the channel on that connection,
     and then sends `left`.

7. **Senders don't receive their own changes.**
   A connection already knows its own presence.

8. **Delivery is best-effort, but members converge.**
   A member may miss a `presence_patched`,
   but it's then sent the presence's full value as a `presence_arrived`,
   so every member ends up with the presence's current value.

9. **Order is kept within a presence, not across presences.**
   Each presence has one writer, so its changes arrive in the order they were made.
   Presences of different connections have no order between them.
   If A changes its presence to `a1` then `a2`, and B changes its presence to `b1` then `b2`:

   | Another member receives               | Possible |
   |---------------------------------------|----------|
   | `a1` `a2` `b1` `b2`                   | yes      |
   | `a1` `b1` `a2` `b2`                   | yes      |
   | `b1` `a1` `b2` `a2`                   | yes      |
   | `a2` before `a1`, or `b2` before `b1` | never    |

   So an app can't tell whether A or B changed first.

10. **Edge cases.**
    - A `presence_patch` from a connection with no presence in the channel yet acts as a `presence_set`.
    - A `join` to a channel the connection is already in is answered with `joined`,
      without sending the snapshot again or resetting the epoch.
    - A `leave` from a channel the connection isn't in is answered with `left`.
    - Every `join` gets exactly one reply, `joined` or `join_refused`,
      every `leave` gets `left`,
      and a client can match replies to its requests by their order.
    - A `presence_set` or `presence_patch` to a channel the connection isn't in is answered with `not_a_member`.

11. **Refusals.**
    A refused request gets a reply of its own, and the connection carries on.
    The presence keeps its previous value.

    | Reply              | Refuses                                       | Code                    | When                                                                               |
    |--------------------|-----------------------------------------------|-------------------------|------------------------------------------------------------------------------------|
    | `join_refused`     | a `join`                                      | `invalid_channel_name`  | the name is empty (rule 1)                                                         |
    | `join_refused`     | a `join`                                      | `channel_name_too_long` | the name is over 256 bytes (rule 1)                                                |
    | `join_refused`     | a `join`                                      | `limit_exceeded`        | the channel has reached the listener cap (rule 3)                                  |
    | `presence_refused` | a member's `presence_set` or `presence_patch` | `limit_exceeded`        | a ceiling would be passed: the presence's own, or the channel's state cap (rule 3) |
    | `not_a_member`     | a `presence_set` or `presence_patch`          |                         | the connection isn't in the channel                                                |

    Nothing confirms a successful `presence_set` or `presence_patch`.

    A message the protocol doesn't define closes the connection with code `1003`,
    and so does a `payload` that isn't a JSON object,
    a `channel` after `join` that isn't 22 characters of base64url, the shape of every id,
    or a write from an epoch later than the node's (rule 5).
    Every one of them is a bug a client catches before sending.

## Alternatives considered

- **Creating channels explicitly through an API call before use.**
  Rejected: every canvas a user creates would need a call to Shallabuf first,
  racing the first `join`, and someone would have to remember to delete it.
  An ephemeral channel has nothing to store between sessions, so there is nothing to create.

- **Declaring channel kinds and their schemas up front.**
  Rejected: every ephemeral channel behaves the same way, so there is nothing to declare.

- **Stateless channels (plain publish and subscribe).**
  Rejected: a latecomer learns nothing about the members already there,
  so existing cursors stay invisible until they move.

- **Announcing every connection that joins, whether or not it writes.**
  Rejected: making the announcement mandatory would leave apps no way to listen without being seen.

- **A payload on `join`.**
  Rejected: it and the first `presence_set` would be two ways of setting the same presence.

- **A presence per user rather than per connection.**
  Rejected: such a presence has writers on several nodes,
  and it can only be removed once that user's last connection leaves,
  which takes counting connections across the whole cluster.

- **A CRDT for each connection's presence.**
  Rejected: a presence has a single writer, so its updates never conflict.
  A CRDT would add metadata and a client library to solve a conflict that can't happen.

- **`presence_set` only.**
  Rejected: every change to one field would resend the whole presence to every member.

- **`presence_patch` only.**
  Rejected: an app that changes its presence's shape, e.g. after a deploy,
  would have to send `null` for every field of the old shape, including ones it doesn't know about.

- **Separate messages for a presence that appears and one whose whole value changes.**
  Rejected: a client handles both by replacing what it holds for `from`,
  and it already knows whether it held the presence.
  Telling them apart would make every node track which presences each of its clients has seen.

- **Clients send the full presence and the server computes the difference.**
  Rejected: the server would pay for a diff on every update,
  when the client already knows what it changed.

- **A capacity counted in members.**
  Rejected: channels whose members hold small presences would be refused long before their state is large,
  so the cap counts state, and listeners are capped separately.

- **An equal share of the channel's capacity for every member.**
  Each newcomer would reserve the average presence size, and no presence could grow past its share.
  Rejected: the share shrinks with every listener that joins,
  so writes would be refused in a channel that is almost empty,
  and a presence that grew earlier can't be shrunk to make room.

- **One `error` message for every refusal.**
  Rejected: its fields would depend on which request it refuses,
  so most of its fields would be optional,
  and a client would tell refusals apart by which fields are there.
  A reply per request makes every field required, and lets a typed client narrow on `type`.

- **Unprefixed message names, such as `set` and `patch`.**
  Rejected: a message's name should say what it changes,
  and any other kind of state in a channel would need the same verbs.

- **A request id echoed in replies, and acknowledgements of success.**
  Rejected: every refusal already names its channel,
  a `join` gets exactly one reply in order,
  and a refused write puts the client back in step through its epoch (rule 5).
  Acknowledging every write would double the messages of every writer, and of the node fanning them out.

- **`presence_refused` carrying the node's value, without an epoch.**
  Rejected: the writes the client sent after the refused one may already be applied when the refusal arrives,
  so the value it adopts would miss them, and the two would stay apart.

- **Answering every write from an earlier epoch with another refusal.**
  Rejected: the first refusal is already on its way,
  and either arrives or ends the connection,
  so every repeat would only add a message, carrying a full presence,
  for each write the client sent in about one round trip.

- **Closing the connection on an empty or too long channel name.**
  Both are bugs a client catches before sending, like a malformed id.
  Rejected: the connection's other channels would go down with it,
  while a refusal costs one reply that always fits (rule 6).

- **One message limit for both directions.**
  Rejected: a reply carries what its request did and more,
  e.g. `join_refused` sends back a name as long as the `join` could hold,
  so either some requests would have no reply that fits,
  or every field a client fills would need a tighter limit of its own.

- **Numbering every write, and naming the refused one in its refusal.**
  The client would apply its later writes again on top of the value the refusal carries.
  Rejected: the client would keep a log of the writes it sent,
  and with nothing confirming the accepted ones, it could never drop an entry.

## Consequences

- **Clients validate what they receive.**
  Presences are opaque to the realtime service,
  so a client may receive a presence of any shape,
  e.g. one written by a newer release of the same app,
  and must validate every presence before using it.

- **A presence dies with its connection.**
  Nothing about it is persistent:
  a reconnect is a new connection, with a new id and no presence.
  The client sets its presence again,
  and the others see the old one depart and a new one arrive.
  The user id stays the same, so apps can still tell it's the same user.

- **Snapshots are split into several messages.**
  A channel's snapshot can be about as large as the state cap plus the leeway, and briefly larger,
  so it goes out as one `presence_arrived` per presence, each within the size a client accepts (rule 6).
  A reader too slow to take them all within the send timeout is disconnected
  like any other slow reader ([0002](0002-bounded-uncompressed-websocket-traffic.md), rule 4).

- **A connection can join and still be refused room for its presence.**
  Listeners and state are capped separately,
  so a connection that joined can still get `limit_exceeded` when it writes,
  not only when it joins.

- **Small presences allow many writers.**
  The capacity counts bytes, not writers,
  so a channel of small presences can hold thousands of them,
  and every listener receives every writer's changes.
  A listener that can't keep up is closed like any other slow reader
  ([0002](0002-bounded-uncompressed-websocket-traffic.md), rule 4).

- **Writes sent right after a refused one are lost.**
  The node ignores every write the client sent before it heard of the refusal, about one round trip of them.
  They were written on top of a value the node never accepted,
  so applying them could leave the client and the node holding different presences.

- **Intermediate presences can be skipped.**
  Every change replaces or merges into a presence,
  so a client may send only its latest presence and lose nothing.
