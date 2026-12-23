import { expect, test } from "vitest";

import { parseMessages } from "./messages";

test("JSON object with `type` is lone message", () => {
  expect(parseMessages('{"type":"joined","channel":"canvas:42","as":"id"}')).toEqual([
    { type: "joined", channel: "canvas:42", as: "id" },
  ]);
});

test("JSON array holds its messages in order", () => {
  expect(
    parseMessages(
      '[{"type":"joined","channel":"canvas:42","as":"id"},{"type":"left","channel":"id"}]',
    ),
  ).toEqual([
    { type: "joined", channel: "canvas:42", as: "id" },
    { type: "left", channel: "id" },
  ]);
});

test("array of one message holds that message", () => {
  expect(parseMessages('[{"type":"auth_success"}]')).toEqual([{ type: "auth_success" }]);
});

test.each(["not json", "", "null"])("text %j holds no message", (text) => {
  expect(parseMessages(text)).toEqual([]);
});

test("binary data holds no message", () => {
  expect(parseMessages(new ArrayBuffer(4))).toEqual([]);
  expect(parseMessages(new Blob(['{"type":"auth_success"}']))).toEqual([]);
});
