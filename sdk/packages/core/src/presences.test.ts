import { describe, expect, test, vi } from "vitest";

import { OtherPresences, OwnPresence, type Presence, type PresenceWrite } from "./presences";
import type { ServerMessage } from "./protocol";

const ID = "T0nMGF0mGukMGIjoa3GBYQ";

const presence = (userId: string, connId: string, payload = {}): Presence => ({
  userId,
  connId,
  payload,
});

const arrived = (userId: string, connId: string, payload = {}) =>
  ({
    type: "presence_arrived",
    channel: ID,
    from: { userId, connId },
    payload,
  }) satisfies ServerMessage;
const patched = (userId: string, connId: string, payload: Record<string, unknown>) =>
  ({
    type: "presence_patched",
    channel: ID,
    from: { userId, connId },
    payload,
  }) satisfies ServerMessage;
const departed = (userId: string, connId: string) =>
  ({ type: "presence_departed", channel: ID, from: { userId, connId } }) satisfies ServerMessage;

/** Every event `others` emits, in order, as `[name, payload]`. */
const recordEvents = (others: OtherPresences): [string, unknown][] => {
  const events: [string, unknown][] = [];

  for (const name of ["arrived", "updated", "departed"] as const) {
    others.on(name, (event) => events.push([name, event]));
  }

  return events;
};

describe("byConnection", () => {
  test("arrived presence is found by its connection", () => {
    const others = new OtherPresences();
    const alice = presence("alice", "conn-1", { x: 1 });

    others.arrived(arrived("alice", "conn-1", { x: 1 }));

    expect(others.byConnection).toEqual(new Map([["conn-1", alice]]));
  });

  test("presence arriving again for same connection replaces it", () => {
    const others = new OtherPresences();
    const moved = presence("alice", "conn-1", { x: 2 });

    others.arrived(arrived("alice", "conn-1", { x: 1 }));
    others.arrived(arrived("alice", "conn-1", { x: 2 }));

    expect(others.byConnection).toEqual(new Map([["conn-1", moved]]));
  });

  test("patch merges into presence held", () => {
    const others = new OtherPresences();
    const result = presence("alice", "conn-1", { x: 2 });

    others.arrived(arrived("alice", "conn-1", { x: 1, y: 1 }));
    others.patched(patched("alice", "conn-1", { x: 2, y: null }));

    expect(others.byConnection).toEqual(new Map([["conn-1", result]]));
  });

  test("departed presence is gone, and other connections of its user stay", () => {
    const others = new OtherPresences();
    const phone = presence("alice", "conn-2");

    others.arrived(arrived("alice", "conn-1"));
    others.arrived(arrived("alice", "conn-2"));
    others.departed(departed("alice", "conn-1"));

    expect(others.byConnection).toEqual(new Map([["conn-2", phone]]));

    others.departed(departed("alice", "conn-2"));

    expect(others.byConnection.size).toBe(0);
  });

  test("clearing drops every presence", () => {
    const others = new OtherPresences();

    others.arrived(arrived("alice", "conn-1"));
    others.clear();

    expect(others.byConnection.size).toBe(0);
  });
});

