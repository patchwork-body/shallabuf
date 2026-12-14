import { afterEach, beforeEach, expect, test, vi } from "vitest";

import { Outbox } from "./outbox";
import type { ClientMessage } from "./protocol";

const OPTIONS = { batchWaitMs: 10, maxBatchWaitMs: 50, maxMessageBytes: 1000 };

const join = (n: number) => ({ type: "join", channel: `canvas:${n}` }) as const;
const batchSize = (...messages: ClientMessage[]): number =>
  new TextEncoder().encode(JSON.stringify(messages)).length;

const capture = (maxMessageBytes = OPTIONS.maxMessageBytes) => {
  const outbox = new Outbox({ ...OPTIONS, maxMessageBytes });
  const batches: unknown[] = [];
  const batchBytes: number[] = [];
  const send = (batch: string): boolean => {
    batches.push(JSON.parse(batch));
    batchBytes.push(new TextEncoder().encode(batch).length);

    return true;
  };

  return { outbox, send, batches, batchBytes };
};

const active = (maxMessageBytes?: number): ReturnType<typeof capture> => {
  const result = capture(maxMessageBytes);
  result.outbox.resume(result.send);

  return result;
};

/** Shorter than the batch wait: messages this far apart never let it run out. */
const STEADY_GAP_MS = OPTIONS.batchWaitMs / 2;

/** Pushes one message every `STEADY_GAP_MS` for `ms`, the first one at once, and returns them. */
const pushSteadily = (outbox: Outbox, ms: number): ClientMessage[] => {
  const pushed: ClientMessage[] = [];

  for (let elapsed = 0; elapsed < ms; elapsed += STEADY_GAP_MS) {
    const message = join(pushed.length);
    outbox.push(message);
    pushed.push(message);
    vi.advanceTimersByTime(STEADY_GAP_MS);
  }

  return pushed;
};

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

test("full batches wait for resume and go only to current sender", () => {
  const { outbox, send, batches } = capture(batchSize(join(1)));
  const next = vi.fn(() => true);

  outbox.push(join(1));
  outbox.resume(send);
  expect(batches).toEqual([[join(1)]]);

  outbox.pause();
  outbox.push(join(2));
  outbox.resume(next);

  expect(batches).toEqual([[join(1)]]);
  expect(next).toHaveBeenCalledExactlyOnceWith(JSON.stringify([join(2)]));
});

test("messages are flushed as one JSON array once nothing new comes for batch wait", () => {
  const { outbox, batches } = active();

  outbox.push(join(1));
  outbox.push(join(2));
  vi.advanceTimersByTime(OPTIONS.batchWaitMs - 1);

  expect(batches).toEqual([]);

  vi.advanceTimersByTime(1);

  expect(batches).toEqual([[join(1), join(2)]]);
});

test("each new message starts batch wait again", () => {
  const { outbox, batches } = active();

  outbox.push(join(1));
  vi.advanceTimersByTime(OPTIONS.batchWaitMs - 1);
  outbox.push(join(2));
  vi.advanceTimersByTime(OPTIONS.batchWaitMs - 1);

  expect(batches).toEqual([]);

  vi.advanceTimersByTime(1);

  expect(batches).toEqual([[join(1), join(2)]]);
});

test("steady messages are flushed at most max batch wait after oldest one", () => {
  const { outbox, batches } = active();
  const steady = pushSteadily(outbox, OPTIONS.maxBatchWaitMs);

  expect(batches).toEqual([steady]);
});

test("message over size limit flushes batch before it at once and waits in next one", () => {
  const { outbox, batches, batchBytes } = active();
  const big: ClientMessage = { type: "join", channel: "x".repeat(OPTIONS.maxMessageBytes / 2) };

  outbox.push(join(1));
  outbox.push(big);

  expect(batches).toEqual([]);

  vi.advanceTimersByTime(OPTIONS.batchWaitMs - 1);
  outbox.push(big);

  expect(batches).toEqual([[join(1), big]]);

  // The batch wait starts over for the message that did not fit.
  vi.advanceTimersByTime(OPTIONS.batchWaitMs - 1);

  expect(batches).toEqual([[join(1), big]]);

  vi.advanceTimersByTime(1);

  expect(batches).toEqual([[join(1), big], [big]]);
  expect(Math.max(...batchBytes)).toBeLessThanOrEqual(OPTIONS.maxMessageBytes);
});

