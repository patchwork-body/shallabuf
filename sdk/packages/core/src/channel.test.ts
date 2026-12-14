import { describe, expect, test, vi } from "vitest";

import { ChannelRegistry } from "./channel";
import { Outbox } from "./outbox";
import type { ServerMessage } from "./protocol";
import { MAX_CHANNEL_NAME_BYTES } from "./protocol/limits";

/** A registry, and what its outbox sends once resumed: every message, parsed, oldest first. */
const registry = (): { channels: ChannelRegistry; sent: () => unknown[] } => {
  const outbox = new Outbox();
  const channels = new ChannelRegistry(outbox);

  const sent = (): unknown[] => {
    const messages: unknown[] = [];

    outbox.resume((batch) => {
      messages.push(...JSON.parse(batch));

      return true;
    });
    outbox.pause();

    return messages;
  };

  return { channels, sent };
};

const ID = "T0nMGF0mGukMGIjoa3GBYQ";
const ALICE = { userId: "alice", connId: "conn-1" };

const join = (channel: string): unknown => ({ type: "join", channel });
const leave = (channel = ID): unknown => ({ type: "leave", channel });
const set = (payload: object, epoch = 0): unknown => ({
  type: "presence_set",
  channel: ID,
  payload,
  epoch,
});
const patch = (payload: object, epoch = 0): unknown => ({
  type: "presence_patch",
  channel: ID,
  payload,
  epoch,
});

const joined = (channel: string, as = ID): ServerMessage => ({ type: "joined", channel, as });
const left = (channel = ID): ServerMessage => ({ type: "left", channel });
const arrived = (payload: Record<string, unknown>, from = ALICE): ServerMessage => ({
  type: "presence_arrived",
  channel: ID,
  from,
  payload,
});
const refused = (channel: string): ServerMessage => ({
  type: "join_refused",
  channel,
  code: "limit_exceeded",
  message: "the channel is full",
});
const presenceRefused = (
  epoch: number,
  presence: Record<string, unknown> | null,
): ServerMessage => ({
  type: "presence_refused",
  channel: ID,
  code: "limit_exceeded",
  message: "over the limit",
  epoch,
  presence,
});

const names = (channels: ChannelRegistry): string[] =>
  [...channels.values()].map(({ name }) => name);