describe("events", () => {
  test("presence new to connection arrives, with message as it came", () => {
    const others = new OtherPresences();
    const events = recordEvents(others);
    const message = arrived("alice", "conn-1", { x: 1 });

    others.arrived(message);

    expect(events).toEqual([
      ["arrived", { presence: presence("alice", "conn-1", { x: 1 }), message }],
    ]);
  });

  test("presence arriving again for same connection is updated, not arrived", () => {
    const others = new OtherPresences();
    const message = arrived("alice", "conn-1", { x: 2 });

    others.arrived(arrived("alice", "conn-1", { x: 1 }));

    const events = recordEvents(others);

    others.arrived(message);

    expect(events).toEqual([
      ["updated", { presence: presence("alice", "conn-1", { x: 2 }), message }],
    ]);
  });

  test("patch is updated with presence after it and patch as it came", () => {
    const others = new OtherPresences();
    const message = patched("alice", "conn-1", { x: 2, y: null });

    others.arrived(arrived("alice", "conn-1", { x: 1, y: 1 }));

    const events = recordEvents(others);

    others.patched(message);

    expect(events).toEqual([
      ["updated", { presence: presence("alice", "conn-1", { x: 2 }), message }],
    ]);
  });

  test("departure carries presence as it last was", () => {
    const others = new OtherPresences();
    const message = departed("alice", "conn-1");

    others.arrived(arrived("alice", "conn-1", { x: 1 }));

    const events = recordEvents(others);

    others.departed(message);

    expect(events).toEqual([
      ["departed", { presence: presence("alice", "conn-1", { x: 1 }), message }],
    ]);
  });

  test("patch or departure of presence not held changes nothing and emits nothing", () => {
    const others = new OtherPresences();
    const alice = presence("alice", "conn-1");
    const events = recordEvents(others);

    others.arrived(arrived("alice", "conn-1"));
    events.length = 0;
    others.patched(patched("bob", "conn-2", { x: 2 }));
    others.departed(departed("bob", "conn-2"));

    expect(events).toEqual([]);
    expect(others.byConnection).toEqual(new Map([["conn-1", alice]]));
  });

  test("clearing departs every presence without message, once map is empty", () => {
    const others = new OtherPresences();
    const sizes: number[] = [];

    others.arrived(arrived("alice", "conn-1", { x: 1 }));
    others.arrived(arrived("bob", "conn-2", { y: 1 }));

    const events = recordEvents(others);

    others.on("departed", () => sizes.push(others.byConnection.size));
    others.clear();

    expect(events).toEqual([
      ["departed", { presence: presence("alice", "conn-1", { x: 1 }), message: null }],
      ["departed", { presence: presence("bob", "conn-2", { y: 1 }), message: null }],
    ]);
    expect(sizes).toEqual([0, 0]);
  });

  test("listener reads map already up to date", () => {
    const others = new OtherPresences();
    const seen: (Presence | undefined)[] = [];

    others.on("arrived", ({ presence: { connId } }) => seen.push(others.byConnection.get(connId)));
    others.arrived(arrived("alice", "conn-1", { x: 1 }));

    expect(seen).toEqual([presence("alice", "conn-1", { x: 1 })]);
  });

  test("stopped listener is called no more, and others still are", () => {
    const others = new OtherPresences();
    const stopped = vi.fn();
    const kept = vi.fn();

    const stop = others.on("arrived", stopped);

    others.on("arrived", kept);
    stop();
    others.arrived(arrived("alice", "conn-1"));

    expect(stopped).not.toHaveBeenCalled();
    expect(kept).toHaveBeenCalledOnce();
  });

  test("listener that throws doesn't stop others, and its error is reported", async () => {
    const others = new OtherPresences();
    const reported: unknown[] = [];
    const after = vi.fn();
    const error = new Error("listener bug");
    // Node reports a listener's error as `uncaughtException`; caught here, it ends no test.
    const onUncaught = (caught: unknown): void => {
      reported.push(caught);
    };

    process.on("uncaughtException", onUncaught);
    others.on("arrived", () => {
      throw error;
    });
    others.on("arrived", after);
    others.arrived(arrived("alice", "conn-1"));

    expect(after).toHaveBeenCalledOnce();
    expect(others.byConnection.size).toBe(1);

    // The report comes after the dispatch has returned.
    await new Promise((resolve) => setTimeout(resolve, 0));
    process.off("uncaughtException", onUncaught);

    expect(reported).toEqual([error]);
  });
});

describe("own", () => {
  const refusal = (presence: Record<string, unknown> | null) =>
    ({
      type: "presence_refused",
      channel: ID,
      code: "limit_exceeded",
      message: "over the limit",
      epoch: 1,
      presence,
    }) satisfies ServerMessage;

  test("refusal is heard with value service holds and refusal as it came", () => {
    const own = new OwnPresence();
    const heard: unknown[] = [];
    const message = refusal({ x: 1 });

    own.on("refused", (event) => heard.push(event));
    own.set({ x: 1, pad: "x".repeat(10) });
    own.refused(message);

    expect(heard).toEqual([{ value: { x: 1 }, message }]);
  });

  test("listener reads value already adopted", () => {
    const own = new OwnPresence();
    const seen: unknown[] = [];

    own.on("refused", () => seen.push(own.value));
    own.set({ pad: "x".repeat(10) });
    own.refused(refusal(null));

    expect(seen).toEqual([null]);
  });

  test("stopped listener hears no refusal", () => {
    const own = new OwnPresence();
    const listener = vi.fn();

    own.on("refused", listener)();
    own.refused(refusal({ x: 1 }));

    expect(listener).not.toHaveBeenCalled();
  });
  test("resuming own presence while it sends sends nothing more", () => {
    const own = new OwnPresence();
    const writes: PresenceWrite[] = [];

    own.set({ x: 1 });
    own.resume((write) => writes.push(write));
    own.resume((write) => writes.push(write));

    expect(writes).toEqual([{ type: "presence_set", payload: { x: 1 }, epoch: 0 }]);
  });
});
