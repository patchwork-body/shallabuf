import { Events } from "./events";
import type { Outbox } from "./outbox";
import { OtherPresences, OwnPresence, type Presences } from "./presences";
import type { ClientMessage, ServerMessage } from "./protocol";
import { MAX_CHANNEL_NAME_BYTES } from "./protocol/limits";

type ChannelState = "pending" | "joining" | "joined" | "leaving" | "left";

type JoinRefusedMessage = Extract<ServerMessage, { type: "join_refused" }>;
type LeftMessage = Extract<ServerMessage, { type: "left" }>;

export type ChannelEvents = {
  /**
   * The server refused to join the channel, and the client dropped it.
   */
  refused: { message: JoinRefusedMessage };
  /**
   * The server confirmed client's `leave` the channel message.
   */
  left: { message: LeftMessage | null };
};

export type Channel = {
  readonly id: string | null;
  readonly name: string;
  readonly presences: Presences;

  leave: () => void;
  /** Calls `listener` after every `event`; returns the function that stops it. */
  on<E extends keyof ChannelEvents>(
    event: E,
    listener: (event: ChannelEvents[E]) => void,
  ): () => void;
};

export class RealtimeChannel implements Channel {
  #id: string | null = null;

  readonly name: string;
  readonly presences = { others: new OtherPresences(), own: new OwnPresence() };
  readonly #outbox: Outbox;
  readonly #events = new Events<ChannelEvents>();

  #state: ChannelState = "pending";
  #nextState: "join" | "leave" | null = null;

  constructor(name: string, outbox: Outbox) {
    this.name = name;
    this.#outbox = outbox;
  }

  get id(): string | null {
    return this.#id;
  }

  on<E extends keyof ChannelEvents>(
    event: E,
    listener: (event: ChannelEvents[E]) => void,
  ): () => void {
    return this.#events.on(event, listener);
  }