describe("registry", () => {
  test("joining adds channel and pushes `join`", () => {
    const { channels, sent } = registry();

    const channel = channels.join("canvas:42");

    expect(channel.name).toBe("canvas:42");
    expect([...channels.values()]).toEqual([channel]);
    expect(sent()).toEqual([join("canvas:42")]);
  });

  test("joining same name again returns same channel and pushes nothing", () => {
    const { channels, sent } = registry();

    const channel = channels.join("canvas:42");

    expect(channels.join("canvas:42")).toBe(channel);
    expect(sent()).toEqual([join("canvas:42")]);
  });

  test("channels are listed in order they were joined", () => {
    const { channels } = registry();

    channels.join("canvas:2");
    channels.join("canvas:1");
    channels.join("canvas:3");

    expect(names(channels)).toEqual(["canvas:2", "canvas:1", "canvas:3"]);
  });

  test.each([
    ["empty", ""],
    ["over limit", "x".repeat(MAX_CHANNEL_NAME_BYTES + 1)],
    // two bytes of UTF-8 each: within the limit in characters, over it in bytes
    ["over limit in bytes of UTF-8", "é".repeat(MAX_CHANNEL_NAME_BYTES / 2 + 1)],
  ])("%s name is refused, and neither added nor pushed", (_, name) => {
    const { channels, sent } = registry();

    expect(() => channels.join(name)).toThrow(TypeError);
    expect([...channels.values()]).toEqual([]);
    expect(sent()).toEqual([]);
  });

  test("name at limit in bytes of UTF-8 is joined", () => {
    const { channels, sent } = registry();
    const name = "é".repeat(MAX_CHANNEL_NAME_BYTES / 2);

    channels.join(name);

    expect(sent()).toEqual([join(name)]);
  });

  test("clearing forgets channels, and joining again makes new one", () => {
    const { channels } = registry();

    const channel = channels.join("canvas:42");

    channels.clear();

    expect([...channels.values()]).toEqual([]);
    expect(channels.join("canvas:42")).not.toBe(channel);
  });

  test("clearing stops each channel's own presence: later writes to it aren't sent", () => {
    const { channels, sent } = registry();
    const { own } = channels.join("canvas:42").presences;

    channels.route(joined("canvas:42"));
    sent();
    channels.clear();
    own.set({ x: 1 });

    expect(sent()).toEqual([]);
  });

  test("clearing departs each channel's others, without message", () => {
    const { channels } = registry();
    const { others } = channels.join("canvas:42").presences;
    const heard: unknown[] = [];

    channels.route(joined("canvas:42"));
    channels.route(arrived({ x: 1 }));
    others.on("departed", ({ message }) => heard.push(message));
    channels.clear();

    expect(heard).toEqual([null]);
    expect(others.byConnection.size).toBe(0);
  });

  test("cleared channel is left: its `leave()` pushes nothing", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    channels.route(joined("canvas:42"));
    sent();
    channels.clear();
    channel.leave();

    expect(sent()).toEqual([]);
    expect(channel.id).toBeNull();
  });

  test("clearing forgets ids: messages for one don't reach new channel of same name", () => {
    const { channels } = registry();

    channels.join("canvas:42");
    channels.route(joined("canvas:42"));
    channels.clear();

    const again = channels.join("canvas:42");

    // Not joined yet, so nothing names it by an id: a message for the old one is ignored.
    channels.route(arrived({ x: 1 }));

    expect(again.presences.others.byConnection.size).toBe(0);
  });

  test("rejoining pushes `join` for every channel, in order they were joined", () => {
    const { channels, sent } = registry();

    channels.join("canvas:2");
    channels.join("canvas:1");
    channels.route(joined("canvas:2"));
    sent();
    channels.rejoin();

    expect(sent()).toEqual([join("canvas:2"), join("canvas:1")]);
  });

  test("`join_refused` removes channel, and no later connection joins it", () => {
    const { channels, sent } = registry();

    channels.join("canvas:1");
    channels.join("canvas:2");
    sent();
    channels.route(refused("canvas:1"));
    channels.rejoin();

    expect(names(channels)).toEqual(["canvas:2"]);
    expect(sent()).toEqual([join("canvas:2")]);
  });

  test("`join_refused` is heard by its channel, with refusal as it came", () => {
    const { channels } = registry();
    const channel = channels.join("canvas:42");
    const heard: unknown[] = [];
    const message = refused("canvas:42");

    channel.on("refused", (event) => heard.push(event));
    channels.join("canvas:1").on("refused", (event) => heard.push(event));
    channels.route(message);

    expect(heard).toEqual([{ message }]);
  });

  test("listener joining refused name again gets new channel, which pushes `join`", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");
    let again: unknown;

    channel.on("refused", () => {
      again = channels.join("canvas:42");
    });
    sent();
    channels.route(refused("canvas:42"));

    expect(again).not.toBe(channel);
    expect(names(channels)).toEqual(["canvas:42"]);
    expect(sent()).toEqual([join("canvas:42")]);
  });

  test("messages about no channel, or one registry doesn't have, change nothing", () => {
    const { channels, sent } = registry();

    const channel = channels.join("canvas:42");

    sent();
    channels.route({ type: "auth_success" });
    channels.route({ type: "auth_pending" });
    channels.route({ type: "auth_error", code: 4003 });
    channels.route(joined("canvas:1"));
    // `joined` hasn't named the channel by its id yet
    channels.route(arrived({ x: 1 }));
    channels.route(left());
    channels.route({ type: "not_a_member", channel: ID });

    expect([...channels.values()]).toEqual([channel]);
    expect(channel.id).toBeNull();
    expect(channel.presences.others.byConnection.size).toBe(0);
    expect(sent()).toEqual([]);
  });

  test("presence of channel refused after `joined` is ignored", () => {
    const { channels } = registry();

    channels.join("canvas:42");
    channels.route(joined("canvas:42"));
    channels.route(refused("canvas:42"));

    expect(() => channels.route(arrived({ x: 1 }))).not.toThrow();
  });
});

