import { once } from "node:events";
import { setTimeout as sleep } from "node:timers/promises";

import { afterEach, beforeEach, describe, expect, inject, test, vi } from "vitest";

import { RECONNECT_CAP_MS } from "#src/backoff";
import { type Client, type ClientOptions, createClient as createRealtimeClient } from "#src/client";
import { MAX_BATCH_WAIT_MS, Outbox } from "#src/outbox";
import type { Others, Own } from "#src/presences";

import { type RealtimeProxy, startProxy } from "./helpers/proxy";
import { signToken, tamper } from "./helpers/token";

const DISCONNECT_TIMEOUT_MS = 50;

const { url: REALTIME_URL, signingKey } = inject("realtime");

/** A token the realtime service accepts. */
const TOKEN = await signToken(signingKey, "sdk-tests", "alice");

/** Every client a test made. A client left open would keep reconnecting after its test ends. */
const clients: Client[] = [];

const createClient = (options: ClientOptions): Client => {
  const client = createRealtimeClient(options);

  clients.push(client);

  return client;
};

/** The proxy each test's clients connect through, in front of the realtime service. */
let server: RealtimeProxy;
let DEFAULT_CLIENT_OPTIONS: ClientOptions;

beforeEach(async () => {
  server = await startProxy(REALTIME_URL);

  DEFAULT_CLIENT_OPTIONS = {
    url: server.url,
    getToken: async () => TOKEN,
    disconnectTimeoutMs: DISCONNECT_TIMEOUT_MS,
  };
});

afterEach(async () => {
  await Promise.all(clients.splice(0).map((client) => client.disconnect()));
  await server.stop();
});

describe("address", () => {
  test.each(["", "realtime.test", "https://realtime.test", "wss://realtime.test/#part"])(
    "`createClient()` refuses %j",
    (url) => {
      expect(() => createClient({ ...DEFAULT_CLIENT_OPTIONS, url })).toThrow(TypeError);
    },
  );

  test.each(["ws://localhost:8080", "wss://realtime.test"])("`createClient()` takes %j", (url) => {
    expect(() => createClient({ ...DEFAULT_CLIENT_OPTIONS, url })).not.toThrow();
  });
});

