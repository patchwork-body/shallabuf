import type { ServerMessage } from "./protocol";

/**
 * The messages in one WebSocket message, in order:
 * a JSON object holds one, a JSON array several.
 * Data that isn't JSON text holds none.
 */
export const parseMessages = (data: unknown): ServerMessage[] => {
  if (typeof data !== "string") {
    return [];
  }

  try {
    const parsed = JSON.parse(data) as ServerMessage | ServerMessage[] | null;

    if (parsed === null) {
      return [];
    }

    return Array.isArray(parsed) ? parsed : [parsed];
  } catch {
    return [];
  }
};
