export const RECONNECT_BASE_MS = 500;
export const RECONNECT_CAP_MS = 30_000;

// Backoff with jitter
export const reconnectDelay = (attempt: number, random: () => number = Math.random): number =>
  random() * Math.min(RECONNECT_CAP_MS, RECONNECT_BASE_MS * 2 ** attempt);