describe("opening", () => {
  // Fakes the timers the client's backoff runs on; the network stays real.
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  test("`idle` client's status becomes `connecting` right after `connect()` is called", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);
    const connectPromise = client.connect();

    // We don't need to await `connectPromise` to check that status has changed
    expect(client.status).toBe("connecting");

    // Since we don't wait on this promise, server will reject this connection attempt which fails the test case.
    // We could either await until connected or ignore the rejection
    connectPromise.catch(() => {});
  });

  test("first message on new connection is `auth` with token, `type` as its first key", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();

    // Compared as text: the server refuses a message whose first key isn't `type`.
    await expect
      .poll(() => server.connectionHistory[0]?.messages)
      .toEqual([`{"type":"auth","token":"${TOKEN}"}`]);
  });

  test("refused token (4003) is fetched again for next try", async () => {
    const fetchedTokens: string[] = [];

    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      // The first two are refused for their signature; each token differs by its user.
      getToken: async () => {
        const token = await signToken(signingKey, "sdk-tests", `user-${fetchedTokens.length}`);
        const fetched = fetchedTokens.length < 2 ? tamper(token) : token;

        fetchedTokens.push(fetched);

        return fetched;
      },
    });

    const connectPromise = client.connect();
    await expect
      .poll(async () => {
        // Moves fake time on by the longest backoff before each check.
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return client.status;
      })
      .toBe("open");
    await connectPromise;

    // Every try sent the token fetched for it.
    expect(server.connectionHistory.map(({ messages }) => messages[0])).toEqual(
      fetchedTokens.map((token) => `{"type":"auth","token":"${token}"}`),
    );
  });

  test("token refused (4003) on every try leaves client closed after 5 tries", async () => {
    let tokenRequests = 0;

    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      // Refused by the realtime service for its signature.
      getToken: async () => {
        tokenRequests += 1;
        return tamper(TOKEN);
      },
    });

    const rejection = expect(client.connect()).rejects.toMatchObject({ code: 4003 });
    await expect
      .poll(async () => {
        // Moves fake time on by the longest backoff before each check.
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return client.status;
      })
      .toBe("closed");
    await rejection;
    expect(tokenRequests).toBe(5);
  });

  test("client fault is recognised without global `CloseEvent`, as on Node 22", async () => {
    let tokenRequests = 0;

    server.authReply = { close: 1008 };
    vi.stubGlobal("CloseEvent", undefined);

    try {
      const client = createClient({
        ...DEFAULT_CLIENT_OPTIONS,
        getToken: async () => {
          tokenRequests += 1;
          return TOKEN;
        },
      });

      await expect(client.connect()).rejects.toMatchObject({ code: 1008 });
      expect(tokenRequests).toBe(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  test.each([1003, 1008, 1009])(
    "close with %d before `auth_success` leaves client closed without another try",
    async (code) => {
      let tokenRequests = 0;

      server.authReply = { close: code };

      const client = createClient({
        ...DEFAULT_CLIENT_OPTIONS,
        getToken: async () => {
          tokenRequests += 1;
          return TOKEN;
        },
      });

      // The code means the client sent something wrong: another try would end the same way.
      await expect(client.connect()).rejects.toMatchObject({ code });
      expect(client.status).toBe("closed");
      expect(tokenRequests).toBe(1);
    },
  );

  test("data that isn't server message is ignored while waiting for `auth_success`", async () => {
    // Binary data, and text that isn't JSON.
    server.beforeAuthSuccess = [Buffer.from([1, 2, 3]), "not json"];

    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();

    expect(client.status).toBe("open");
  });

  test("repeated `connect()` doesn't create multiple attempts to establish ws connection", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);
    const firstConnectPromise = client.connect();
    const secondConnectPromise = client.connect();

    // No matter how many times `connect()` is called,
    // client always have only one connectionPromise at the same time
    expect(firstConnectPromise).toBe(secondConnectPromise);

    // We can await either bc stored promise reference
    await firstConnectPromise;

    // Only one connection has been established
    expect(server.connectionHistory).toHaveLength(1);
  });

  test("`connect()` on open client resolves and opens no second connection", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();

    expect(client.status).toBe("open");

    // Has no effect since connection already open
    await client.connect();

    expect(server.connectionHistory).toHaveLength(1);
  });

  test("server that refuses connection gets 5 tries, then leaves client closed", async () => {
    let tokenRequests = 0;

    server.refuseWith = 503;

    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      getToken: async () => {
        tokenRequests += 1;

        return TOKEN;
      },
    });
    const rejection = expect(client.connect()).rejects.toBeInstanceOf(Event);

    await expect
      .poll(async () => {
        // Moves fake time on by the longest backoff before each check.
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return client.status;
      })
      .toBe("closed");
    await rejection;
    expect(tokenRequests).toBe(5);

    // Connection was never established
    expect(server.connectionHistory).toHaveLength(0);
  });

  test("`maxConnectAttempts` sets how many tries opening connection gets", async () => {
    let tokenRequests = 0;

    server.refuseWith = 503;

    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      maxConnectAttempts: 2,
      getToken: async () => {
        tokenRequests += 1;

        return TOKEN;
      },
    });

    const rejection = expect(client.connect()).rejects.toBeInstanceOf(Event);

    await expect
      .poll(async () => {
        // Moves fake time on by the longest backoff before each check.
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return client.status;
      })
      .toBe("closed");

    await rejection;
    expect(tokenRequests).toBe(2);
  });

  test("unreachable server rejects and leaves client closed", async () => {
    await server.stop();

    const client = createClient(DEFAULT_CLIENT_OPTIONS);
    const rejection = expect(client.connect()).rejects.toBeInstanceOf(Event);

    await expect
      .poll(async () => {
        // Moves fake time on by the longest backoff before each check.
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return client.status;
      })
      .toBe("closed");
    await rejection;
  });

  test("`getToken()` failing once is tried again, and connection opens", async () => {
    let tokenRequests = 0;
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      getToken: async () => {
        tokenRequests += 1;

        if (tokenRequests === 1) {
          throw new Error("offline");
        }

        return TOKEN;
      },
    });

    const connectPromise = client.connect();
    await expect
      .poll(async () => {
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return client.status;
      })
      .toBe("open");
    await connectPromise;

    expect(tokenRequests).toBe(2);
    expect(server.connectionHistory).toHaveLength(1);
  });

  test("failing `getToken()` leaves client closed once its 5 tries are used up, with no connection opened", async () => {
    let tokenRequests = 0;
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      getToken: async () => {
        tokenRequests += 1;
        throw new Error("token service is down");
      },
    });

    const rejection = expect(client.connect()).rejects.toThrow("token service is down");
    await expect
      .poll(async () => {
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return client.status;
      })
      .toBe("closed");
    await rejection;

    expect(tokenRequests).toBe(5);
    expect(server.connectionHistory).toHaveLength(0);
  });

  test("`getToken()` rejecting with close event isn't mistaken for client fault", async () => {
    let tokenRequests = 0;
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      // Shaped like the server closing for the client's fault, which would end the tries at once.
      getToken: async () => {
        tokenRequests += 1;
        throw Object.assign(new Event("close"), { code: 1008 });
      },
    });

    const rejection = expect(client.connect()).rejects.toBeInstanceOf(Event);
    await expect
      .poll(async () => {
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return client.status;
      })
      .toBe("closed");
    await rejection;

    expect(tokenRequests).toBe(5);
  });

  test("socket runtime refuses to create rejects at once and leaves client closed", async () => {
    // A runtime throws from `new WebSocket` for a socket it never allows,
    // e.g. `ws://` from an `https://` page, which no local server can make Node do.
    vi.stubGlobal(
      "WebSocket",
      class {
        constructor() {
          throw new DOMException("insecure connection", "SecurityError");
        }
      },
    );

    try {
      const client = createClient(DEFAULT_CLIENT_OPTIONS);

      await expect(client.connect()).rejects.toThrow("insecure connection");
      expect(client.status).toBe("closed");
    } finally {
      vi.unstubAllGlobals();
    }
  });

  test("`connect()` abandoned by `disconnect()` doesn't crash process when nobody awaits it", async () => {
    const unhandled: unknown[] = [];
    const report = (reason: unknown): void => {
      unhandled.push(reason);
    };

    process.on("unhandledRejection", report);

    try {
      const client = createClient(DEFAULT_CLIENT_OPTIONS);

      client.connect();
      await client.disconnect();

      // Node reports a rejection left unhandled once the current turn of the event loop ends.
      await new Promise((resolve) => setImmediate(resolve));

      expect(unhandled).toEqual([]);
    } finally {
      process.off("unhandledRejection", report);
    }
  });
});

