/**
 * An Ed25519 key that signs access tokens the way the auth service does (`crates/jose`).
 * Plain JWKs, so the key can be handed from Vitest's global setup to the test files.
 */
export type SigningKey = {
  kid: string;
  privateJwk: JsonWebKey;
  publicJwk: JsonWebKey;
};

/** Mirrors `crates/jose/src/claims.rs`. */
const ISSUER = "shallabuf-auth";
const AUDIENCE = "shallabuf-realtime";
const ACCESS_TOKEN_LIFETIME_SECS = 30 * 60;

const encoder = new TextEncoder();

const base64url = (bytes: Uint8Array): string => Buffer.from(bytes).toString("base64url");
const base64urlJson = (value: unknown): string => base64url(encoder.encode(JSON.stringify(value)));

/** The JWK's RFC 7638 thumbprint, which the auth service uses as `kid`. */
const thumbprint = async (jwk: JsonWebKey): Promise<string> => {
  // `crv`, `kty` and `x` in lexicographic order, without whitespace.
  const members = JSON.stringify({ crv: jwk.crv, kty: jwk.kty, x: jwk.x });
  const digest = await crypto.subtle.digest("SHA-256", encoder.encode(members));

  return base64url(new Uint8Array(digest));
};

export const generateSigningKey = async (): Promise<SigningKey> => {
  const pair = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, [
    "sign",
    "verify",
  ])) as CryptoKeyPair;
  const privateJwk = await crypto.subtle.exportKey("jwk", pair.privateKey);
  const exported = await crypto.subtle.exportKey("jwk", pair.publicKey);
  const kid = await thumbprint(exported);
  const publicJwk: JsonWebKey & { kid: string; use: string } = {
    kty: exported.kty,
    crv: exported.crv,
    x: exported.x,
    kid,
    alg: "EdDSA",
    use: "sig",
  };

  return { kid, privateJwk, publicJwk };
};

/** A token for `userId` of `appId`, valid for 30 minutes, as the auth service issues one. */
export const signToken = async (
  key: SigningKey,
  appId: string,
  userId: string,
): Promise<string> => {
  const now = Math.floor(Date.now() / 1000);
  const header = base64urlJson({ alg: "EdDSA", typ: "JWT", kid: key.kid });
  const claims = base64urlJson({
    iss: ISSUER,
    aud: AUDIENCE,
    sub: `${appId}:${userId}`,
    iat: now,
    exp: now + ACCESS_TOKEN_LIFETIME_SECS,
  });

  const signingInput = `${header}.${claims}`;
  const privateKey = await crypto.subtle.importKey(
    "jwk",
    key.privateJwk,
    { name: "Ed25519" },
    false,
    ["sign"],
  );

  const signature = await crypto.subtle.sign("Ed25519", privateKey, encoder.encode(signingInput));

  return `${signingInput}.${base64url(new Uint8Array(signature))}`;
};

/**
 * `token` with its signature changed, so the realtime service refuses it as invalid (4003).
 */
export const tamper = (token: string): string => {
  const start = token.lastIndexOf(".") + 1;
  const flipped = token[start] === "A" ? "B" : "A";

  return `${token.slice(0, start)}${flipped}${token.slice(start + 1)}`;
};
