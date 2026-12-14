import { expect, test } from "vitest";

import { parseMessage } from "./messages";

test("JSON object with `type` is lone message, as object", () => {
  expect(parseMessage('{"type":"joined","channel":"canvas:42","as":"id"}')).toEqual({
    type: "joined",
    channel: "canvas:42",
    as: "id",
  });
});

test("JSON array holds its messages, as array, in order", () => {
  expect(
    parseMessage(
      '[{"type":"joined","channel":"canvas:42","as":"id"},{"type":"left","channel":"id"}]',
    ),
  ).toEqual([
    { type: "joined", channel: "canvas:42", as: "id" },
    { type: "left", channel: "id" },
  ]);
});

test("array of one message stays array", () => {
  expect(parseMessage('[{"type":"auth_success"}]')).toEqual([{ type: "auth_success" }]);
});

test.each(["not json", ""])("text %j holds no message", (text) => {
  expect(parseMessage(text)).toBeNull();
});

test("binary data holds no message", () => {
  expect(parseMessage(new ArrayBuffer(4))).toBeNull();
  expect(parseMessage(new Blob(['{"type":"auth_success"}']))).toBeNull();
});