describe("ending without being asked", () => {
  // Fakes the timers the client's backoff runs on; the network stays real.
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  test.each([1001, 1011, 1012, 1013, 4000, 4001, 4002])(
    "server closing open connection with %d makes client reconnect with new token",
    async (code) => {
      let tokenRequests = 0;
      const client = createClient({
        ...DEFAULT_CLIENT_OPTIONS,
        getToken: async () => {
          tokenRequests += 1;

          return TOKEN;
        },
      });

      await client.connect();
      server.connectionHistory[0]?.ws.close(code);

      // The client waits for its backoff before trying again.
      await expect.poll(() => client.status).toBe("reconnecting");
      expect(server.connectionHistory).toHaveLength(1);

      await expect
        .poll(async () => {
          // Moves fake time on by the longest backoff before each check.
          await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

          return client.status;
        })
        .toBe("open");

      expect(server.connectionHistory).toHaveLength(2);
      expect(tokenRequests).toBe(2);
    },
  );

  test("network drop of open connection makes client reconnect", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();
    // Ends the TCP connection without a close frame: the client sees 1006.
    await server.drop(0);

    // The client waits for its backoff before trying again.
    await expect.poll(() => client.status).toBe("reconnecting");
    await expect
      .poll(async () => {
        // Moves fake time on by the longest backoff before each check.
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return client.status;
      })
      .toBe("open");

    expect(server.connectionHistory).toHaveLength(2);
  });

  test.each([1000, 1003, 1008, 1009, 4003])(
    "server closing open connection with %d leaves client closed for good",
    async (code) => {
      const client = createClient(DEFAULT_CLIENT_OPTIONS);

      await client.connect();
      server.connectionHistory[0]?.ws.close(code);
      await expect.poll(() => client.status).toBe("closed");

      // A new connection would end the same way, so none is tried.
      await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);
      await sleep(20);

      expect(client.status).toBe("closed");
      expect(server.connectionHistory).toHaveLength(1);
    },
  );

  test("reconnection keeps trying while server refuses it", async () => {
    let tokenRequests = 0;
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      getToken: async () => {
        tokenRequests += 1;

        return TOKEN;
      },
    });

    await client.connect();
    server.refuseWith = 503;
    server.connectionHistory[0]?.ws.close(1012);

    // Each refused try is followed by another one.
    await expect
      .poll(async () => {
        // Moves fake time on by the longest backoff before each check.
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return tokenRequests;
      })
      .toBeGreaterThanOrEqual(4);

    expect(client.status).toBe("reconnecting");

    server.refuseWith = null;

    await expect
      .poll(async () => {
        // Moves fake time on by the longest backoff before each check.
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return client.status;
      })
      .toBe("open");

    expect(server.connectionHistory).toHaveLength(2);
  });

  test("reconnection gives up after 5 refused tries and leaves client closed", async () => {
    let tokenRequests = 0;
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      getToken: async () => {
        tokenRequests += 1;

        return TOKEN;
      },
    });

    await client.connect();
    server.refuseWith = 503;
    server.connectionHistory[0]?.ws.close(1012);

    await expect
      .poll(async () => {
        // Moves fake time on by the longest backoff before each check.
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return client.status;
      })
      .toBe("closed");
    // The first connection's token, then one for each of the 5 tries.
    expect(tokenRequests).toBe(6);

    // No try follows the last one.
    await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);
    await sleep(20);

    expect(client.status).toBe("closed");
    expect(tokenRequests).toBe(6);
  });

  test("`connect()` while reconnecting resolves once client is open again", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();
    server.connectionHistory[0]?.ws.close(1012);
    await expect.poll(() => client.status).toBe("reconnecting");

    const connectingPromise = client.connect();

    await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);
    await connectingPromise;

    expect(client.status).toBe("open");
    expect(server.connectionHistory).toHaveLength(2);
  });

  test("`disconnect()` while waiting to reconnect cancels reconnection and leaves client idle", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();
    server.connectionHistory[0]?.ws.close(1012);
    await expect.poll(() => client.status).toBe("reconnecting");

    const connectingPromise = client.connect();

    await client.disconnect();

    expect(client.status).toBe("idle");
    // Rejects at once, without waiting out the backoff.
    await expect(connectingPromise).rejects.toMatchObject({ name: "AbortError" });

    await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);
    await sleep(20);

    expect(client.status).toBe("idle");
    expect(server.connectionHistory).toHaveLength(1);
  });

  test("`connect()` called after failed attempt opens new connection", async () => {
    server.refuseWith = 503;

    const client = createClient(DEFAULT_CLIENT_OPTIONS);
    const failedConnection = client.connect();
    const rejection = expect(failedConnection).rejects.toBeInstanceOf(Event);

    await expect
      .poll(async () => {
        // Moves fake time on by the longest backoff before each check.
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return client.status;
      })
      .toBe("closed");

    await rejection;

    server.refuseWith = null;

    const retriedConnection = client.connect();

    // This is a new connection, bc at the moment second `connect()` was called first attempt was already rejected
    expect(retriedConnection).not.toBe(failedConnection);

    await retriedConnection;

    expect(client.status).toBe("open");
    expect(server.connectionHistory).toHaveLength(1);
  });

  test("`connect()` called after server closed connection for good opens new one", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();
    server.connectionHistory[0]?.ws.close(4003);
    await expect.poll(() => client.status).toBe("closed");
    await client.connect();

    expect(client.status).toBe("open");
    expect(server.connectionHistory).toHaveLength(2);
  });
});

describe("receiving messages", () => {
  test("messages on open connection leave it open", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();

    // Text that isn't JSON, binary data, and a message.
    server.connectionHistory[0]?.ws.send("not json");
    server.connectionHistory[0]?.ws.send(Buffer.from([1, 2, 3]));
    server.connectionHistory[0]?.ws.send(
      JSON.stringify({
        type: "presence_departed",
        channel: "T0nMGF0mGukMGIjoa3GBYQ",
        from: { userId: "bob", connId: "AAAAAAAAAAAAAAAAAAAAAA" },
      }),
    );
    await sleep(20);

    expect(client.status).toBe("open");
    expect(server.connectionHistory).toHaveLength(1);
  });
});

