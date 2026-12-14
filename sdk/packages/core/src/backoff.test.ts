import { expect, test } from "vitest";

import { RECONNECT_BASE_MS, RECONNECT_CAP_MS, reconnectDelay } from "./backoff";

const highest = (): number => 1;

test("the ceiling doubles with every attempt", () => {
  expect(reconnectDelay(0, highest)).toBe(RECONNECT_BASE_MS);
  expect(reconnectDelay(1, highest)).toBe(RECONNECT_BASE_MS * 2);
  expect(reconnectDelay(3, highest)).toBe(RECONNECT_BASE_MS * 8);
});

test("the ceiling stops at the cap", () => {
  expect(reconnectDelay(6, highest)).toBe(RECONNECT_CAP_MS);
  expect(reconnectDelay(5000, highest)).toBe(RECONNECT_CAP_MS);
});

test("the wait is a random share of the ceiling", () => {
  expect(reconnectDelay(2, () => 0)).toBe(0);
  expect(reconnectDelay(2, () => 0.5)).toBe(RECONNECT_BASE_MS * 2);
});
