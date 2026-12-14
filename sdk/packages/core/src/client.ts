import { reconnectDelay } from "./backoff";
import { ChannelRegistry, type Channels } from "./channel";
import { Events } from "./events";
import { parseMessage } from "./messages";
import { Outbox, type OutboxOptions } from "./outbox";
import { type ClientMessage, StatusCode } from "./protocol";
import { renewalDelay } from "./token";

export type ClientStatus =
  | "idle"
  | "connecting"
  | "reconnecting"
  | "open"
  | "disconnecting"
  | "closed";

const DISCONNECT_TIMEOUT_MS = 5_000;

/** The default for `ClientOptions.maxConnectAttempts`. */
const MAX_CONNECT_ATTEMPTS = 5;

/** Close codes after which a new connection can succeed: the client reconnects. */
const RECONNECT_CLOSE_CODES: ReadonlySet<number> = new Set([
  1001, // going away
  1006, // dropped without a close frame: a crashed node or a lost network
  1011, // server error
  1013, // try again later: the server is overloaded
  StatusCode.Restart,
  StatusCode.AuthTimeout,
  StatusCode.TokenExpired,
  StatusCode.UnknownKey,
]);

/** Close codes for a message the server can't accept: a bug in the client, so another try would end the same way. */
const CLIENT_FAULT_CLOSE_CODES: ReadonlySet<number> = new Set([
  StatusCode.UnsupportedData,
  StatusCode.PolicyViolation,
  StatusCode.MessageTooBig,
]);

export type ClientEvents = {
  /** `client.status` changed, from `previous` to `status`. */
  status: { status: ClientStatus; previous: ClientStatus };
};

export type Client = {
  readonly status: ClientStatus;
  readonly channels: Channels;
  connect(): Promise<void>;
  disconnect(): Promise<void>;
  on<E extends keyof ClientEvents>(
    event: E,
    listener: (event: ClientEvents[E]) => void,
  ): () => void;
};

export type ClientOptions = OutboxOptions & {
  /** WebSocket server URL, e.g. wss://realtime.shallabuf.com */
  url: string;
  /**
   * Fetches the access token for a connection.
   * `signal` aborts when `disconnect` is called first: pass it on to `fetch` to cancel the request.
   */
  getToken: (signal: AbortSignal) => Promise<string>;
  /**
   * How long `disconnect` waits for the server to answer its close, in milliseconds; 5 seconds by default.
   * On a dead network the answer never comes, and the client is `idle` once this runs out.
   */
  disconnectTimeoutMs?: number;
  /**
   * How many tries opening a connection gets before the client stays `closed`,
   * on `connect()` and on every reconnection; `MAX_CONNECT_ATTEMPTS` by default.
   * Renewing an open connection's token gets as many.
   */
  maxConnectAttempts?: number;
};
/**
 * Whether `error` is a socket's `close` event, which carries the close code.
 * Matched by shape: Node 22 has no global `CloseEvent` to test with `instanceof`.
 */
const isCloseEvent = (error: unknown): error is CloseEvent =>
  error instanceof Event && error.type === "close" && "code" in error;

/** Waits `ms`, or rejects with the signal's reason once `signal` aborts. */
const wait = (ms: number, signal: AbortSignal): Promise<void> =>
  new Promise<void>((resolve, reject) => {
    const onAbort = (): void => {
      clearTimeout(timer);
      reject(signal.reason);
    };

    const timer = setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      resolve();
    }, ms);

    signal.addEventListener("abort", onAbort, { once: true });
  });

class RealtimeClient implements Client {
  #options: ClientOptions;
  #status: ClientStatus = "idle";
  #connection: WebSocket | null = null;
  /**
   * The token of the connection being opened, then of the open connection: the last renewal's once there is one.
   * Only `#renew` reads it, and only once the connection is open.
   */
  #token: string | null = null;
  #connectPromise: Promise<void> | null = null;
  #disconnectPromise: Promise<void> | null = null;

  /** Removes the open connection's listeners. */
  #connectionListeners: AbortController | null = null;
  /** Cancels a connection in mid-way */
  #connectionAttempt: AbortController | null = null;

  /** Every message except `auth`, on its way to the server, for the open connection only. */
  #outbox: Outbox;
  /** Joined on every connection; a channel added while one is open is joined at once. */
  #channels: ChannelRegistry;

  readonly #events = new Events<ClientEvents>();