describe("channels", () => {
  const auth = { type: "auth", token: TOKEN };
  const join = (channel: string): unknown => ({ type: "join", channel });

  /** The messages the client sent on its connection at `index`, parsed. */
  const sent = (index: number): unknown[] | undefined =>
    server.connectionHistory[index]?.messages.map((message) => JSON.parse(message));

  /** Long enough for any batch the outbox holds to go out. */
  const outboxFlushed = (): Promise<void> => sleep(MAX_BATCH_WAIT_MS * 2);

  test("`join()` before `connect()` sends `join` once connection is open", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    client.channels.join("canvas:42");
    await client.connect();

    await expect.poll(() => sent(0)).toEqual([auth, [join("canvas:42")]]);
  });

  test("`join()` on open client sends `join`", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();
    client.channels.join("canvas:42");

    await expect.poll(() => sent(0)).toEqual([auth, [join("canvas:42")]]);
  });

  test("joins made before `connect()` go out in one batch, in order", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    client.channels.join("canvas:1");
    client.channels.join("canvas:2");
    client.channels.join("canvas:3");
    await client.connect();

    await expect
      .poll(() => sent(0))
      .toEqual([auth, [join("canvas:1"), join("canvas:2"), join("canvas:3")]]);
  });

  test("joining same name again sends no second `join`", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();
    const channel = client.channels.join("canvas:42");
    await expect.poll(() => sent(0)).toEqual([auth, [join("canvas:42")]]);

    expect(client.channels.join("canvas:42")).toBe(channel);

    await outboxFlushed();

    expect(sent(0)).toEqual([auth, [join("canvas:42")]]);
  });

  test("`disconnect()` forgets channels", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    const channel = client.channels.join("canvas:42");
    await client.connect();
    await expect.poll(() => sent(0)).toEqual([auth, [join("canvas:42")]]);
    await client.disconnect();
    await client.connect();
    await outboxFlushed();

    expect(sent(1)).toEqual([auth]);
    expect(client.channels.join("canvas:42")).not.toBe(channel);
  });

  test("write to channel from before `disconnect()` doesn't reach next connection", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);
    const old = client.channels.join("canvas:42");

    await client.connect();
    await expect.poll(() => old.id).not.toBeNull();
    await client.disconnect();

    // The same name has the same id: a stale write would land on the new channel's membership.
    old.presences.own.set({ stale: true });
    client.channels.join("canvas:42");
    await client.connect();
    await outboxFlushed();

    expect(sent(1)).toEqual([auth, [join("canvas:42")]]);
  });

  test("`join_refused` from server is heard by channel, and removes it", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);
    const heard: unknown[] = [];

    const refused = client.channels.join("canvas:1");
    refused.on("refused", ({ message }) => heard.push(message.code));
    client.channels.join("canvas:2");
    await client.connect();
    await expect.poll(() => sent(0)).toEqual([auth, [join("canvas:1"), join("canvas:2")]]);

    // The service refuses no name the SDK sends, so the proxy hands the client the refusal.
    server.connectionHistory[0]?.ws.send(
      JSON.stringify({
        type: "join_refused",
        channel: "canvas:1",
        code: "limit_exceeded",
        message: "the channel is full",
      }),
    );

    await expect.poll(() => heard).toEqual(["limit_exceeded"]);
    // Joined again, a removed name makes a new channel.
    expect(client.channels.join("canvas:1")).not.toBe(refused);
  });

  test("messages sharing JSON array are each handled, in order", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    const first = client.channels.join("canvas:1");
    const second = client.channels.join("canvas:2");
    await client.connect();
    await expect.poll(() => sent(0)).toEqual([auth, [join("canvas:1"), join("canvas:2")]]);

    // The service sends an array only for `joined` and its presences, so the proxy hands the client one.
    const refused = (channel: string): object => ({
      type: "join_refused",
      channel,
      code: "limit_exceeded",
      message: "the channel is full",
    });
    server.connectionHistory[0]?.ws.send(
      JSON.stringify([refused("canvas:1"), refused("canvas:2")]),
    );

    // Joined again, a removed name makes a new channel.
    await expect.poll(() => client.channels.join("canvas:1")).not.toBe(first);
    expect(client.channels.join("canvas:2")).not.toBe(second);
  });

  test("`leave()` sends `leave` with channel's id, and server's `left` sts channel's id to null", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);
    const channel = client.channels.join("canvas:42");

    await client.connect();
    await expect.poll(() => channel.id).not.toBeNull();

    const id = channel.id;

    channel.leave();

    await expect
      .poll(() => sent(0))
      .toEqual([auth, [join("canvas:42")], [{ type: "leave", channel: id }]]);

    await expect.poll(() => channel.id).toBeNull();
  });

  test("left channel is heard leaving, and its name is joined again on same connection", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);
    const channel = client.channels.join("canvas:42");
    const heard: unknown[] = [];

    channel.on("left", ({ message }) => heard.push(message?.type));
    await client.connect();
    await expect.poll(() => channel.id).not.toBeNull();
    channel.leave();
    await expect.poll(() => heard).toEqual(["left"]);

    const again = client.channels.join("canvas:42");

    expect(again).not.toBe(channel);
    await expect.poll(() => again.id).not.toBeNull();
    expect(server.connectionHistory).toHaveLength(1);
  });

  describe("on reconnect", () => {
    // Fakes the timers the client's backoff and outbox run on; the network stays real.
    beforeEach(() => {
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    });

    afterEach(() => {
      vi.useRealTimers();
    });

    /** Drops the connection at `index`, and waits for the client to open the next one. */
    const dropAndReopen = async (client: Client, index: number): Promise<void> => {
      // Ends the TCP connection without a close frame: the client sees 1006.
      await server.drop(index);
      await expect.poll(() => client.status).toBe("reconnecting");
    };

    /** Moves fake time on by the longest backoff before each check, until the client is open. */
    const reopened = async (client: Client): Promise<void> => {
      await expect
        .poll(async () => {
          await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

          return client.status;
        })
        .toBe("open");
    };

    test("new connection re-joins every channel", async () => {
      const client = createClient(DEFAULT_CLIENT_OPTIONS);

      client.channels.join("canvas:1");
      client.channels.join("canvas:2");
      await client.connect();
      await expect.poll(() => sent(0)).toEqual([auth, [join("canvas:1"), join("canvas:2")]]);
      await dropAndReopen(client, 0);
      await reopened(client);

      await expect.poll(() => sent(1)).toEqual([auth, [join("canvas:1"), join("canvas:2")]]);
    });

    test("`connect()` after server closed connection for good re-joins every channel", async () => {
      const client = createClient(DEFAULT_CLIENT_OPTIONS);

      client.channels.join("canvas:1");
      client.channels.join("canvas:2");
      await client.connect();
      await expect.poll(() => sent(0)).toEqual([auth, [join("canvas:1"), join("canvas:2")]]);
      server.connectionHistory[0]?.ws.close(1000);
      await expect.poll(() => client.status).toBe("closed");
      await client.connect();

      await expect.poll(() => sent(1)).toEqual([auth, [join("canvas:1"), join("canvas:2")]]);
    });

    test("`join()` while reconnecting is sent once on new connection", async () => {
      const client = createClient(DEFAULT_CLIENT_OPTIONS);

      await client.connect();
      await dropAndReopen(client, 0);
      client.channels.join("canvas:42");
      await reopened(client);

      await expect.poll(() => sent(1)).toEqual([auth, [join("canvas:42")]]);
    });

    test("`join` still waiting when connection drops is sent once on new connection", async () => {
      const client = createClient(DEFAULT_CLIENT_OPTIONS);

      await client.connect();
      // Fake time stands still, so the outbox holds the `join` until the drop.
      client.channels.join("canvas:42");
      await dropAndReopen(client, 0);
      await reopened(client);

      expect(sent(0)).toEqual([auth]);
      await expect.poll(() => sent(1)).toEqual([auth, [join("canvas:42")]]);
    });
  });
});