describe("joining and leaving", () => {
  test("channel has no id until `joined`, and none once it's left", () => {
    const { channels } = registry();
    const channel = channels.join("canvas:42");

    expect(channel.id).toBeNull();

    channels.route(joined("canvas:42"));

    expect(channel.id).toBe(ID);

    channel.leave();
    channels.route(left());

    expect(channel.id).toBeNull();
  });

  test("`joined` for channel already joined changes nothing", () => {
    const { channels, sent } = registry();
    const { own } = channels.join("canvas:42").presences;

    channels.route(joined("canvas:42"));
    own.set({ x: 1 });
    sent();
    channels.route(joined("canvas:42"));

    expect(sent()).toEqual([]);
  });

  test("`left` for channel not leaving changes nothing", () => {
    const { channels } = registry();
    const channel = channels.join("canvas:42");

    channels.route(joined("canvas:42"));
    channels.route(arrived({ x: 1 }));
    channels.route(left());

    expect(channel.id).toBe(ID);
    expect(channel.presences.others.byConnection.size).toBe(1);
  });

  test("`leave()` on joined channel pushes `leave` with its id", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    channels.route(joined("canvas:42"));
    sent();
    channel.leave();

    expect(sent()).toEqual([leave()]);
  });

  test("`left` is heard by channel with message as it came, and drops it", () => {
    const { channels } = registry();
    const channel = channels.join("canvas:42");
    const heard: unknown[] = [];
    const message = left();

    channel.on("left", (event) => heard.push(event));
    channels.route(joined("canvas:42"));
    channel.leave();
    channels.route(message);

    expect(heard).toEqual([{ message }]);
    expect([...channels.values()]).toEqual([]);
  });

  test("joining left name again makes new channel, which pushes `join`", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    channels.route(joined("canvas:42"));
    channel.leave();
    channels.route(left());
    sent();

    expect(channels.join("canvas:42")).not.toBe(channel);
    expect(sent()).toEqual([join("canvas:42")]);
  });

  test("listener joining name again on `left` gets new channel", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");
    let again: unknown;

    channel.on("left", () => {
      again = channels.join("canvas:42");
    });
    channels.route(joined("canvas:42"));
    channel.leave();
    sent();
    channels.route(left());

    expect(again).not.toBe(channel);
    expect(sent()).toEqual([join("canvas:42")]);
  });

  test("left channel's id is forgotten: its messages don't reach new channel of same name", () => {
    const { channels } = registry();
    const channel = channels.join("canvas:42");

    channels.route(joined("canvas:42"));
    channel.leave();
    channels.route(left());

    const again = channels.join("canvas:42");

    // Not joined yet, so nothing names it by an id: a message for the old one is ignored.
    channels.route(arrived({ x: 1 }));

    expect(again.presences.others.byConnection.size).toBe(0);
  });

  test("`left` with `join()` waiting is not heard, and keeps channel", () => {
    const { channels } = registry();
    const channel = channels.join("canvas:42");
    const heard = vi.fn();

    channel.on("left", heard);
    channels.route(joined("canvas:42"));
    channel.leave();
    channels.join("canvas:42");
    channels.route(left());

    expect(heard).not.toHaveBeenCalled();
    expect([...channels.values()]).toEqual([channel]);
  });

  test("`leave()` before `joined` waits for it, then pushes `leave`", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    channel.leave();

    expect(sent()).toEqual([join("canvas:42")]);

    channels.route(joined("canvas:42"));

    expect(sent()).toEqual([leave()]);
  });

  test("joining again before `joined` calls off `leave()`, and nothing more is pushed", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    channel.leave();
    channels.join("canvas:42");
    channels.route(joined("canvas:42"));

    expect(sent()).toEqual([join("canvas:42")]);
  });

  test("joining while leaving waits for `left`, then pushes `join`", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    channels.route(joined("canvas:42"));
    channel.leave();
    channels.join("canvas:42");

    expect(sent()).toEqual([join("canvas:42"), leave()]);

    channels.route(left());

    expect(sent()).toEqual([join("canvas:42")]);
  });

  test("leaving again before `left` calls off `join()`, and nothing follows `left`", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    channels.route(joined("canvas:42"));
    channel.leave();
    channels.join("canvas:42");
    channel.leave();
    sent();
    channels.route(left());

    expect(sent()).toEqual([]);
  });

  test("`leave()` on channel leaving or left pushes nothing", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    channels.route(joined("canvas:42"));
    channel.leave();
    channel.leave();

    expect(sent()).toEqual([join("canvas:42"), leave()]);

    channels.route(left());
    channel.leave();

    expect(sent()).toEqual([]);
  });

  test.each([
    ["being left", "leaving"],
    ["whose `leave()` waits for `joined`", "waiting"],
  ])("rejoining leaves channel %s, and pushes no `join` for it", (_, how) => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    if (how === "leaving") {
      channels.route(joined("canvas:42"));
    }

    const heard: unknown[] = [];

    channel.on("left", (event) => heard.push(event));
    channel.leave();
    sent();
    channels.rejoin();

    expect(sent()).toEqual([]);
    // The connection ended: there's no `left` to carry.
    expect(heard).toEqual([{ message: null }]);
    expect([...channels.values()]).toEqual([]);
  });

  test("rejoining pushes `join` for channel being left with `join()` waiting", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    channels.route(joined("canvas:42"));
    channel.leave();
    channels.join("canvas:42");
    sent();
    channels.rejoin();

    expect(sent()).toEqual([join("canvas:42")]);
  });
});