  constructor(options: ClientOptions) {
    this.#options = options;
    this.#outbox = new Outbox(options);
    this.#channels = new ChannelRegistry(this.#outbox);
  }

  get status(): ClientStatus {
    return this.#status;
  }

  get channels(): Channels {
    return this.#channels;
  }

  on<E extends keyof ClientEvents>(
    event: E,
    listener: (event: ClientEvents[E]) => void,
  ): () => void {
    return this.#events.on(event, listener);
  }

  connect(): Promise<void> {
    if (
      (this.#status === "connecting" || this.#status === "reconnecting") &&
      this.#connectPromise
    ) {
      return this.#connectPromise;
    }

    if (this.#status === "open") {
      return Promise.resolve();
    }

    if (this.#status === "disconnecting") {
      return Promise.reject(new Error("the client is disconnecting: connect once it is idle"));
    }

    // Set synchronously, before any await, so concurrent calls see an attempt under way.
    if (this.#status !== "reconnecting") {
      this.#setStatus("connecting");
    }

    const connectionAttempt = new AbortController();
    this.#connectionAttempt = connectionAttempt;

    this.#connectPromise = this.#open(connectionAttempt.signal)
      .then(() => {
        const connection = this.#connection;

        // `#open` resolves only once it has set the connection.
        /* v8 ignore start */
        if (connection === null) {
          return;
        }
        /* v8 ignore stop */

        const connectionListeners = new AbortController();

        this.#connectionListeners = connectionListeners;
        this.#setStatus("open");

        connection.addEventListener(
          "close",
          (event) => {
            connectionListeners.abort();
            this.#connection = null;
            this.#token = null;
            this.#connectionListeners = null;

            // The next connection, a reconnection or a later `connect()`,
            // starts from the channels, not from what this one had yet to send.
            this.#outbox.pause();
            this.#outbox.clear();
            this.#channels.rejoin();

            if (RECONNECT_CLOSE_CODES.has(event.code)) {
              this.#reconnect();

              return;
            }

            this.#setStatus("closed");
          },
          { once: true, signal: connectionListeners.signal },
        );

        connection.addEventListener(
          "message",
          (event: MessageEvent) => {
            const parsed = parseMessage(event.data);

            if (Array.isArray(parsed)) {
              for (const message of parsed) {
                this.#channels.route(message);
              }
            } else if (parsed !== null) {
              this.#channels.route(parsed);
            }
          },
          { signal: connectionListeners.signal },
        );

        this.#outbox.resume((batch) => {
          // A closing socket discards the batch without an error, which loses nothing:
          // the `close` that follows clears the outbox, and the next connection rebuilds what it held.
          connection.send(batch);

          return true;
        });

        void this.#renew_loop(connection, connectionListeners.signal);
      })
      .catch((error: unknown) => {
        // Connection attempt was aborted by the client, keep `idle` status
        if (connectionAttempt.signal.aborted) {
          throw connectionAttempt.signal.reason;
        }

        this.#setStatus("closed");
        throw error;
      })
      .finally(() => {
        // Is this a current attempt
        if (this.#connectionAttempt === connectionAttempt) {
          this.#connectionAttempt = null;
          this.#connectPromise = null;
        }
      });

