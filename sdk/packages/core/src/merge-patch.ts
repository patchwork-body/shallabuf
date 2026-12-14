export type JsonObject = Record<string, unknown>;

const isObject = (value: unknown): value is JsonObject =>
  typeof value === "object" && value !== null && !Array.isArray(value);

/**
 * `patch` applied to `target`, as RFC 7396 defines it.
 */
const merge = (target: unknown, patch: unknown): unknown => {
  if (!isObject(patch)) {
    return patch;
  }

  // A `Map` and `Object.fromEntries` keep a `__proto__` key as data, where assigning it would set the prototype.
  const members = new Map(Object.entries(isObject(target) ? target : {}));

  for (const [key, value] of Object.entries(patch)) {
    if (value === null) {
      members.delete(key);
    } else {
      members.set(key, merge(members.get(key), value));
    }
  }

  return Object.fromEntries(members);
};

export const mergePatch = (target: JsonObject | null, patch: JsonObject): JsonObject =>
  merge(target, patch) as JsonObject;
