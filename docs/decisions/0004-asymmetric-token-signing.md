# 0004. Asymmetric token signing with a shared key set

> It must be easy for anyone to recognize the signature as authentic,
> but impossible for anyone other than the legitimate signer to produce it.
>
> — Whitfield Diffie and Martin E. Hellman, [*New Directions in Cryptography*](https://ee.stanford.edu/~hellman/publications/24.pdf), 1976

- **Status:** Accepted
- **Proposed:** 2026-09-27
- **Accepted:** 2026-11-03
- **Note:** "the platform" is the realtime service, `crates/realtime`.

## Context

An app built by a Shallabuf customer gets access to the platform in three steps:

1. The customer's backend requests an access token from the Shallabuf auth service for one of its users.
2. The auth service issues a JWT and signs it.
3. The customer's app authenticates with the platform using that JWT.

The auth service is the issuer.
The platform only needs to verify the signature to trust the JWT.

The forces:

- Any place that holds a signing key can leak it, and has to react when the key is replaced.
  A leaked key lets an attacker impersonate any user of any app.
  Replacing it must not require stopping or redeploying the whole system.
- Keys must be easy to rotate.
  A rotation that needs the whole platform changed at the same moment is one that never happens in practice.
- A token for one app must never be accepted for another,
  but separate keys per app multiply what has to be stored and rotated.
- The auth service can fail, or be cut off from the platform, while the platform itself is fine.
  The platform holds its own copy of the public keys, and the auth service is their source of truth.
  When the platform can't reach the auth service, it has to choose
  between serving from a copy that may be stale and refusing to serve:
  the trade-off between consistency and availability that the CAP theorem describes.

## Decision

1. **Asymmetric signatures, EdDSA (Ed25519).**
   The auth service signs tokens with a private key.
   The platform verifies them with the matching public key.
   Private keys are only known by the auth service, so only it depends on them,
   and only it is directly affected by a rotation.
   Public keys can't sign anything, so leaking them is harmless.

2. **One key set for all apps, not per app.**
   A key proves who issued a token, not which app it belongs to:
   tenant isolation is the job of the token's claims, not of separate keys.

3. **Keys are identified by `kid`.**
   Every token header carries a `kid` (key ID) naming the key that signed it:
   the key's JWK thumbprint, so no two keys share a `kid`.
   The platform pins the algorithm (`alg`) to EdDSA and rejects any other.
   It looks keys up only in its own copy of the JWKS,
   never from the token's header (`jku`, `x5u`, `jwk`),
   and uses only Ed25519 keys from it (`kty: OKP`, `crv: Ed25519`).

   ```json
   {
     "alg": "EdDSA",
     "kid": "8504y-3mZRdSSILX1H-ctRXGBUe68mCrfl-i0G-OfHI",
     "typ": "JWT"
   }
   ```

4. **The auth service publishes the public keys as a JWKS** at `GET /.well-known/jwks.json`,
   with `Cache-Control: private, max-age=…` (e.g. 60s):
   - `max-age` is set by the auth service and tells the platform how long its copy stays fresh;
     it also bounds how long a removed key can still be accepted (rule 5);
   - `private` keeps shared caches (proxies, CDNs) from storing it,
     so every fetch gets the current set from the auth service.

5. **The platform keeps the JWKS in memory.**
   The platform:
   - fetches it at startup, and fails to start if it can't ([0001](0001-crash-only-process-model.md), rule 3);
   - refreshes it with `Cache-Control: no-cache` to skip any cache on the way,
     when `max-age` expires and when a token names an unknown `kid`;
   - refreshes for unknown `kid`s at most once every *N* (e.g. 2s),
     mandatory configuration ([0002](0002-bounded-uncompressed-websocket-traffic.md), rule 6):
     tokens with unknown `kid`s wait for that one refresh,
     then those whose key is now known proceed and the rest are rejected;
   - after every refresh, closes each connection whose current token was signed with a key no longer in the set,
     asking the client to authenticate again.

   *N* bounds both the load that made-up `kid`s can put on the auth service
   and how long a valid token with a new `kid` waits.
   An unknown `kid` triggers a refresh, but a removed key never does:
   the platform still holds it, so its tokens don't look unknown.
   The platform drops it at the next refresh, at `max-age` or earlier if an unknown `kid` triggers one.
   A response without a non-zero `max-age` counts as a failed fetch:
   at startup the platform doesn't start, and later the refresh is retried (rule 6).

6. **The platform needs the auth service to start, not to keep running.**
   Without the JWKS, the platform can't start (rule 5).
   Once it has started, losing the auth service doesn't stop it:
   when a refresh fails, the platform logs a warning, keeps its last good set of keys,
   and retries with capped backoff for as long as it takes, never sooner than *N* (rule 5),
   so a flapping auth service is polled no harder than unknown `kid`s can make it.
   This is a deliberate exception to [0001](0001-crash-only-process-model.md), rule 6,
   and the platform stays ready while the auth service is down:
   otherwise every instance would go not ready at once.
   The cached set is a fixed snapshot, not broken state:
   it only goes wrong if a signing key is compromised while the auth service is down.
   In that case, operators stop the platform:
   it can't start again until the auth service is back with a new key,
   so the compromised key is accepted nowhere.

   Refreshes run in a background loop, and a failed fetch is retried inside it.
   If the loop itself panics or otherwise stops, nothing refreshes the keys any more,
   so the platform exits ([0001](0001-crash-only-process-model.md), Consequences).

7. **The JWKS can hold several keys at once.**
   The platform accepts a token signed by any key in its copy,
   whichever key the auth service currently signs with.
   Which keys to publish, and when to add or remove them, is up to the auth service.

## Alternatives considered

- **HS256 with a secret shared by the auth service and the platform.**
  Rejected: the secret would live in the platform as well as in the auth service,
  so either could leak it,
  and replacing it means changing both at the same moment.

- **Per-app key pairs, held by Shallabuf.**
  Rejected: all private keys would live in the same auth service and the same secret store,
  so one compromise exposes all of them anyway; there's no real isolation gained.
  It also means N keys to rotate, a JWKS that grows with every app, and an app → key lookup on every connect.

- **Per-app keys held by the customer**
  (the customer signs tokens on their own backend and registers the public key with us).
  This removes the round trip to the auth service entirely.
  Rejected: we'd lose ownership of the payload, couldn't guarantee short lifetimes,
  and the platform would have to re-enforce the auth service's business rules.

- **Public keys in platform config instead of JWKS.**
  Simpler, with no runtime dependency on the auth service.
  Rejected: every rotation needs a platform deploy between steps,
  which is exactly the friction that stops rotation happening.

- **A copy of the JWKS in shared storage.**
  It would let the platform start while the auth service is down.
  Rejected: the storage becomes another dependency the platform needs at startup.
  Its copy goes stale just like the platform's own, so it doesn't improve consistency either.

- **Notify the platform when the JWKS changes.**
  Rejected: the first token with a new `kid` already triggers a refresh,
  so a notification channel would be another dependency for a few seconds of gain.

- **Refresh on every unknown `kid`.**
  Rejected: anyone can send tokens with made-up `kid`s,
  and every one of them would make the platform fetch the JWKS from the auth service.

- **RS256 / ES256.**
  Both work. EdDSA wins on small keys and signatures (shorter tokens),
  fast verification, and no per-signature randomness to get wrong.

- **Exit when the auth service stays unreachable** ([0001](0001-crash-only-process-model.md), rule 6).
  Rejected: restarting can't fix the auth service, and the restarted platform can't start without keys.
  An outage of the auth service would become an outage of the platform,
  cutting off users whose tokens are still valid.

## Consequences

- **The platform depends on the auth service at startup.**
  If the auth service is down, the platform can't start,
  including after a crash or a deploy.
  Clients can't reconnect to it then, even with valid tokens,
  so a deploy during an outage of the auth service takes the platform down.
  A running platform keeps serving with its cached keys.

- **Key changes reach the platform eventually, not instantly.**
  The platform chooses availability over consistency for the key set.
  A new key is picked up as soon as a token names it,
  and a removed key is dropped within `max-age`.
  If the platform can't reach the auth service, it keeps accepting a removed key until it can.
  So the platform reports the time since its last successful refresh,
  and an alert on it tells operators when an instance falls behind.

- **Rotating a compromised key disconnects every app.**
  With one key set for all apps, every connection whose JWT was signed with the compromised key is closed.
  Clients fetch a new token and reconnect with backoff and jitter,
  like any other reconnect ([0001](0001-crash-only-process-model.md)).

- **A key compromised while the auth service is down means a full outage of the platform.**
  Operators stop the platform (rule 6), and it can't start until the auth service is back.
  That's the price of keeping the platform running through ordinary outages of the auth service (rule 6).

## References

- Michael B. Jones, John Bradley and Nat Sakimura — [*RFC 7519: JSON Web Token (JWT)*](https://www.rfc-editor.org/rfc/rfc7519), 2015.
  The token format.
- Michael B. Jones, John Bradley and Nat Sakimura — [*RFC 7515: JSON Web Signature (JWS)*](https://www.rfc-editor.org/rfc/rfc7515#section-4.1), 2015.
  Defines the `alg` and `kid` header parameters.
- Michael B. Jones — [*RFC 7517: JSON Web Key (JWK)*](https://www.rfc-editor.org/rfc/rfc7517#section-5), 2015.
  Defines the JWK Set, the format the auth service publishes.
- Michael B. Jones and Nat Sakimura — [*RFC 7638: JSON Web Key (JWK) Thumbprint*](https://www.rfc-editor.org/rfc/rfc7638), 2015.
  The hash of a public key that serves as its `kid`.
- Daniel J. Bernstein, Niels Duif, Tanja Lange, Peter Schwabe and Bo-Yin Yang — [*Ed25519: high-speed high-security signatures*](https://ed25519.cr.yp.to/), 2011.
  The designers' overview: speed, the 128-bit security level, and why deterministic signing needs no random numbers.
- Simon Josefsson and Ilari Liusvaara — [*RFC 8032: Edwards-Curve Digital Signature Algorithm (EdDSA)*](https://www.rfc-editor.org/rfc/rfc8032), 2017.
  The specification: key generation, signing and verification for Ed25519.
- Ilari Liusvaara — [*RFC 8037: CFRG Elliptic Curve Diffie-Hellman (ECDH) and Signatures in JSON Object Signing and Encryption (JOSE)*](https://www.rfc-editor.org/rfc/rfc8037), 2017.
  How Ed25519 is used in JWTs: the `EdDSA` algorithm and the `OKP` key type in a JWKS.
- Roy T. Fielding, Mark Nottingham and Julian Reschke — [*RFC 9111: HTTP Caching*](https://www.rfc-editor.org/rfc/rfc9111#section-5.2.2.7), 2022.
  A response with `max-age` may be stored by shared caches unless it's marked `private`;
  a request with `no-cache` makes any cache on the way check with the origin.
- Seth Gilbert and Nancy A. Lynch — [*Perspectives on the CAP Theorem*](https://groups.csail.mit.edu/tds/papers/Gilbert/Brewer2.pdf), IEEE Computer, 2012.
  The trade-off between consistency and availability when parts of a system are cut off from each other.
- Daniel J. Abadi — [*Consistency Tradeoffs in Modern Distributed Database System Design*](https://www.cs.umd.edu/~abadi/papers/abadi-pacelc.pdf), IEEE Computer, 2012.
  PACELC: the same trade-off applies without a partition, as latency versus consistency,
  which is what refreshing at `max-age` instead of on every connect chooses.