    return this.#connectPromise;
  }

  disconnect(): Promise<void> {
    if (this.#status === "disconnecting" && this.#disconnectPromise) {
      return this.#disconnectPromise;
    }

    this.#outbox.pause();
    this.#outbox.clear();
    this.#channels.clear();

    // Abandons the attempt under way: the app no longer wants a connection.
    if (this.#status === "connecting" || this.#status === "reconnecting") {
      // The app cancels its own attempt, so its `AbortError` is no failure to report:
      // an app may call `connect()` without awaiting it, and Node ends the process on a rejection nobody handles.
      // Callers that await the promise still see the rejection.
      this.#connectPromise?.catch(() => {});
      this.#connectionAttempt?.abort();
      this.#connectionAttempt = null;
      this.#connectPromise = null;
      this.#setStatus("idle");

      return Promise.resolve();
    }

    // idle, closed: nothing to close.
    if (this.#status !== "open" || !this.#connection) {
      return Promise.resolve();
    }

    const connection = this.#connection;
    const listeners = new AbortController();
    const timeoutMs = this.#options.disconnectTimeoutMs ?? DISCONNECT_TIMEOUT_MS;
    let timer: ReturnType<typeof setTimeout> | undefined;

    // Drops the current connection's `close` listener.
    //
    // If the server is slow to respond, the close frame (the answer to the client's close) may arrive much later.
    // Holding the connection in the `disconnecting` state the whole time would block the client
    // from establishing a new connection.
    // The timeout below stops waiting for the close frame,
    // so the old socket's `close` can still fire after a new connection is open.
    // With the listener still attached, that late event would wipe out the new connection:
    //
    // | When  | What happens                                | #connection | #status       |
    // | ----- | ------------------------------------------- | ----------- | ------------- |
    // | 0 s   | `disconnect()` calls `A.close(1000)`        | A           | disconnecting |
    // | 5 s   | timeout: no close frame from the server yet | null        | idle          |
    // | 6 s   | `connect()` opens socket B                  | B           | open          |
    // | later | A's close frame arrives, A's listener runs  | null        | closed        |
    //
    // The last row loses B while it is still open.
    this.#connectionListeners?.abort();
    this.#connectionListeners = null;

    this.#setStatus("disconnecting");
    connection.close(1000);

    this.#disconnectPromise = new Promise<void>((resolve) => {
      // A dead server never answers the close; the timeout stops waiting for it.
      timer = setTimeout(resolve, timeoutMs);
      connection.addEventListener("close", () => resolve(), {
        once: true,
        signal: listeners.signal,
      });
    }).finally(() => {
      clearTimeout(timer);
      listeners.abort();
      this.#connection = null;
      this.#token = null;
      this.#disconnectPromise = null;
      this.#setStatus("idle");
    });

    return this.#disconnectPromise;
  }

  /**
   * Opens a connection in up to `maxConnectAttempts` tries,
   * and rejects with the last try's error once they are used up or `signal` aborts.
   */
  async #open(signal: AbortSignal): Promise<void> {
    for (let attempt = 0; ; attempt++) {
      // Backoff with jitter applied for every retry, not the first connection attempt
      if (this.#status === "reconnecting" || attempt !== 0) {
        await wait(reconnectDelay(attempt), signal);
      }

      const lastTry = attempt + 1 >= (this.#options.maxConnectAttempts ?? MAX_CONNECT_ATTEMPTS);

      // A failed fetch is a failed try, like a failed handshake:
      // offline, the fetch fails along with the connection it's for.
      try {
        this.#token = await this.#options.getToken(signal);
      } catch (error) {
        if (signal.aborted || lastTry) {
          throw error;
        }

        continue;
      }

      // For a `getToken` that ignores the signal: no socket is opened after an abort.
      signal.throwIfAborted();

      // A runtime that refuses the socket, e.g. `ws://` from an `https://` page, refuses it every time:
      // not a failed try, so it's outside the retry.
      const connection = new WebSocket(this.#options.url);

      try {
        this.#connection = await this.#handshake(connection, this.#token, signal);

        return;
      } catch (error) {
        // The handshake fails with the socket's `error` or `close` event, or the abort's reason.
        // Stops retrying if:
        // - the client disconnected;
        // - the server closed the socket for the client's fault;
        // - the attempts are used up.
        const clientFault = isCloseEvent(error) && CLIENT_FAULT_CLOSE_CODES.has(error.code);

        if (signal.aborted || clientFault || lastTry) {
          throw error;
        }
      }
    }
  }

  /**
   * Authenticates a new socket: sends `auth` once it opens, and resolves on `auth_success`.
   */
  async #handshake(connection: WebSocket, token: string, signal: AbortSignal): Promise<WebSocket> {
    // `once` removes only the listener that fired; aborting removes the others as well.
    const controller = new AbortController();
    const options = { once: true, signal: controller.signal };

    // Waits for the server to accept the token: the connection is usable only from then on.
    await new Promise<void>((resolve, reject) => {
      connection.addEventListener(
        "open",
        // The server accepts nothing else until the connection is authenticated.
        () => {
          connection.send(JSON.stringify({ type: "auth", token } satisfies ClientMessage));
        },
        options,
      );

      connection.addEventListener(
        "message",
        (event: MessageEvent) => {
          // Before authentication, nothing else is in flight: the server's reply comes alone, as an object.
          const parsed = parseMessage(event.data);

          if (!Array.isArray(parsed) && parsed?.type === "auth_success") {
            resolve();
          }
        },
        { signal: controller.signal },
      );

      connection.addEventListener("error", reject, options);
      connection.addEventListener("close", reject, options);

      // `WebSocket` takes no signal: closing it abandons the handshake,
      // or ends a connection still waiting for `auth_success`.
      // While the socket connects, nothing is sent and the code is ignored.
      signal.addEventListener(
        "abort",
        () => {
          reject(signal.reason);
          connection.close(1000);
        },
        options,
      );
    }).finally(() => controller.abort());

    // An abort after `auth_success` arrived but before this step: the connection opened for nothing.
    // The window is a few microtasks wide, too narrow for a test to reach on purpose.
    /* v8 ignore start */
    if (signal.aborted) {
      connection.close(1000);
    }
    /* v8 ignore stop */

    signal.throwIfAborted();

    return connection;
  }

  /**
   * Renews the open connection's token before it expires, until `signal` aborts.
   */
  async #renew_loop(connection: WebSocket, signal: AbortSignal): Promise<void> {
    try {
      for (;;) {
        // open connection always has a token to renew:
        // `#open` sets the token before renewal starts, and the service refuses one without `exp`.
        /* v8 ignore start */
        if (this.#token === null) {
          return;
        }

        const delay = renewalDelay(this.#token, Date.now());

        if (delay === null) {
          return;
        }
        /* v8 ignore stop */

        await wait(delay, signal);

        for (let attempt = 1; ; attempt++) {
          try {
            const next = await this.#options.getToken(signal);

            signal.throwIfAborted();
            await this.#reauthenticate(connection, next, signal);
            this.#token = next;

            break;
          } catch (error) {
            // An abort isn't a failed try: it ends the renewal.
            if (signal.aborted) {
              throw error;
            }

            if (attempt >= (this.#options.maxConnectAttempts ?? MAX_CONNECT_ATTEMPTS)) {
              return;
            }

            await wait(reconnectDelay(attempt), signal);
          }
        }
      }
    } catch {
      // Only the abort gets here: every failed try is handled in the loop.
    }
  }

  /** Sends `token` in `auth` on the open `connection`, and resolves on `auth_success`, rejects on `auth_error`. */
  async #reauthenticate(connection: WebSocket, token: string, signal: AbortSignal): Promise<void> {
    const controller = new AbortController();

    await new Promise<void>((resolve, reject) => {
      connection.addEventListener(
        "message",
        (event: MessageEvent) => {
          // The server answers `auth` alone, as an object: only `joined` and its presences share an array.
          const parsed = parseMessage(event.data);

          if (!Array.isArray(parsed) && parsed?.type === "auth_success") {
            resolve();
          }

          if (!Array.isArray(parsed) && parsed?.type === "auth_error") {
            reject(new Error(`the server refused the renewed token with ${parsed.code}`));
          }
        },
        { signal: controller.signal },
      );

      signal.addEventListener("abort", () => reject(signal.reason), {
        once: true,
        signal: controller.signal,
      });

      // `auth` goes on its own, never in a batch with other messages.
      connection.send(JSON.stringify({ type: "auth", token } satisfies ClientMessage));
    }).finally(() => controller.abort());
  }

  /**
   * Changes the status, and announces the change in a microtask.
   */
  #setStatus(status: ClientStatus): void {
    const previous = this.#status;

    /* v8 ignore start */
    if (status === previous) {
      return;
    }
    /* v8 ignore stop */

    this.#status = status;
    queueMicrotask(() => this.#events.emit("status", { status, previous }));
  }

  /** Opens a new connection in place of one that ended, with backoff. */
  #reconnect(): void {
    this.#setStatus("reconnecting");
    this.connect().catch(() => {
      // No caller waits on a reconnection: its outcome shows in `status`.
      // Node ends the process on a rejection nobody handles.
    });
  }
}

/** Whether `new WebSocket` takes `url`: a `ws:` or `wss:` address without a fragment. */
const isWebSocketUrl = (url: string): boolean => {
  try {
    const { protocol } = new URL(url);

    return (protocol === "ws:" || protocol === "wss:") && !url.includes("#");
  } catch {
    return false;
  }
};

export const createClient = (options: ClientOptions): Client => {
  if (!isWebSocketUrl(options.url)) {
    throw new TypeError(`not a WebSocket address: ${options.url}`);
  }

  return new RealtimeClient(options);
};