test("max batch wait starts over for message over size limit", () => {
  const { outbox, batches } = active();
  const big: ClientMessage = { type: "join", channel: "x".repeat(OPTIONS.maxMessageBytes / 2) };

  outbox.push(big);
  // Stops one batch wait short of the first batch's max batch wait.
  const first = pushSteadily(outbox, OPTIONS.maxBatchWaitMs - OPTIONS.batchWaitMs);
  outbox.push(big);

  expect(batches).toEqual([[big, ...first]]);

  const second = pushSteadily(outbox, OPTIONS.maxBatchWaitMs);

  // One flush, max batch wait after the second `big`:
  // the first batch's deadline would have split it.
  expect(batches).toEqual([
    [big, ...first],
    [big, ...second],
  ]);
});

test("exact fit counts UTF-8 bytes, brackets and comma", () => {
  const message = { type: "join", channel: "水🎨" } as const;
  const limit = batchSize(join(1), message);
  const { outbox, batches, batchBytes } = active(limit);

  outbox.push(join(1));
  outbox.push(message);
  vi.advanceTimersByTime(OPTIONS.batchWaitMs);

  expect(batches).toEqual([[join(1), message]]);
  expect(batchBytes).toEqual([limit]);
});

test("one byte over limit splits UTF-8 batch", () => {
  const message = { type: "join", channel: "水🎨" } as const;
  const { outbox, batches } = active(batchSize(join(1), message) - 1);

  outbox.push(join(1));
  outbox.push(message);

  expect(batches).toEqual([[join(1)]]);

  vi.advanceTimersByTime(OPTIONS.batchWaitMs);

  expect(batches).toEqual([[join(1)], [message]]);
});

test("oversized command goes out in batch of its own, after pending one", () => {
  const { outbox, batches } = active(batchSize(join(100)) - 1);
  outbox.push(join(1));
  vi.advanceTimersByTime(OPTIONS.batchWaitMs - 1);
  outbox.push(join(100));

  // The server closes the connection for it: the client doesn't refuse it first.
  expect(batches).toEqual([[join(1)]]);
  vi.advanceTimersByTime(OPTIONS.batchWaitMs);
  expect(batches).toEqual([[join(1)], [join(100)]]);
});

test("oversized commands held while paused go out each alone on resume", () => {
  const { outbox, batches, send } = capture(batchSize(join(1)) - 1);

  outbox.push(join(1));
  outbox.push(join(2));
  outbox.resume(send);
  expect(batches).toEqual([[join(1)], [join(2)]]);
});

test("push during send starts fresh batch", () => {
  const { outbox, batches, send } = capture();
  outbox.push(join(1));
  outbox.resume((batch) => {
    send(batch);
    if (batches.length === 1) {
      outbox.push(join(2));
    }

    return true;
  });

  expect(batches).toEqual([[join(1)]]);
  vi.advanceTimersByTime(OPTIONS.batchWaitMs);
  expect(batches).toEqual([[join(1)], [join(2)]]);
});

test("full batch queued during send waits for sender to return", () => {
  const { outbox, batches, send } = capture(batchSize(join(1)));
  outbox.push(join(1));
  outbox.resume((batch) => {
    send(batch);
    if (batches.length === 1) {
      outbox.push(join(2));
      outbox.push(join(3));
      expect(batches).toHaveLength(1);
    }

    return true;
  });

  expect(batches).toEqual([[join(1)], [join(2)]]);
  vi.advanceTimersByTime(OPTIONS.batchWaitMs);
  expect(batches).toEqual([[join(1)], [join(2)], [join(3)]]);
});

test("refused batch and later ones are held for next sender", () => {
  const { outbox, batches, send } = capture(batchSize(join(1)));
  outbox.push(join(1));
  outbox.push(join(2));
  outbox.push(join(3));

  outbox.resume((batch) => {
    if (batches.length === 1) {
      return false;
    }

    return send(batch);
  });

  outbox.push(join(4));
  expect(batches).toEqual([[join(1)]]);
  outbox.resume(send);
  expect(batches).toEqual([[join(1)], [join(2)], [join(3)], [join(4)]]);
});

test("batch refused on timed flush pauses outbox without error", () => {
  const { outbox, batches, send } = capture();
  outbox.resume(() => false);

  outbox.push(join(1));
  vi.advanceTimersByTime(OPTIONS.batchWaitMs);
  outbox.push(join(2));

  // Nothing is timed while nothing can be sent.
  expect(vi.getTimerCount()).toBe(0);

  outbox.resume(send);
  expect(batches).toEqual([[join(1)], [join(2)]]);
});

test("batch refused on push over size limit pauses outbox without error", () => {
  const { outbox, batches, send } = capture(batchSize(join(1)));
  outbox.resume(() => false);

  outbox.push(join(1));
  outbox.push(join(2));

  expect(vi.getTimerCount()).toBe(0);

  outbox.resume(send);
  expect(batches).toEqual([[join(1)], [join(2)]]);
});