  join(): void {
    this.#nextState = null;

    if (this.#state === "leaving") {
      this.#nextState = "join";

      return;
    }

    if (this.#state === "joining" || this.#state === "joined") {
      return;
    }

    this.#state = "joining";

    this.#outbox.push({
      type: "join",
      channel: this.name,
    } satisfies ClientMessage);
  }

  leave(): void {
    this.#nextState = null;

    if (this.#state === "joining") {
      this.#nextState = "leave";

      return;
    }

    if (this.#state === "leaving" || this.#state === "left" || this.#id === null) {
      return;
    }

    this.#state = "leaving";
    // Writes after the `leave` would name a channel the connection is no longer in.
    this.presences.own.pause();

    this.#outbox.push({
      type: "leave",
      channel: this.#id,
    } satisfies ClientMessage);
  }

  joined(id: string): void {
    if (this.#state === "joining") {
      this.#id = id;
      this.#state = "joined";

      if (this.#nextState === "leave") {
        this.leave();

        return;
      }

      this.presences.own.resume(({ type, payload, epoch }) => {
        this.#outbox.push({
          type,
          channel: id,
          payload,
          epoch,
        } satisfies ClientMessage);
      });
    }
  }

  left(message: LeftMessage): void {
    if (this.#state !== "leaving") {
      return;
    }

    this.presences.others.clear();
    this.presences.own.pause();
    this.#state = "left";
    this.#id = null;

    if (this.#nextState === "join") {
      this.join();

      return;
    }

    this.#events.emit("left", { message });
  }

  notAMember(): void {
    if (this.#state !== "joined") {
      return;
    }

    this.presences.others.clear();
    this.presences.own.pause();
    this.#state = "left";
    this.join();
  }

  /** The server refused to join: no later connection joins the channel. */
  refused(message: JoinRefusedMessage): void {
    this.#events.emit("refused", { message });
  }

  reset(): void {
    this.presences.own.pause();
    this.presences.others.clear();
    this.#state = "left";
    this.#nextState = null;
    this.#id = null;
  }

  rejoin(): void {
    const wantsIn =
      this.#state === "joined" ||
      (this.#state === "joining" && this.#nextState !== "leave") ||
      (this.#state === "leaving" && this.#nextState === "join");

    this.presences.others.clear();
    this.presences.own.pause();
    this.#nextState = null;
    this.#state = "left";

    if (wantsIn) {
      this.#state = "pending";
      this.join();

      return;
    }

    this.#events.emit("left", { message: null });
  }
}

export type Channels = {
  join(name: string): Channel;
};

const encoder = new TextEncoder();

/** The channels the app wants to be in, by name, in the order they were joined. */
export class ChannelRegistry implements Channels {
  /** [channel_name_as_client_defined_it]: Channel instance */
  readonly #channels = new Map<string, RealtimeChannel>();
  /** [assigned_channel_id]: channel_name_as_client_defined_it */
  readonly #names = new Map<string, string>();

  #outbox: Outbox;

  constructor(outbox: Outbox) {
    this.#outbox = outbox;
  }

  join(name: string): Channel {
    const existing = this.#channels.get(name);

    if (existing !== undefined) {
      existing.join();

      return existing;
    }

    if (name.length === 0) {
      throw new TypeError("a channel name must not be empty");
    }

    const bytes = encoder.encode(name).length;

    if (bytes > MAX_CHANNEL_NAME_BYTES) {
      throw new TypeError(
        `a channel name must be at most ${MAX_CHANNEL_NAME_BYTES} bytes of UTF-8, not ${bytes}`,
      );
    }

    const channel = new RealtimeChannel(name, this.#outbox);

    // Added before any of the app's listeners, which run in the order they were added.
    channel.on("left", () => this.#forget(name));
    channel.on("refused", () => this.#forget(name));

    this.#channels.set(name, channel);
    channel.join();

    return channel;
  }

  rejoin(): void {
    for (const channel of this.#channels.values()) {
      channel.rejoin();
    }
  }

  route(message: ServerMessage): void {
    if (message.type === "joined") {
      this.#joined(message.channel, message.as);

      return;
    }

    if (message.type === "join_refused") {
      this.#channels.get(message.channel)?.refused(message);

      return;
    }

    if (
      message.type === "auth_success" ||
      message.type === "auth_pending" ||
      message.type === "auth_error"
    ) {
      return;
    }

    const channel = this.#byId(message.channel);

    if (channel === undefined) {
      return;
    }

    const { others, own } = channel.presences;

    if (message.type === "presence_arrived") {
      others.arrived(message);
    }

    if (message.type === "presence_patched") {
      others.patched(message);
    }

    if (message.type === "presence_departed") {
      others.departed(message);
    }

    if (message.type === "presence_refused") {
      own.refused(message);
    }

    if (message.type === "left") {
      channel.left(message);
    }

    if (message.type === "not_a_member") {
      channel.notAMember();
    }
  }

  values(): IterableIterator<Channel> {
    return this.#channels.values();
  }

  clear(): void {
    for (const channel of this.#channels.values()) {
      channel.reset();
    }

    this.#channels.clear();
    this.#names.clear();
  }

  /** Records the id the server gave the channel `name`. */
  #joined(name: string, id: string): void {
    const channel = this.#channels.get(name);

    if (channel !== undefined) {
      this.#names.set(id, name);
      channel.joined(id);
    }
  }

  /** Drops the channel `name`, and the id the server named it by. */
  #forget(name: string): void {
    this.#channels.delete(name);

    for (const [id, named] of this.#names) {
      if (named === name) {
        this.#names.delete(id);
      }
    }
  }

  /** The channel the server named `id` in `joined`, if the registry still has it. */
  #byId(id: string): RealtimeChannel | undefined {
    const name = this.#names.get(id);

    return name === undefined ? undefined : this.#channels.get(name);
  }
}