describe("status listener", () => {
  /** Every change the client's listener hears, as `previous → status`. */
  const recordStatuses = (client: Client): string[] => {
    const heard: string[] = [];

    client.on("status", ({ status, previous }) => heard.push(`${previous} → ${status}`));

    return heard;
  };

  test("listener hears every change of status, from `connect()` to `disconnect()`", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);
    const heard = recordStatuses(client);

    await client.connect();
    await client.disconnect();

    await expect
      .poll(() => heard)
      .toEqual([
        "idle → connecting",
        "connecting → open",
        "open → disconnecting",
        "disconnecting → idle",
      ]);
  });

  test("listener hears `reconnecting`, then `open`, after server closes connection with 1012", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();

    const heard = recordStatuses(client);

    server.connectionHistory[0]?.ws.close(1012);

    await expect
      .poll(() => heard, { timeout: 5_000 })
      .toEqual(["open → reconnecting", "reconnecting → open"]);
  });

  test("listener hears `closed` when token is refused on only try", async () => {
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      maxConnectAttempts: 1,
      getToken: async () => tamper(TOKEN),
    });
    const heard = recordStatuses(client);

    await expect(client.connect()).rejects.toBeDefined();

    await expect.poll(() => heard).toEqual(["idle → connecting", "connecting → closed"]);
  });

  test("stopped listener hears nothing more, and others still do", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);
    const stopped: string[] = [];
    const kept = recordStatuses(client);
    const stop = client.on("status", ({ status }) => stopped.push(status));

    stop();
    await client.connect();

    await expect.poll(() => kept).toEqual(["idle → connecting", "connecting → open"]);
    expect(stopped).toEqual([]);
  });

  test("`disconnect()` called by listener on `connecting` leaves client idle, with no connection opened", async () => {
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      // Like `fetch`, the token request ends only when its signal aborts.
      getToken: (signal) =>
        new Promise<string>((_, reject) => {
          signal.addEventListener("abort", () => reject(signal.reason));
        }),
    });
    const heard = recordStatuses(client);

    client.on("status", ({ status }) => {
      if (status === "connecting") {
        void client.disconnect();
      }
    });

    await expect(client.connect()).rejects.toMatchObject({ name: "AbortError" });
    await sleep(20);

    expect(heard).toEqual(["idle → connecting", "connecting → idle"]);
    expect(client.status).toBe("idle");
    expect(server.connectionHistory).toHaveLength(0);
  });
});

