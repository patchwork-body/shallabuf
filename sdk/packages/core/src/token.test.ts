import { expect, test } from "vitest";

import { renewalDelay, tokenExpiry } from "./token";

const base64url = (text: string): string =>
  btoa(String.fromCharCode(...new TextEncoder().encode(text)))
    .replaceAll("+", "-")
    .replaceAll("/", "_")
    .replaceAll("=", "");

const tokenWith = (claims: object): string =>
  `${base64url('{"alg":"EdDSA"}')}.${base64url(JSON.stringify(claims))}.signature`;

test("the expiry is the `exp` claim, in milliseconds", () => {
  expect(tokenExpiry(tokenWith({ sub: "user", exp: 1_800_000_000 }))).toBe(1_800_000_000_000);
});

test("claims with characters outside ASCII are read", () => {
  expect(tokenExpiry(tokenWith({ sub: "ユーザー?>~", exp: 1_800_000_000 }))).toBe(
    1_800_000_000_000,
  );
});

test("a token without an `exp` claim has no expiry", () => {
  expect(tokenExpiry(tokenWith({ sub: "user" }))).toBeNull();
  expect(tokenExpiry(tokenWith({ exp: "soon" }))).toBeNull();
});

test("text that isn't a JWT has no expiry", () => {
  expect(tokenExpiry("opaque-token")).toBeNull();
  expect(tokenExpiry("a.b.c")).toBeNull();
  expect(tokenExpiry(`a.${base64url("[1,2]")}.c`)).toBeNull();
});

test("renewal comes at half the lifetime left, before jitter", () => {
  const now = 1_000_000;
  const token = tokenWith({ exp: (now + 600_000) / 1000 });

  expect(renewalDelay(token, now, () => 0.5)).toBe(300_000);
});

test("jitter moves renewal by up to tenth of lifetime left, either way", () => {
  const now = 1_000_000;
  const token = tokenWith({ exp: (now + 600_000) / 1000 });

  expect(renewalDelay(token, now, () => 0)).toBe(240_000);
  expect(renewalDelay(token, now, () => 1)).toBe(360_000);
});

test("an expired token is renewed at once", () => {
  expect(renewalDelay(tokenWith({ exp: 1 }), 1_000_000)).toBe(0);
});

test("a token without an expiry is never renewed", () => {
  expect(renewalDelay("opaque-token", 1_000_000)).toBeNull();
});
