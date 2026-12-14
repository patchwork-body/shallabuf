import { execFile } from "node:child_process";
import { promisify } from "node:util";

import { GenericContainer, Network, Wait } from "testcontainers";

import { type SigningKey, generateSigningKey } from "./token";

/** Built by `just image realtime` at the repository root. */
const REALTIME_IMAGE = "shallabuf-realtime:local";
/** Kept in step with the root `docker-compose.yaml`. */
const NATS_IMAGE = "nats:2.15.3";
const REDIS_IMAGE = "redis:8.12.0";
const NODE_IMAGE = "node:24-alpine";

const REALTIME_PORT = 8080;
const JWKS_PORT = 3000;

/** A realtime service with its dependencies, in containers. */
export type RealtimeStack = {
  /** The service's WebSocket address. */
  url: string;
  /** Signs the tokens the service accepts: its public key is the one the JWKS publishes. */
  signingKey: SigningKey;
  stop(): Promise<void>;
};

/** The service's settings, from `crates/realtime/.env.test`, with addresses inside the containers' network. */
const realtimeEnv = (jwksUrl: string): Record<string, string> => ({
  SERVER_HOST: "0.0.0.0",
  SERVER_PORT: String(REALTIME_PORT),
  SERVER_HANDSHAKE_TIMEOUT_SECS: "10",
  SERVER_WAITING_ROOM_TIMEOUT_SECS: "5",
  SERVER_SEND_TIMEOUT_SECS: "10",
  SERVER_CLOSE_TIMEOUT_SECS: "1",
  SERVER_MAX_FRAME_KIB: "64",
  SERVER_MAX_MESSAGE_KIB: "64",
  SERVER_MAX_CONNECTIONS: "100",
  SERVER_PING_INTERVAL_SECS: "25",
  SERVER_PEER_TIMEOUT_SECS: "60",
  SERVER_MAX_MESSAGE_BURST: "100",
  SERVER_MAX_MESSAGES_PER_SEC: "20",
  SERVER_MAX_OUTBOX_MESSAGES: "256",
  CHANNEL_MAX_STATE_KIB: "4",
  CHANNEL_MAX_LISTENERS: "10000",
  CHANNEL_MAX_TOTAL_STATE_KIB: "256",
  CHANNEL_STATE_LEEWAY_KIB: "32",
  NATS_URL: "nats://nats:4222",
  NATS_CONNECT_TIMEOUT_SECS: "5",
  NATS_PUBLISH_TIMEOUT_SECS: "5",
  NATS_SUBSCRIBE_TIMEOUT_SECS: "5",
  NATS_GRACE_PERIOD_SECS: "10",
  REDIS_URL: "redis://redis:6379",
  REDIS_CONNECT_TIMEOUT_SECS: "5",
  REDIS_TIMEOUT_SECS: "5",
  AUTH_JWKS_URL: jwksUrl,
  AUTH_JWKS_REFRESH_MIN_INTERVAL_SECS: "0.2",
  RUST_LOG: "info",
});

/**
 * Serves the JWKS in `JWKS` on loopback.
 * The realtime service refuses a JWKS response without a non-zero `max-age`.
 */
const JWKS_SERVER = `
require("node:http")
  .createServer((_request, response) => {
    response.writeHead(200, {
      "Cache-Control": "private, max-age=60",
      "Content-Type": "application/jwk-set+json",
    });
    response.end(process.env.JWKS);
  })
  .listen(${JWKS_PORT}, "127.0.0.1", () => console.log("serving the JWKS"));
`;

/**
 * Fails with the command that builds the realtime image, if it isn't built.
 * Without the check, testcontainers would try to pull the image from a registry that doesn't have it.
 */
const assertRealtimeImage = async (): Promise<void> => {
  try {
    await promisify(execFile)("docker", ["image", "inspect", REALTIME_IMAGE]);
  } catch {
    throw new Error(
      `the image ${REALTIME_IMAGE} isn't built: run \`just image realtime\` at the repository root`,
    );
  }
};

export const startRealtime = async (): Promise<RealtimeStack> => {
  await assertRealtimeImage();

  const signingKey = await generateSigningKey();
  const network = await new Network().start();

  const [nats, redis, jwks] = await Promise.all([
    new GenericContainer(NATS_IMAGE)
      .withNetwork(network)
      .withNetworkAliases("nats")
      .withWaitStrategy(Wait.forLogMessage(/Server is ready/))
      .start(),

    new GenericContainer(REDIS_IMAGE)
      .withNetwork(network)
      .withNetworkAliases("redis")
      .withWaitStrategy(Wait.forLogMessage(/Ready to accept connections/))
      .start(),

    new GenericContainer(NODE_IMAGE)
      .withNetwork(network)
      .withEnvironment({ JWKS: JSON.stringify({ keys: [signingKey.publicJwk] }) })
      .withCommand(["node", "-e", JWKS_SERVER])
      .withExposedPorts(REALTIME_PORT)
      .withWaitStrategy(Wait.forLogMessage(/serving the JWKS/))
      .start(),
  ]);

  const realtime = await new GenericContainer(REALTIME_IMAGE)
    .withNetworkMode(`container:${jwks.getId()}`)
    .withEnvironment(realtimeEnv(`http://127.0.0.1:${JWKS_PORT}/.well-known/jwks.json`))
    .withWaitStrategy(Wait.forLogMessage(/listening/))
    .start();

  return {
    url: `ws://${jwks.getHost()}:${jwks.getMappedPort(REALTIME_PORT)}`,
    signingKey,
    stop: async () => {
      await realtime.stop();
      await Promise.all([jwks.stop(), nats.stop(), redis.stop()]);
      await network.stop();
    },
  };
};
