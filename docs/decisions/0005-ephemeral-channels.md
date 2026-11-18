# 0005. Ephemeral channels

> We often discussed his notions on objective reality.
> I recall that during one walk Einstein suddenly stopped, turned to me
> and asked whether I really believed that the moon exists only when I look at it.
>
> — Abraham Pais, [*Einstein and the quantum theory*](https://eclass.aegean.gr/modules/document/file.php/511165/projects/einstein_quantum.pais.pdf), Reviews of Modern Physics, 1979

- **Status:** Proposed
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
- **Messages are bounded** in size ([0002](0002-bounded-uncompressed-websocket-traffic.md))
  and rate ([0003](0003-throttled-message-rate.md)), snapshots included.

## Decision

1. **Joining a channel creates it, and it exists while someone listens.**
   The first `join` to a named channel brings the channel into being,
   and once its last listener leaves, nothing of it remains.
   There's no separate step to create or delete an ephemeral channel.
   A channel name is UTF-8, isn't empty, and is unique within its app.
   The name appears only in `join` and its reply:
   `joined` gives the channel's id in `as`, derived from the app and the name,
   and every other message about the channel carries that id.
   A connection only ever reaches the channels of the app its token was issued for.

2. **Each connection owns one slot per channel.**
   A slot holds a JSON object.
   Its serialized size has a ceiling, so a single state always fits in one message
   ([0002](0002-bounded-uncompressed-websocket-traffic.md)).
   Only the connection that owns a slot can change it.
   The platform doesn't read or validate what's inside.

3. **A channel has a capacity.**
   Three ceilings bound it:
   - A *listener cap*, counts every listener including silent ones.
     Every listener receives every change, so it bounds the channel's fan-out.
   - A *state cap* on the size of all its slots together.
     Every new listener receives all of them, so it bounds the total snapshot size.
   - A *leeway* above the *state cap* for slots that grow.
     A slot that already exists can still grow a little once the channel is full,
     instead of being refused outright; growing much more is refused.

   How each request is checked:
   - A `join` is refused with `limit_exceeded` when the channel has reached the listener cap.
   - A write that creates a slot is refused with `limit_exceeded`
     when the channel has reached the state cap.
   - A write that grows a slot is refused with `limit_exceeded`
     when the channel has reached the state cap plus the leeway.
   - A write that keeps a slot's size or shrinks it is never refused for capacity.

   Both totals are estimates, so a channel may briefly go past them.
   All ceilings are set in the node's configuration.

4. **Each connection has an id.**
   The node assigns the connection a random id after authentication.
   Every slot is identified by its owner's user id and connection id,
   so one user with two connections has two slots.

5. **Messages from the client:**

   | Message | Fields               | Effect                                          |
   |---------|----------------------|-------------------------------------------------|
   | `join`  | `channel` (its name) | start listening                                 |
   | `set`   | `channel`, `payload` | replace the connection's slot                   |
   | `patch` | `channel`, `payload` | merge into the connection's slot (RFC 7396)     |
   | `leave` | `channel`            | stop listening and remove the connection's slot |

   In `join`, `channel` is the channel's name;
   in every later message, it's the id the server gave as `as` in `joined`.
   The `payload` of a `set` or `patch` must be a JSON object.
   A slot appears only once its owner writes to it:
   joining alone shows nothing to the other members.

6. **Messages from the server:**

   | Message    | Fields                       | Meaning                                           |
   |------------|------------------------------|---------------------------------------------------|
   | `arrived`  | `channel`, `from`, `payload` | a slot appeared; its full value                   |
   | `replaced` | `channel`, `from`, `payload` | a slot's whole value changed; its full value      |
   | `patched`  | `channel`, `from`, `payload` | a slot changed; merge the change (RFC 7396)       |
   | `departed` | `channel`, `from`            | a slot's owner left the channel; the slot is gone |
   | `joined`   | `channel`, `as`              | your `join` is done; the snapshot is complete     |
   | `left`     | `channel`                    | your `leave` is done                              |
   | `error`    | `channel`, `code`, `message` | a request on that channel was refused             |

   - In `joined`, `channel` is the name from the `join` and `as` is the channel's id.
     In every other message `channel` is the id,
     except an `error` refusing a `join`, which carries the name, since no id was given.
   - `from` is `{ userId, connId }`.
   - On `join`, the server sends one `arrived` for every slot in the channel, then `joined`.
     The client doesn't know the id until `joined`,
     so it keeps messages for an id it doesn't know yet until the `joined` that gives it.
   - After `joined`, the server sends `arrived`, `replaced`, `patched` or `departed`
     whenever another connection's slot in the channel appears, changes or goes away.
   - On `leave`, the server removes the connection's slot,
     stops accepting or sending anything for the channel on that connection,
     and then sends `left`.

7. **Senders don't receive their own changes.**
   A connection already knows its own slot.

8. **Delivery is best-effort, but members converge.**
   A member may miss a `patched`,
   but it's then sent the slot's full value as a `replaced`,
   so every member ends up with the slot's current value.

9. **Order is kept within a slot, not across slots.**
   Each slot has one writer, so its changes arrive in the order they were made.
   Slots of different connections have no order between them.
   If A changes its slot to `a1` then `a2`, and B changes its slot to `b1` then `b2`:

   | Another member receives               | Possible |
   |---------------------------------------|----------|
   | `a1` `a2` `b1` `b2`                   | yes      |
   | `a1` `b1` `a2` `b2`                   | yes      |
   | `b1` `a1` `b2` `a2`                   | yes      |
   | `a2` before `a1`, or `b2` before `b1` | never    |

   So an app can't tell whether A or B changed first.

10. **Edge cases.**
    - A `patch` to an empty slot acts as a `set`.
    - A `join` to a channel the connection is already in is answered with `joined`,
      without sending the snapshot again.
    - A `leave` from a channel the connection isn't in is answered with `left`.
    - So every `join` and `leave` gets exactly one reply,
      and a client can match replies to its requests by their order.
    - A `set` or `patch` to a channel the connection isn't in is refused with `error`.

11. **Refusals.**
    A request is refused with an `error`, and the slot keeps its previous value:

    | Code                   | When                                                                           |
    |------------------------|--------------------------------------------------------------------------------|
    | `invalid_channel_name` | the channel name in a `join` is empty                                          |
    | `limit_exceeded`       | a ceiling would be passed: the state's own, or the channel's capacity (rule 3) |
    | `invalid_payload`      | the `payload` of a `set` or `patch` isn't a JSON object                        |
    | `not_a_member`         | a `set` or `patch` names a channel the connection isn't in                     |

    Nothing confirms a successful `set` or `patch`.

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
  Rejected: it and the first `set` would be two ways of setting the same state.

- **Slots owned by a user rather than a connection.**
  Rejected: such a slot has writers on several nodes,
  and it can only be removed once that user's last connection leaves,
  which takes counting connections across the whole cluster.

- **A CRDT for each connection's state.**
  Rejected: a slot has a single writer, so its updates never conflict.
  A CRDT would add metadata and a client library to solve a conflict that can't happen.

- **`set` only.**
  Rejected: every change to one field would resend the whole slot to every member.

- **`patch` only.**
  Rejected: an app that changes its slot's shape, e.g. after a deploy,
  would have to send `null` for every field of the old shape, including ones it doesn't know about.

- **Clients send the full state and the server computes the difference.**
  Rejected: the server would pay for a diff on every update,
  when the client already knows what it changed.

- **A capacity counted in members.**
  Rejected: channels whose members hold small states would be refused long before their state is large,
  so the cap counts state, and listeners are capped separately.

- **An equal share of the channel's capacity for every member.**
  Each newcomer would reserve the average state size, and no slot could grow past its share.
  Rejected: the share shrinks with every listener that joins,
  so writes would be refused in a channel that is almost empty,
  and a slot that grew earlier can't be shrunk to make room.

- **A request id echoed in replies, and acknowledgements of success.**
  Rejected: every refusal already names its channel,
  and a client joins a channel only once at a time.

## Consequences

- **Clients validate what they receive.**
  Slots are opaque to the platform,
  so a client may receive a state of any shape,
  e.g. one written by a newer release of the same app,
  and must validate every state before using it.

- **A state dies with its connection.**
  Nothing about it is persistent:
  a reconnect is a new connection, with a new id and no state.
  The client sets its state again,
  and the others see the old one depart and a new one arrive.
  The user id stays the same, so apps can still tell it's the same user.

- **Snapshots are split and paced.**
  A channel's snapshot can be as large as the state cap plus the leeway,
  so it's sent as one `arrived` per state, each within the message limit,
  and each only once the previous one has gone out.
  A slow reader then takes longer to catch up instead of being cut off
  for a backlog it didn't cause ([0002](0002-bounded-uncompressed-websocket-traffic.md)).

- **A connection can join and still be refused room for its state.**
  Listeners and state are capped separately,
  so a connection that joined can still get `limit_exceeded` when it writes,
  not only when it joins.

- **Small states allow many writers.**
  The capacity counts bytes, not writers,
  so a channel of small states can hold thousands of them,
  and every listener receives every writer's changes.
  A listener that can't keep up is closed like any other slow reader
  ([0002](0002-bounded-uncompressed-websocket-traffic.md), rule 4).

- **Intermediate states can be skipped.**
  Every change replaces or merges into a state,
  so a client may send only its latest state and lose nothing.