describe("presences", () => {
  /** Two clients of different users, in one channel: Alice's own presence, and what Bob sees of hers. */
  const aliceAndBob = async (): Promise<{
    alice: Client;
    own: Own;
    bobSees: () => [string, unknown][];
    bobOthers: Others;
  }> => {
    const bobToken = await signToken(signingKey, "sdk-tests", "bob");
    const alice = createClient(DEFAULT_CLIENT_OPTIONS);
    const bob = createClient({ ...DEFAULT_CLIENT_OPTIONS, getToken: async () => bobToken });
    const aliceCanvas = alice.channels.join("canvas:42");
    const bobCanvas = bob.channels.join("canvas:42");

    // Connected one after the other, so Alice's connection is the proxy's first.
    await alice.connect();
    await expect.poll(() => aliceCanvas.id).not.toBeNull();
    await bob.connect();
    await expect.poll(() => bobCanvas.id).not.toBeNull();

    return {
      alice,
      own: aliceCanvas.presences.own,
      bobSees: () =>
        [...bobCanvas.presences.others.byConnection.values()].map(({ userId, payload }) => [
          userId,
          payload,
        ]),
      bobOthers: bobCanvas.presences.others,
    };
  };

  test("presence one client writes reaches another, then its patch", async () => {
    const { own, bobSees } = await aliceAndBob();

    own.set({ x: 1 });

    await expect.poll(bobSees).toEqual([["alice", { x: 1 }]]);

    own.patch({ y: 2 });

    await expect.poll(bobSees).toEqual([["alice", { x: 1, y: 2 }]]);
  });

  test("presence written before `connect()` reaches others once its channel is joined", async () => {
    const bobToken = await signToken(signingKey, "sdk-tests", "bob");
    const alice = createClient(DEFAULT_CLIENT_OPTIONS);
    const bob = createClient({ ...DEFAULT_CLIENT_OPTIONS, getToken: async () => bobToken });
    const bobCanvas = bob.channels.join("canvas:42");

    alice.channels.join("canvas:42").presences.own.set({ x: 1 });
    await bob.connect();
    await alice.connect();

    await expect
      .poll(() =>
        [...bobCanvas.presences.others.byConnection.values()].map(({ payload }) => payload),
      )
      .toEqual([{ x: 1 }]);
  });

  test("other client hears presence arrive, change and depart, with messages as they came", async () => {
    const bobToken = await signToken(signingKey, "sdk-tests", "bob");
    const alice = createClient(DEFAULT_CLIENT_OPTIONS);
    const bob = createClient({ ...DEFAULT_CLIENT_OPTIONS, getToken: async () => bobToken });
    const aliceCanvas = alice.channels.join("canvas:42");
    const bobCanvas = bob.channels.join("canvas:42");
    const heard: unknown[] = [];

    for (const name of ["arrived", "updated", "departed"] as const) {
      bobCanvas.presences.others.on(name, ({ presence, message }) =>
        heard.push([name, presence.userId, presence.payload, message?.type]),
      );
    }

    await bob.connect();
    await expect.poll(() => bobCanvas.id).not.toBeNull();
    await alice.connect();
    aliceCanvas.presences.own.set({ x: 1 });
    await expect.poll(() => heard).toHaveLength(1);
    aliceCanvas.presences.own.patch({ y: 2 });
    await expect.poll(() => heard).toHaveLength(2);
    aliceCanvas.leave();

    await expect
      .poll(() => heard)
      .toEqual([
        ["arrived", "alice", { x: 1 }, "presence_arrived"],
        ["updated", "alice", { x: 1, y: 2 }, "presence_patched"],
        ["departed", "alice", { x: 1, y: 2 }, "presence_departed"],
      ]);
  });

  test("presence departs from others once its owner leaves", async () => {
    const { alice, own, bobSees } = await aliceAndBob();

    own.set({ x: 1 });
    await expect.poll(bobSees).toEqual([["alice", { x: 1 }]]);
    alice.channels.join("canvas:42").leave();

    await expect.poll(bobSees).toEqual([]);
  });

  test("presence over service's ceiling is refused, and own presence goes back to what service holds", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);
    const channel = client.channels.join("canvas:42");
    const { own } = channel.presences;
    const heard: unknown[] = [];

    own.on("refused", ({ value, message }) => heard.push([value, message.code]));
    await client.connect();
    await expect.poll(() => channel.id).not.toBeNull();
    own.set({ x: 1 });
    // Over the stack's 4 KiB presence ceiling, within its 64 KiB message limit: refused, and the connection carries on.
    own.set({ pad: "x".repeat(8 * 1024) });

    await expect.poll(() => heard).toEqual([[{ x: 1 }, "limit_exceeded"]]);
    expect(own.value).toEqual({ x: 1 });
    expect(client.status).toBe("open");

    // The refusal moved the epoch on: a later write carries the new one.
    own.patch({ y: 2 });
    await expect
      .poll(() => server.connectionHistory[0]?.messages.at(-1))
      .toBe(
        JSON.stringify([
          { type: "presence_patch", channel: channel.id, payload: { y: 2 }, epoch: 1 },
        ]),
      );
  });

  test("presence too large for one message closes connection with 1009, and client stays closed", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);
    const channel = client.channels.join("canvas:42");

    await client.connect();
    await expect.poll(() => channel.id).not.toBeNull();
    // Over the service's 64 KiB message limit: the client sends it anyway, and the service refuses it.
    channel.presences.own.set({ pad: "x".repeat(70 * 1024) });

    await expect.poll(() => client.status).toBe("closed");
    expect(server.connectionHistory[0]?.closeCode).toBe(1009);
    expect(server.connectionHistory).toHaveLength(1);
  });

  test("presence comes back to others once its owner reconnects", async () => {
    const { own, bobSees, bobOthers } = await aliceAndBob();

    own.set({ x: 1 });
    await expect.poll(bobSees).toEqual([["alice", { x: 1 }]]);

    const [lost] = bobOthers.byConnection.keys();

    // Ends Alice's TCP connection without a close frame: she reconnects, and the service drops her presence.
    await server.drop(0);

    // Back from her new connection: the gap between the two can be shorter than a poll's interval.
    await expect
      .poll(
        () =>
          [...bobOthers.byConnection.values()].map(({ connId, payload }) => [
            connId === lost,
            payload,
          ]),
        { timeout: 5_000 },
      )
      .toEqual([[false, { x: 1 }]]);
  });
});

