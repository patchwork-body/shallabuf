# 0005. Ephemeral channels

> We often discussed his notions on objective reality.
> I recall that during one walk Einstein suddenly stopped, turned to me
> and asked whether I really believed that the moon exists only when I look at it.
>
> — Abraham Pais, [*Einstein and the quantum theory*](https://eclass.aegean.gr/modules/document/file.php/511165/projects/einstein_quantum.pais.pdf), Reviews of Modern Physics, 1979

- **Proposed:** 2026-11-15

## Context

Each WebSocket connection can share its own state in a channel.
Only its owner can write that state.
Other connections in the same channel can only read it.
A connection can join a channel at any time
and must catch up on every state already in it.

The forces:

- **Changes can be frequent.**
  Each connection can update its state many times a second,
  so each update must be cheap to process and deliver.
- **Connections may vanish without closing** (a closed laptop, a dropped network).
- **One user can have several connections at once,**
  e.g. several tabs or devices.
- **Clients can't be trusted:**
  none may write another's state or reach another app's channels.
- **Memberships cost memory.**
  Even a silent listener keeps a subscription alive.
  A rate limit slows down joins but leaves a connection free to accumulate channels indefinitely.
- **Messages are bounded** in size ([0002](0002-bounded-uncompressed-websocket-traffic.md)),
  including each message in a snapshot,
  and the messages a client sends are bounded in rate ([0003](0003-throttled-message-rate.md)).

## Decision

1. **Joining a channel creates it, and it exists while someone listens.**
   The first successful `join` brings the channel into being.
   Once its last listener leaves, the channel has no state to carry over to the next join.
   There's no separate step to create or delete an ephemeral channel.
   A channel name is UTF-8, isn't empty, is at most 256 bytes long, and is unique within its app.
   Names are compared byte for byte, including case, whitespace and Unicode normalization.
   Only `join` and its reply carry the name.
   The node derives the channel's id from its name.
   The `as` field of `joined` delivers that id to the client.
   Once `joined` sent, every other message about the channel carries that id.

2. **Each connection has at most one presence per channel.**
   A presence is the connection's own state in the channel, a JSON object.
   Only its owner can change it.
   The node checks that the payload is an object and applies merge patches.
   The app decides which fields and values are valid.
   Every write must fit the per-presence limit, measured in UTF-8 bytes of the serialized result.
   For a patch, the result is the whole presence after the merge.

3. **Both membership and state are bounded.**
   A connection can listen to at most a configured number of channels at once.
   Each channel also has a listener cap across all nodes, including silent listeners.
   A new membership must fit both limits.
   A repeat `join` takes no additional slot.

   The state cap counts the serialized bytes of all presences in the channel.
   Leeway above that cap lets existing presences grow.
   The node subtracts the old size, if any, and adds the new size before checking the total.

   | Write                         | Largest allowed channel total |
   |-------------------------------|-------------------------------|
   | Create a presence             | State cap                     |
   | Grow an existing presence     | State cap plus leeway         |
   | Keep the same size or shrink  | No check on the channel total |

   The per-presence limit always applies (rule 2).
   Concurrent decisions on different nodes can put a channel over its limits.
   Existing members keep their places and their presences.
   Further joins and writes must pass the same checks against the updated totals.
   The connection's own membership limit is strict.
   All these limits are mandatory configuration
   ([0002](0002-bounded-uncompressed-websocket-traffic.md), rule 6).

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

   Each message is a JSON object whose first field is `type`.
   In `join`, `channel` is the channel's name defined by client.
   In other messages about the channel, it's the id returned in `joined`.
   The `payload` of a `presence_set` or `presence_patch` must be a JSON object.
   Joining alone (by default) shows nothing to the other members.
   A presence appears on the first successful write.

   Both presence writes carry the presence's epoch, starting at 0 when the connection joins the channel.
   The epoch exists before the presence has a value, so a refused first write advances it too.
   A repeat `join` keeps it, and leaving ends it.
   For a write with a valid channel id, the node checks membership first (rule 10).
   It then compares the write's epoch with the presence's epoch before checking capacity.

   - An earlier epoch means the node has already sent a refusal for that epoch.
     The node silently ignores the write.
   - At the current epoch, the node applies the write or refuses it.
     Only a `presence_refused` advances the epoch, by one.
   - A later epoch breaks the protocol (rule 11).

   The client adopts the epoch and value in `presence_refused`,
   discarding any later writes it made in the old epoch.
   The refusal must reach the client or the connection must close
   ([0002](0002-bounded-uncompressed-websocket-traffic.md), rule 4).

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
   | `presence_arrived`  | `channel`, `from`, `payload`                      | replace the presence with this full value                      |
   | `presence_patched`  | `channel`, `from`, `payload`                      | merge this change into the presence (RFC 7396)                 |
   | `presence_departed` | `channel`, `from`                                 | remove the presence if held                                    |
   | `joined`            | `channel`, `as`                                   | you are listening to the channel                               |
   | `left`              | `channel`                                         | your `leave` is done                                           |
   | `join_refused`      | `channel`, `code`, `message`                      | your `join` was refused                                        |
   | `presence_refused`  | `channel`, `code`, `message`, `epoch`, `presence` | adopt `epoch` and `presence` after a refused write             |
   | `not_a_member`      | `channel`                                         | your write names a channel the connection isn't in             |

   - As in client messages, `type` comes first.
     In `joined` and `join_refused`, `channel` is the name from the `join`,
     and `as` in `joined` is the channel's id.
     In every other message with a `channel`, it's the id.
   - `from` is `{ userId, connId }`.
   - A `presence_arrived` replaces whatever the client holds for `from`,
     so the same one received twice changes nothing.
   - For a new membership, the node sends `joined` first,
     then a snapshot with one `presence_arrived` for every presence already in the channel.
     Live updates for that membership follow the snapshot in the order rule 9 permits.
   - The node tells other members about a successful `presence_set` with `presence_arrived`
     and a patch to an existing presence with `presence_patched`.
     When the owner leaves or disconnects, it sends `presence_departed` if the owner had a presence.
     Rule 8 covers missed changes.
   - On `leave`, the node ends the membership and removes its presence.
     It sends `left` after any updates already queued for that membership.
     No update from that membership may follow `left`.

   A lone message is sent as a JSON object.
   A server message can be larger than the client message it answers or forwards.
   Even a refused `join` echoes the name, however long it was,
   and `presence_patched` adds `from` to the patch.
   The outgoing WebSocket message limit is the incoming limit
   plus the largest number of bytes the protocol adds around a name, payload or presence.
   This allowance includes JSON escaping, identifiers, the epoch and bounded refusal text.
   Clients accept messages up to the outgoing limit.

   The node refuses to start unless a maximum-size presence fits in a single incoming `presence_set`
   and every possible reply and update fits the outgoing limit.
   This includes a `presence_refused` carrying the largest previous presence
   and a `join_refused` echoing the longest name that fits in an incoming `join`.

7. **Senders don't receive their own changes.**
   A connection already knows its own presence.

8. **Members converge even when they miss changes.**
   Once a presence stops changing, every other member that stays connected
   eventually holds its latest value or knows it's gone.
   This holds even if the last update was lost or the owner's node crashed
   ([0001](0001-crash-only-process-model.md), rule 4).

9. **Each presence's changes arrive in order.**
   A member never sees an older value after a newer one.
   This includes the handoff from the snapshot to live updates.
   An update already reflected in the snapshot must never undo it,
   and a delayed update must never bring back a departed presence.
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
    - If the connection has no presence yet, `presence_patch` merges into an empty object.
      For example, `{"x":null,"y":1}` creates `{"y":1}`.
      Other members receive the result in full as `presence_arrived`.
    - A `join` to a channel the connection is already in is answered with `joined`,
      without sending the snapshot again or resetting the epoch.
    - A `leave` from a channel the connection isn't in is answered with `left`.
    - While the connection stays open, every `join` gets exactly one `joined` or `join_refused`,
      and every `leave` gets one `left`.
      The replies come in request order.
    - A `presence_set` or `presence_patch` to a channel the connection isn't in is answered with `not_a_member`.

11. **Refusals.**
    A refused request gets a reply of its own, and the connection carries on.
    A refused write leaves the presence unchanged.
    Every `presence_refused` must include the `presence` field.
    It carries the JSON object the node holds,
    or an explicit `null` if the connection has no presence yet.
    The `epoch` field carries the new epoch (rule 5).

    | Reply              | Refuses                                       | Code                    | When                                                                               |
    |--------------------|-----------------------------------------------|-------------------------|------------------------------------------------------------------------------------|
    | `join_refused`     | a `join`                                      | `invalid_channel_name`  | the name is empty (rule 1)                                                         |
    | `join_refused`     | a `join`                                      | `channel_name_too_long` | the name is over 256 bytes (rule 1)                                                |
    | `join_refused`     | a new membership                              | `limit_exceeded`        | the connection or channel has no free slot (rule 3)                                |
    | `presence_refused` | a member's `presence_set` or `presence_patch` | `limit_exceeded`        | the result exceeds the individual or applicable channel limit (rules 2 and 3)      |
    | `not_a_member`     | a `presence_set` or `presence_patch`          |                         | the connection isn't in the channel                                                |

    Nothing confirms a successful `presence_set` or `presence_patch`.

    A message the protocol doesn't define closes the connection with code `1003`,
    and so does a `payload` that isn't a JSON object,
    a channel id outside the 22-character base64url format,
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

- **Relying on the listener cap alone to bound subscriptions.**
  A connection could be the only listener in thousands of channels.
  Each channel would be within its limit while the node ran out of memory.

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
  Acknowledging every write would add a reply to every successful write.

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
  The realtime service leaves the schema to the app,
  so a client may receive a presence of any shape,
  e.g. one written by a newer release of the same app,
  and must validate every presence before using it.

- **A presence dies with its connection.**
  When a connection ends, it leaves every channel, even if its node crashes.
  A reconnect gets a new connection id and starts without a presence.
  The client sets its presence again.
  Other members may see the new presence before the old connection's loss is detected.
  The user id lets apps tell that both belong to the same user.

- **Snapshots are split into several messages.**
  The state cap counts only the presences themselves.
  Each `presence_arrived` also carries the channel id and the owner's identifiers.
  Even a snapshot of empty objects can take many messages.
  Each must fit the outgoing limit (rule 6).
  A stalled send closes the connection ([0002](0002-bounded-uncompressed-websocket-traffic.md), rule 4).

- **A connection can join and still be refused room for its presence.**
  Listeners and state are capped separately,
  so a connection that joined can still get `limit_exceeded` when it writes,
  not only when it joins.

- **Small presences allow many writers.**
  A channel of small presences can reach its listener cap with room to spare under its state cap.
  Each writer's changes can reach every other listener.
  A listener that can't keep up is closed like any other slow reader
  ([0002](0002-bounded-uncompressed-websocket-traffic.md), rule 4).

- **Writes sent right after a refused one are lost.**
  The node ignores subsequent writes to that presence in the old epoch,
  typically about one round trip's worth.
  They were written on top of a value the node never accepted,
  so applying them could leave the client and the node holding different presences.

- **Intermediate presences can be skipped.**
  A client can combine several local changes into one `presence_set` with the latest full value.
  Sending only the last patch could lose changes to other fields.

## References

- Paul Hoffman and James M. Snell — [*RFC 7396: JSON Merge Patch*](https://www.rfc-editor.org/rfc/rfc7396#section-2), §2, 2014.
  The merge algorithm behind `presence_patch` and `presence_patched`:
  `null` removes a field, and a patch to a missing target starts from an empty object, as in rule 10.
- Werner Vogels — [*Eventually Consistent - Revisited*](https://www.allthingsdistributed.com/2008/12/eventually_consistent.html), All Things Distributed, 2008.
  Names the guarantees behind rules 8 and 9:
  eventual consistency, where all readers end up with the last value once updates stop,
  and monotonic reads, where a reader never sees an older value after a newer one.
- Yjs — [*Awareness*](https://docs.yjs.dev/api/about-awareness).
  A similar model built as a CRDT:
  each client owns one schemaless JSON object, versioned by an increasing clock.
- Ian Fette and Alexey Melnikov — [*RFC 6455: The WebSocket Protocol*](https://www.rfc-editor.org/rfc/rfc6455#section-7.4.1), §7.4.1, 2011.
  Defines close code `1003`: an endpoint received a type of data it cannot accept.
- Simon Josefsson — [*RFC 4648: The Base16, Base32, and Base64 Data Encodings*](https://www.rfc-editor.org/rfc/rfc4648#section-5), §5, 2006.
  The base64url alphabet that channel ids use.