test("failed send holds only failed and later batches for next sender", () => {
  const { outbox, batches, send } = capture(batchSize(join(1)));
  outbox.push(join(1));
  outbox.push(join(2));
  outbox.push(join(3));

  expect(() =>
    outbox.resume((batch) => {
      if (batches.length === 1) {
        throw new Error("send failed");
      }

      return send(batch);
    }),
  ).toThrow("send failed");

  outbox.push(join(4));
  expect(batches).toEqual([[join(1)]]);
  outbox.resume(send);
  expect(batches).toEqual([[join(1)], [join(2)], [join(3)], [join(4)]]);
});

test("pause during send holds remaining batches for next sender", () => {
  const { outbox, batches, send } = capture(batchSize(join(1)));
  outbox.push(join(1));
  outbox.push(join(2));

  outbox.resume((batch) => {
    outbox.pause();

    return send(batch);
  });

  expect(batches).toEqual([[join(1)]]);
  outbox.resume(send);
  expect(batches).toEqual([[join(1)], [join(2)]]);
});

test("clear during send drops remaining batches", () => {
  const { outbox, batches, send } = capture(batchSize(join(1)));
  outbox.push(join(1));
  outbox.push(join(2));

  outbox.resume((batch) => {
    outbox.clear();

    return send(batch);
  });
  outbox.resume(send);
  expect(batches).toEqual([[join(1)]]);
});

test("timers start over after each flush", () => {
  const { outbox, batches } = active();

  outbox.push(join(1));
  vi.advanceTimersByTime(OPTIONS.batchWaitMs);
  outbox.push(join(2));
  vi.advanceTimersByTime(OPTIONS.batchWaitMs - 1);

  expect(batches).toEqual([[join(1)]]);

  vi.advanceTimersByTime(1);

  expect(batches).toEqual([[join(1)], [join(2)]]);
});

test("paused outbox holds messages, however many, and flushes them at once on resume", () => {
  const { outbox, batches, send } = capture();
  const held = Array.from({ length: 5 }, (_, n) => join(n));

  for (const message of held) {
    outbox.push(message);
  }

  // Nothing is timed while nothing can be sent.
  expect(vi.getTimerCount()).toBe(0);

  vi.advanceTimersByTime(OPTIONS.maxBatchWaitMs * 2);

  expect(batches).toEqual([]);

  outbox.resume(send);

  expect(batches).toEqual([held]);
});

test("backlog over size limit is flushed in several batches, each within it, in order", () => {
  const { outbox, batches, batchBytes, send } = capture();
  const held = Array.from({ length: 100 }, (_, n) => join(n));

  for (const message of held) {
    outbox.push(message);
  }

  outbox.resume(send);

  expect(batches.length).toBeGreaterThan(1);
  expect(batches.flat()).toEqual(held);
  expect(Math.max(...batchBytes)).toBeLessThanOrEqual(OPTIONS.maxMessageBytes);
});

test("pausing stops timers and holds messages until outbox resumes", () => {
  const { outbox, batches, send } = active();

  outbox.push(join(1));
  outbox.pause();

  expect(vi.getTimerCount()).toBe(0);

  vi.advanceTimersByTime(OPTIONS.maxBatchWaitMs * 2);
  outbox.push(join(2));
  vi.advanceTimersByTime(OPTIONS.maxBatchWaitMs * 2);

  expect(batches).toEqual([]);

  outbox.resume(send);

  expect(batches).toEqual([[join(1), join(2)]]);
});

test("resuming with nothing held flushes nothing", () => {
  const { outbox, batches, send } = capture();

  outbox.resume(send);

  expect(batches).toEqual([]);
});

test("clearing drops messages waiting", () => {
  const { outbox, batches } = active();

  outbox.push(join(1));
  outbox.clear();
  vi.advanceTimersByTime(OPTIONS.maxBatchWaitMs * 2);
  outbox.push(join(2));
  vi.advanceTimersByTime(OPTIONS.batchWaitMs);

  expect(batches).toEqual([[join(2)]]);
});

test.each([
  ["batchWaitMs", { batchWaitMs: 0 }],
  ["maxBatchWaitMs", { maxBatchWaitMs: -1 }],
  ["maxMessageBytes", { maxMessageBytes: Number.NaN }],
  ["batchWaitMs over maxBatchWaitMs", { batchWaitMs: 100, maxBatchWaitMs: 50 }],
])("%s that can't work is refused", (_, options) => {
  expect(() => new Outbox(options)).toThrow(TypeError);
});