describe("token renewal", () => {
  // Fakes the timers the renewal waits on; the network, and the clock tokens are read with, stay real.
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  /** Past the latest moment a token issued now is renewed: 60% of its 30 minutes. */
  const RENEWAL_DUE_MS = 30 * 60 * 1000;

  /** The `auth` messages the client sent on its connection at `index`. */
  const auths = (index: number): unknown[] =>
    (server.connectionHistory[index]?.messages ?? [])
      .map((message) => JSON.parse(message))
      .filter((message) => message.type === "auth");

  test("open connection sends new token in `auth` before old one expires, and stays open", async () => {
    const tokens = [TOKEN, await signToken(signingKey, "sdk-tests", "alice")];
    let requests = 0;
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      getToken: async () => tokens[requests++] ?? TOKEN,
    });

    await client.connect();
    await vi.advanceTimersByTimeAsync(RENEWAL_DUE_MS);

    await expect.poll(() => auths(0)).toEqual(tokens.map((token) => ({ type: "auth", token })));

    // Accepted: once the answer is in, no try follows, and the connection stays the same.
    await sleep(50);
    await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);
    await sleep(50);

    expect(requests).toBe(2);
    expect(client.status).toBe("open");
    expect(server.connectionHistory).toHaveLength(1);
  });

  test("refused renewal is tried again with new token, on same connection", async () => {
    // A renewal for another user is refused: it may change permissions, never identity.
    const tokens = [TOKEN, await signToken(signingKey, "sdk-tests", "bob"), TOKEN];
    let requests = 0;
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      getToken: async () => tokens[requests++] ?? TOKEN,
    });

    await client.connect();
    await vi.advanceTimersByTimeAsync(RENEWAL_DUE_MS);
    await expect
      .poll(async () => {
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return auths(0);
      })
      .toEqual(tokens.map((token) => ({ type: "auth", token })));

    expect(client.status).toBe("open");
    expect(server.connectionHistory).toHaveLength(1);
  });

  test("renewal stops after `maxConnectAttempts` refused tries, and connection stays open", async () => {
    const bob = await signToken(signingKey, "sdk-tests", "bob");
    let requests = 0;
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      maxConnectAttempts: 2,
      getToken: async () => (requests++ === 0 ? TOKEN : bob),
    });

    await client.connect();
    await vi.advanceTimersByTimeAsync(RENEWAL_DUE_MS);
    await expect
      .poll(async () => {
        await vi.advanceTimersByTimeAsync(RECONNECT_CAP_MS);

        return auths(0).length;
      })
      .toBe(3);

    // Used up: once the last refusal is in, no try follows.
    await sleep(50);
    await vi.advanceTimersByTimeAsync(RENEWAL_DUE_MS);
    await sleep(50);

    expect(requests).toBe(3);
    expect(client.status).toBe("open");
    expect(server.connectionHistory).toHaveLength(1);
  });

  test("`disconnect()` stops renewal", async () => {
    let requests = 0;
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      getToken: async () => {
        requests += 1;

        return TOKEN;
      },
    });

    await client.connect();
    await client.disconnect();
    await vi.advanceTimersByTimeAsync(RENEWAL_DUE_MS);

    expect(requests).toBe(1);
  });

  test("connection closed during renewal ends it, with no further try", async () => {
    let requests = 0;
    let renewalToken: (token: string) => void = () => {};
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      // The renewal's token comes only once the test hands it over, as a `getToken` that ignores its signal.
      getToken: (): Promise<string> => {
        requests += 1;

        return requests === 1
          ? Promise.resolve(TOKEN)
          : new Promise((resolve) => {
              renewalToken = resolve;
            });
      },
    });

    await client.connect();
    await vi.advanceTimersByTimeAsync(RENEWAL_DUE_MS);
    await expect.poll(() => requests).toBe(2);
    server.connectionHistory[0]?.ws.close(1000);
    await expect.poll(() => client.status).toBe("closed");
    renewalToken(TOKEN);
    await vi.advanceTimersByTimeAsync(RENEWAL_DUE_MS);

    expect(requests).toBe(2);
    expect(auths(0)).toHaveLength(1);
  });

  test("connection closed by server renews nothing", async () => {
    let requests = 0;
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      getToken: async () => {
        requests += 1;

        return TOKEN;
      },
    });

    await client.connect();
    server.connectionHistory[0]?.ws.close(1000);
    await expect.poll(() => client.status).toBe("closed");
    await vi.advanceTimersByTimeAsync(RENEWAL_DUE_MS);

    expect(requests).toBe(1);
  });
});

describe("outbox", () => {
  test("server answers every message of batch, in order", async () => {
    const outbox = new Outbox();
    outbox.push({ channel: "canvas:水", type: "join" });
    outbox.push({ type: "join", channel: "canvas:2" });

    const socket = new WebSocket(server.url);
    const replies: unknown[] = [];
    socket.addEventListener("message", (event: MessageEvent<string>) => {
      replies.push(JSON.parse(event.data));
    });

    try {
      await once(socket, "open");
      socket.send(JSON.stringify({ type: "auth", token: TOKEN }));
      await expect.poll(() => replies).toEqual([{ type: "auth_success" }]);

      outbox.resume((batch) => {
        socket.send(batch);

        return true;
      });

      await expect
        .poll(() => replies)
        .toEqual([
          { type: "auth_success" },
          { type: "joined", channel: "canvas:水", as: expect.any(String) },
          { type: "joined", channel: "canvas:2", as: expect.any(String) },
        ]);

      outbox.push({ type: "join", channel: "canvas:3" });

      await expect
        .poll(() => replies[3])
        .toEqual({
          type: "joined",
          channel: "canvas:3",
          as: expect.any(String),
        });

      expect(server.connectionHistory[0]?.messages).toHaveLength(3);
    } finally {
      socket.close();
    }
  });

  test.each([
    ["batchWaitMs", { batchWaitMs: 0 }],
    ["maxBatchWaitMs", { maxBatchWaitMs: -1 }],
    ["maxMessageBytes", { maxMessageBytes: Number.NaN }],
    ["batchWaitMs over maxBatchWaitMs", { batchWaitMs: 100, maxBatchWaitMs: 50 }],
  ])("`createClient()` refuses %s that can't work", (_, options) => {
    expect(() => createClient({ ...DEFAULT_CLIENT_OPTIONS, ...options })).toThrow(TypeError);
  });
});