describe("others", () => {
  test("presences arrive, change and depart through channel's id", () => {
    const { channels } = registry();
    const { others } = channels.join("canvas:42").presences;

    channels.route(joined("canvas:42"));
    channels.route(arrived({ x: 1, y: 1 }));
    channels.route({ type: "presence_patched", channel: ID, from: ALICE, payload: { x: 2 } });

    expect(others.byConnection.get(ALICE.connId)).toEqual({ ...ALICE, payload: { x: 2, y: 1 } });

    channels.route({ type: "presence_departed", channel: ID, from: ALICE });

    expect(others.byConnection.size).toBe(0);
  });

  test("presences stay while leaving, and are cleared once channel is left", () => {
    const { channels } = registry();
    const channel = channels.join("canvas:42");

    channels.route(joined("canvas:42"));
    channels.route(arrived({ x: 1 }));
    channel.leave();

    expect(channel.presences.others.byConnection.size).toBe(1);

    channels.route(left());

    expect(channel.presences.others.byConnection.size).toBe(0);
  });

  test("events follow server's messages, and clearing departs what's left", () => {
    const { channels } = registry();
    const channel = channels.join("canvas:42");
    const events: [string, string | undefined][] = [];

    for (const name of ["arrived", "updated", "departed"] as const) {
      channel.presences.others.on(name, ({ message }) => events.push([name, message?.type]));
    }

    channels.route(joined("canvas:42"));
    channels.route(arrived({ x: 1 }));
    channels.route({ type: "presence_patched", channel: ID, from: ALICE, payload: { x: 2 } });
    channels.route({ type: "presence_departed", channel: ID, from: ALICE });
    channels.route(arrived({ x: 3 }));
    channel.leave();
    channels.route(left());

    expect(events).toEqual([
      ["arrived", "presence_arrived"],
      ["updated", "presence_patched"],
      ["departed", "presence_departed"],
      ["arrived", "presence_arrived"],
      // the connection left: the presence departs without a message of its own
      ["departed", undefined],
    ]);
  });

  test("presences are cleared on rejoining", () => {
    const { channels } = registry();
    const { others } = channels.join("canvas:42").presences;

    channels.route(joined("canvas:42"));
    channels.route(arrived({ x: 1 }));
    channels.rejoin();

    expect(others.byConnection.size).toBe(0);
  });
});

