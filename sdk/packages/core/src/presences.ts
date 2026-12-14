import { Events } from "./events";
import { type JsonObject, mergePatch } from "./merge-patch";
import type { ServerMessage } from "./protocol";

/** One connection's presence in a channel. */
export type Presence = {
  readonly userId: string;
  readonly connId: string;
  readonly payload: JsonObject;
};

export type Presences = {
  readonly others: Others;
  readonly own: Own;
};

type PresenceArrived = Extract<ServerMessage, { type: "presence_arrived" }>;
type PresencePatched = Extract<ServerMessage, { type: "presence_patched" }>;
type PresenceDeparted = Extract<ServerMessage, { type: "presence_departed" }>;
type PresenceRefused = Extract<ServerMessage, { type: "presence_refused" }>;

export type PresenceEvents = {
  arrived: { presence: Presence; message: PresenceArrived };
  updated: { presence: Presence; message: PresenceArrived | PresencePatched };
  departed: { presence: Presence; message: PresenceDeparted | null };
};

/** The presences of every other connection in a channel. */
export type Others = {
  /** Every presence, by connection id: one user on two tabs has two. */
  readonly byConnection: ReadonlyMap<string, Presence>;
  /**
   * Calls `listener` after every `event`, once `byConnection` is up to date; returns the function that stops it.
   * A listener that throws doesn't stop the others:
   * its error is reported as any uncaught one, to `window`'s `error` event, or as Node's `uncaughtException`.
   */
  on<E extends keyof PresenceEvents>(
    event: E,
    listener: (event: PresenceEvents[E]) => void,
  ): () => void;
};

export class OtherPresences implements Others {
  readonly byConnection = new Map<string, Presence>();
  readonly #events = new Events<PresenceEvents>();

  on<E extends keyof PresenceEvents>(
    event: E,
    listener: (event: PresenceEvents[E]) => void,
  ): () => void {
    return this.#events.on(event, listener);
  }

  /** Sets the presence `message` carries, for the connection the message claims in `from`. */
  arrived(message: PresenceArrived): void {
    const presence: Presence = { ...message.from, payload: message.payload };
    const held = this.byConnection.has(presence.connId);

    this.byConnection.set(presence.connId, presence);

    if (held) {
      this.#events.emit("updated", { presence, message });
    } else {
      this.#events.emit("arrived", { presence, message });
    }
  }

  /**
   * Merges the patch `message` carries into its presence.
   * Skip if presence doesn't exist yet.
   */
  patched(message: PresencePatched): void {
    const held = this.byConnection.get(message.from.connId);

    if (held === undefined) {
      return;
    }

    const presence: Presence = { ...held, payload: mergePatch(held.payload, message.payload) };

    this.byConnection.set(presence.connId, presence);
    this.#events.emit("updated", { presence, message });
  }

  /** Removes the presence `message` names; one not held changes nothing. */
  departed(message: PresenceDeparted): void {
    const presence = this.byConnection.get(message.from.connId);

    if (presence === undefined) {
      return;
    }

    this.byConnection.delete(presence.connId);
    this.#events.emit("departed", { presence, message });
  }

  /** Removes every presence, the connection being out of the channel: each departs, without a message. */
  clear(): void {
    const presences = [...this.byConnection.values()];

    this.byConnection.clear();

    for (const presence of presences) {
      this.#events.emit("departed", { presence, message: null });
    }
  }
}

export type OwnPresenceEvents = {
  /**
   * The service refused a write, and the presence is what the service holds:
   * `value` is the presence now, and `message` the refusal as it came, with its `code`.
   */
  refused: { value: JsonObject | null; message: PresenceRefused };
};

export type Own = {
  readonly value: JsonObject | null;
  set(payload: JsonObject): void;
  patch(payload: JsonObject): void;
  /** Calls `listener` after every `event`, once `value` is up to date; returns the function that stops it. */
  on<E extends keyof OwnPresenceEvents>(
    event: E,
    listener: (event: OwnPresenceEvents[E]) => void,
  ): () => void;
};

/** A write to the connection's own presence, as the channel sends it once it names the channel. */
export type PresenceWrite = {
  readonly type: "presence_set" | "presence_patch";
  readonly payload: JsonObject;
  readonly epoch: number;
};

export class OwnPresence implements Own {
  readonly #events = new Events<OwnPresenceEvents>();
  #value: JsonObject | null = null;
  #epoch = 0;
  #send: ((write: PresenceWrite) => void) | null = null;

  get value(): JsonObject | null {
    return this.#value;
  }

  on<E extends keyof OwnPresenceEvents>(
    event: E,
    listener: (event: OwnPresenceEvents[E]) => void,
  ): () => void {
    return this.#events.on(event, listener);
  }

  set(payload: JsonObject): void {
    this.#value = payload;
    this.#send?.({ type: "presence_set", payload, epoch: this.#epoch });
  }

  patch(payload: JsonObject): void {
    this.#value = mergePatch(this.#value, payload);
    this.#send?.({ type: "presence_patch", payload, epoch: this.#epoch });
  }

  /**
   * Starts sending, once the channel is joined.
   */
  resume(send: (write: PresenceWrite) => void): void {
    if (this.#send !== null) {
      return;
    }

    this.#send = send;
    this.#epoch = 0;

    if (this.#value !== null) {
      send({ type: "presence_set", payload: this.#value, epoch: 0 });
    }
  }

  pause(): void {
    this.#send = null;
  }

  /**
   * Adopts the epoch and the value of a `presence_refused`.
   */
  refused(message: PresenceRefused): void {
    this.#epoch = message.epoch;
    this.#value = message.presence;
    this.#events.emit("refused", { value: this.#value, message });
  }
}