describe("closing", () => {
  test("`disconnect()` on idle client resolves and changes nothing", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    expect(client.status).toBe("idle");

    await client.disconnect();

    expect(client.status).toBe("idle");
  });

  test("`disconnect()` while waiting for token aborts token request and leaves client `idle`", async () => {
    let tokenSignal: AbortSignal | undefined;
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      // Settles only through its signal, as `fetch` does while a response is on its way.
      getToken: (signal) => {
        tokenSignal = signal;

        return new Promise<string>((_resolve, reject) => {
          signal.addEventListener("abort", () => reject(signal.reason), { once: true });
        });
      },
    });

    const connectingPromise = client.connect();
    await client.disconnect();

    expect(client.status).toBe("idle");
    expect(tokenSignal?.aborted).toBe(true);
    await expect(connectingPromise).rejects.toMatchObject({ name: "AbortError" });
    expect(server.connectionHistory).toHaveLength(0);
  });

  test("token arriving after `disconnect()` opens no connection", async () => {
    let releaseToken: () => void = () => {};
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      // Ignores its signal: the token arrives whatever happens.
      getToken: () =>
        new Promise<string>((resolve) => {
          releaseToken = () => resolve(TOKEN);
        }),
    });
    const connectingPromise = client.connect();

    await client.disconnect();
    releaseToken();

    await expect(connectingPromise).rejects.toMatchObject({ name: "AbortError" });
    expect(client.status).toBe("idle");
    expect(server.connectionHistory).toHaveLength(0);
  });

  test("`disconnect()` during handshake abandons it and leaves client `idle`", async () => {
    let releaseToken: () => void = () => {};
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      getToken: () =>
        new Promise<string>((resolve) => {
          releaseToken = () => resolve(TOKEN);
        }),
    });
    const connectingPromise = client.connect();

    releaseToken();

    // Lets the client take the token and create its socket.
    // The handshake needs the network, so it is still under way afterwards.
    for (let turn = 0; turn < 10; turn++) {
      await Promise.resolve();
    }

    await client.disconnect();

    expect(client.status).toBe("idle");
    await expect(connectingPromise).rejects.toMatchObject({ name: "AbortError" });

    // Whether or not the server got as far as accepting it, no connection is left open.
    await expect
      .poll(() => server.connectionHistory.filter(({ closeCode }) => closeCode === null))
      .toHaveLength(0);
    expect(client.status).toBe("idle");
  });

  test("abandoned attempt doesn't interfere with `connect()` called right after it", async () => {
    const releaseToken: (() => void)[] = [];
    const client = createClient({
      ...DEFAULT_CLIENT_OPTIONS,
      getToken: (signal) =>
        new Promise<string>((resolve, reject) => {
          releaseToken.push(() => resolve(TOKEN));
          signal.addEventListener("abort", () => reject(signal.reason), { once: true });
        }),
    });
    const abandonedPromise = client.connect();

    void client.disconnect();

    const connectingPromise = client.connect();

    // The abandoned attempt settles while the new one still waits for its token.
    await expect(abandonedPromise).rejects.toMatchObject({ name: "AbortError" });
    expect(client.status).toBe("connecting");
    expect(client.connect()).toBe(connectingPromise);

    releaseToken[1]?.();
    await connectingPromise;

    expect(client.status).toBe("open");
    expect(server.connectionHistory).toHaveLength(1);
  });

  test("`disconnect()` on closed client resolves and changes nothing", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();
    server.connectionHistory[0]?.ws.close(4003);
    await expect.poll(() => client.status).toBe("closed");
    await client.disconnect();

    expect(client.status).toBe("closed");
  });

  test("`disconnect()` closes connection with 1000 and waits for server's answer", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();

    const disconnected = client.disconnect();

    expect(client.status).toBe("disconnecting");

    await disconnected;

    // The server's `close` handler may run after the client's.
    await expect.poll(() => server.connectionHistory[0]?.closeCode).toBe(1000);
  });

  test("client is `idle`, not `closed`, after server answers close", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();
    await client.disconnect();

    // That helps us distinguish a connection that was closed by client and one that was closed by a server
    expect(client.status).toBe("idle");
  });

  test("repeated `disconnect()` doesn't create multiple attempts to close ws connection", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();

    const disconnected = client.disconnect();

    expect(client.disconnect()).toBe(disconnected);

    await disconnected;
  });

  test("`connect()` while disconnecting rejects and opens no connection", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();

    const disconnectingPromise = client.disconnect();

    expect(client.status).toBe("disconnecting");

    await expect(client.connect()).rejects.toThrow(
      "the client is disconnecting: connect once it is idle",
    );

    await disconnectingPromise;

    // Second `connect()` has never reached the server
    expect(server.connectionHistory).toHaveLength(1);
  });

  test("`connect()` after disconnect opens new connection", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();
    await client.disconnect();
    await client.connect();

    expect(client.status).toBe("open");
    expect(server.connectionHistory).toHaveLength(2);
  });
});

describe("server that never answers close", () => {
  beforeEach(() => {
    server.silent = true;
  });

  test("unanswered close resolves after timeout and leaves client `idle`", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();

    const startedAt = performance.now();

    await client.disconnect();

    expect(performance.now() - startedAt).toBeGreaterThanOrEqual(DISCONNECT_TIMEOUT_MS - 1);
    expect(client.status).toBe("idle");

    // The server never read the close, so the old connection is still up on its side.
    expect(server.connectionHistory[0]?.ws.readyState).toBe(WebSocket.OPEN);
  });

  test("unanswered close is waited for 5 seconds when no timeout is set", async () => {
    const { disconnectTimeoutMs: _, ...options } = DEFAULT_CLIENT_OPTIONS;

    // Fakes the disconnect timeout's timer; the network stays real.
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });

    try {
      const client = createClient(options);

      await client.connect();

      const disconnected = client.disconnect();

      await vi.advanceTimersByTimeAsync(4_999);
      expect(client.status).toBe("disconnecting");

      await vi.advanceTimersByTimeAsync(1);
      await disconnected;
      expect(client.status).toBe("idle");
    } finally {
      vi.useRealTimers();
    }
  });

  test("late close of old connection leaves new connection open", async () => {
    const client = createClient(DEFAULT_CLIENT_OPTIONS);

    await client.connect();
    await client.disconnect();
    await client.connect();

    expect(server.connectionHistory).toHaveLength(2);

    // The old connection ends only now, long after `disconnect` stopped waiting for it.
    await server.drop(0);
    // Gives the client's socket time to fire its `close`.
    await sleep(20);

    expect(client.status).toBe("open");
    await client.connect();
    expect(server.connectionHistory).toHaveLength(2);
  });
});
