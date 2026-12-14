import { expect, test } from "vitest";

import { mergePatch } from "./merge-patch";

// RFC 7396, Appendix A, with the cases whose target or patch isn't an object left out:
// a presence and its patches are always objects.
test.each([
  [{ a: "b" }, { a: "c" }, { a: "c" }],
  [{ a: "b" }, { b: "c" }, { a: "b", b: "c" }],
  [{ a: "b" }, { a: null }, {}],
  [{ a: "b", b: "c" }, { a: null }, { b: "c" }],
  [{ a: ["b"] }, { a: "c" }, { a: "c" }],
  [{ a: "c" }, { a: ["b"] }, { a: ["b"] }],
  [{ a: { b: "c" } }, { a: { b: "d", c: null } }, { a: { b: "d" } }],
  [{ a: [{ b: "c" }] }, { a: [1] }, { a: [1] }],
  [{ e: null }, { a: 1 }, { e: null, a: 1 }],
  [{}, { a: { bb: { ccc: null } } }, { a: { bb: {} } }],
])("%j patched with %j is %j", (target, patch, result) => {
  expect(mergePatch(target, patch)).toEqual(result);
});

test("null target is empty object", () => {
  expect(mergePatch(null, { a: 1, b: null })).toEqual({ a: 1 });
});

test("neither target nor patch is changed", () => {
  const target = { a: { b: 1 } };
  const patch = { a: { c: 2 } };

  mergePatch(target, patch);

  expect(target).toEqual({ a: { b: 1 } });
  expect(patch).toEqual({ a: { c: 2 } });
});

test("`__proto__` member is kept as data, not as prototype", () => {
  const patched = mergePatch({}, JSON.parse('{"__proto__":{"polluted":true}}'));

  expect(Object.getPrototypeOf(patched)).toBe(Object.prototype);
  expect(Object.keys(patched)).toEqual(["__proto__"]);
  expect(({} as { polluted?: boolean }).polluted).toBeUndefined();
});
