/** The share of a token's remaining lifetime after which the client asks for the next one. */
const RENEW_AT = 0.5;

/**
 * How far the renewal moves from `RENEW_AT`, either way, as a share of the lifetime left.
 * Clients that reconnected together, after a node's crash or deploy, get tokens that expire together:
 * the jitter spreads their renewals out instead of sending them all at once.
 */
const RENEW_JITTER = 0.1;

/**
 * When `token` expires, as a timestamp in milliseconds.
 * `null` for a token without an `exp` claim.
 */
export const tokenExpiry = (token: string): number | null => {
  const payload = token.split(".")[1];

  if (payload === undefined) {
    return null;
  }

  try {
    // base64url to base64: `atob` reads the second one only
    const binary = atob(payload.replaceAll("-", "+").replaceAll("_", "/"));
    const bytes = Uint8Array.from(binary, (char) => char.charCodeAt(0));
    const claims: unknown = JSON.parse(new TextDecoder().decode(bytes));

    if (typeof claims !== "object" || claims === null || !("exp" in claims)) {
      return null;
    }

    return typeof claims.exp === "number" ? claims.exp * 1000 : null;
  } catch {
    return null;
  }
};

/**
 * How long after `now` to renew `token`, in milliseconds:
 * at about `RENEW_AT` lifetime it has left, `RENEW_JITTER` of it earlier or later at random.
 * `null` for a token without an `exp` claim.
 */
export const renewalDelay = (
  token: string,
  now: number,
  random: () => number = Math.random,
): number | null => {
  const expiry = tokenExpiry(token);

  if (expiry === null) {
    return null;
  }

  const share = RENEW_AT + (random() * 2 - 1) * RENEW_JITTER;

  return Math.max(0, (expiry - now) * share);
};
