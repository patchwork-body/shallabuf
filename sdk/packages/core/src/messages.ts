import type { ServerMessage } from "./protocol";

export const parseMessage = (data: unknown): ServerMessage | ServerMessage[] | null => {
  if (typeof data !== "string") {
    return null;
  }

  try {
    return JSON.parse(data) as ServerMessage | ServerMessage[];
  } catch {
    return null;
  }
};