describe("own", () => {
  test("writes before `joined` go out whole, as one `presence_set` at epoch 0", () => {
    const { channels, sent } = registry();
    const { own } = channels.join("canvas:42").presences;

    own.set({ x: 1, y: 1 });
    own.patch({ x: 2, y: null });

    expect(own.value).toEqual({ x: 2 });
    expect(sent()).toEqual([join("canvas:42")]);

    channels.route(joined("canvas:42"));

    expect(sent()).toEqual([set({ x: 2 })]);
  });

  test("joined channel sends each write at once", () => {
    const { channels, sent } = registry();
    const { own } = channels.join("canvas:42").presences;

    channels.route(joined("canvas:42"));
    own.set({ x: 1 });
    own.patch({ y: 1 });

    expect(own.value).toEqual({ x: 1, y: 1 });
    expect(sent()).toEqual([join("canvas:42"), set({ x: 1 }), patch({ y: 1 })]);
  });

  test("joined channel without writes sends no presence", () => {
    const { channels, sent } = registry();

    channels.join("canvas:42");
    channels.route(joined("canvas:42"));

    expect(sent()).toEqual([join("canvas:42")]);
  });

  test("joining channel already joined sends its presence no second time", () => {
    const { channels, sent } = registry();
    const { own } = channels.join("canvas:42").presences;

    channels.route(joined("canvas:42"));
    own.set({ x: 1 });
    sent();
    channels.join("canvas:42");

    expect(sent()).toEqual([]);
  });

  test("writes while leaving aren't sent", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    channels.route(joined("canvas:42"));
    channel.leave();
    channel.presences.own.set({ x: 1 });

    expect(sent()).toEqual([join("canvas:42"), leave()]);
  });

  test("`leave()` waiting for `joined` goes out without presence before it", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    channel.presences.own.set({ x: 1 });
    channel.leave();
    channels.route(joined("canvas:42"));

    expect(sent()).toEqual([join("canvas:42"), leave()]);
  });

  test("presence is sent again, at epoch 0, once channel is joined on next connection", () => {
    const { channels, sent } = registry();
    const { own } = channels.join("canvas:42").presences;

    channels.route(joined("canvas:42"));
    own.set({ x: 1 });
    channels.route(presenceRefused(1, { x: 1 }));
    sent();
    channels.rejoin();
    own.patch({ y: 1 });
    channels.route(joined("canvas:42"));
    own.patch({ z: 1 });

    // The new connection's epoch starts over, whatever refusals the last one had.
    expect(sent()).toEqual([join("canvas:42"), set({ x: 1, y: 1 }), patch({ z: 1 })]);
  });

  test("refusal's epoch and presence are adopted, and later writes carry that epoch", () => {
    const { channels, sent } = registry();
    const { own } = channels.join("canvas:42").presences;

    channels.route(joined("canvas:42"));
    own.set({ x: 1 });
    own.patch({ pad: "x".repeat(10) });
    sent();
    channels.route(presenceRefused(1, { x: 1 }));

    expect(own.value).toEqual({ x: 1 });

    own.patch({ x: 2 });

    expect(sent()).toEqual([patch({ x: 2 }, 1)]);
  });

  test("refusal reaches own presence's listeners through channel's id", () => {
    const { channels } = registry();
    const { own } = channels.join("canvas:42").presences;
    const heard: unknown[] = [];

    own.on("refused", ({ value, message }) => heard.push([value, message.code]));
    channels.route(joined("canvas:42"));
    own.set({ pad: "x".repeat(10) });
    channels.route(presenceRefused(1, { x: 1 }));

    expect(heard).toEqual([[{ x: 1 }, "limit_exceeded"]]);
  });

  test("refusal without presence leaves none", () => {
    const { channels } = registry();
    const { own } = channels.join("canvas:42").presences;

    channels.route(joined("canvas:42"));
    own.set({ pad: "x".repeat(10) });
    channels.route(presenceRefused(1, null));

    expect(own.value).toBeNull();
  });

  test("`not_a_member` joins channel again, and sends presence once joined", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    channels.route(joined("canvas:42"));
    channels.route(arrived({ x: 1 }));
    channel.presences.own.set({ y: 1 });
    sent();
    channels.route({ type: "not_a_member", channel: ID });

    expect(channel.presences.others.byConnection.size).toBe(0);
    expect(sent()).toEqual([join("canvas:42")]);

    channels.route(joined("canvas:42"));

    expect(sent()).toEqual([set({ y: 1 })]);
  });

  test("`not_a_member` while leaving changes nothing", () => {
    const { channels, sent } = registry();
    const channel = channels.join("canvas:42");

    channels.route(joined("canvas:42"));
    channel.leave();
    sent();
    channels.route({ type: "not_a_member", channel: ID });

    expect(sent()).toEqual([]);
  });
});
