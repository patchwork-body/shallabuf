import { STATUS_CODES, createServer } from "node:http";
import type { AddressInfo } from "node:net";

import { type RawData, WebSocket, WebSocketServer } from "ws";

/** A connection the proxy accepted from the client, with its own connection to the realtime service behind it. */
export type ProxiedConnection = {
  /** The proxy's side of the client's connection: closing it closes the client with any code. */
  ws: WebSocket;
  /** The code the client's connection closed with, `null` while it is open. */
  closeCode: number | null;
  /** The text of every message the client sent, oldest first. */
  messages: string[];
};

/** What the proxy does with the client's `auth`. */
export type AuthReply =
  /** Passes it to the realtime service, which answers it. */
  | "forward"
  /** Closes the connection with `code` instead, for codes the realtime service never sends on demand. */
  | { close: number };

/**
 * A WebSocket proxy in front of the realtime service, on a random local port.
 * Each client connection gets its own connection to the service, and messages pass through unchanged,
 * so the client meets the real service, with faults the service never produces on demand added at the proxy.
 */
export type RealtimeProxy = {
  url: string;
  /** Every connection the proxy accepted, oldest first, closed ones included. */
  connectionHistory: ProxiedConnection[];
  /** While set, the proxy answers every upgrade request with this HTTP status instead of upgrading. */
  refuseWith: number | null;
  /** What the proxy does with `auth` on a new connection, `"forward"` by default. */
  authReply: AuthReply;
  /** Sent to the client right before the service's `auth_success`: strings as text, buffers as binary. */
  beforeAuthSuccess: (string | Buffer)[];
  /**
   * While set, every new connection goes silent once it is authenticated:
   * the proxy reads nothing more from the client, so the client's close frame is never answered,
   * as with a server that hung or died mid-connection.
   */
  silent: boolean;
  /** Ends the client's TCP connection at `index` without a close frame, as a dropped network does. */
  drop(index: number): Promise<void>;
  /** Stops the proxy and ends its connections, on both sides. Calling it again does nothing. */
  stop(): Promise<void>;
};

/** Close codes a peer may send: 1005, 1006 and 1015 only ever describe a close, and others are reserved. */
const isSendableCloseCode = (code: number): boolean =>
  (code >= 1000 && code <= 1003) ||
  (code >= 1007 && code <= 1014) ||
  (code >= 3000 && code <= 4999);

/** Ends `target` the way its peer's connection ended: with the same code, or without a close frame. */
const closeLike = (target: WebSocket, code: number, reason: Buffer): void => {
  if (target.readyState === WebSocket.CLOSING || target.readyState === WebSocket.CLOSED) {
    return;
  }

  if (target.readyState === WebSocket.OPEN && code === 1005) {
    target.close();
  } else if (target.readyState === WebSocket.OPEN && isSendableCloseCode(code)) {
    target.close(code, reason);
  } else {
    target.terminate();
  }
};

export const startProxy = async (upstreamUrl: string): Promise<RealtimeProxy> => {
  const connectionHistory: ProxiedConnection[] = [];
  const upstreams: WebSocket[] = [];
  const http = createServer();
  const websockets = new WebSocketServer({ noServer: true });
  let stopped = false;

  http.on("upgrade", (request, socket, head) => {
    const status = proxy.refuseWith;

    if (status !== null) {
      socket.end(
        `HTTP/1.1 ${status} ${STATUS_CODES[status] ?? ""}\r\n` +
          "Connection: close\r\nContent-Length: 0\r\n\r\n",
      );

      return;
    }

    websockets.handleUpgrade(request, socket, head, (client) => {
      const connection: ProxiedConnection = { ws: client, closeCode: null, messages: [] };
      const upstream = new WebSocket(upstreamUrl);
      /** The client's messages that arrive before the connection to the service is open. */
      const pending: { data: RawData; isBinary: boolean }[] = [];

      connectionHistory.push(connection);
      upstreams.push(upstream);

      client.on("message", (data, isBinary) => {
        const text = data.toString();

        connection.messages.push(text);

        const authReply = proxy.authReply;

        if (authReply !== "forward" && text.startsWith('{"type":"auth"')) {
          client.close(authReply.close);
          upstream.terminate();

          return;
        }

        if (upstream.readyState === WebSocket.OPEN) {
          upstream.send(data, { binary: isBinary });
        } else {
          pending.push({ data, isBinary });
        }
      });

      client.on("close", (code, reason) => {
        connection.closeCode = code;
        closeLike(upstream, code, reason);
      });

      upstream.on("open", () => {
        for (const { data, isBinary } of pending.splice(0)) {
          upstream.send(data, { binary: isBinary });
        }
      });

      upstream.on("message", (data, isBinary) => {
        const authSuccess = !isBinary && data.toString().startsWith('{"type":"auth_success"');

        if (authSuccess) {
          for (const extra of proxy.beforeAuthSuccess) {
            client.send(extra, { binary: typeof extra !== "string" });
          }
        }

        client.send(data, { binary: isBinary });

        if (proxy.silent && authSuccess) {
          // `ws` answers a close frame as soon as it reads one; a paused socket is never read.
          socket.pause();
        }
      });

      upstream.on("close", (code, reason) => closeLike(client, code, reason));

      // The service went away without a close: the client's connection ends the same way.
      upstream.on("error", () => client.terminate());
    });
  });

  await new Promise<void>((resolve) => http.listen(0, "127.0.0.1", resolve));

  const { port } = http.address() as AddressInfo;

  const proxy: RealtimeProxy = {
    url: `ws://127.0.0.1:${port}`,
    connectionHistory,
    refuseWith: null,
    authReply: "forward",
    beforeAuthSuccess: [],
    silent: false,
    drop: async (index) => {
      const ws = connectionHistory[index]?.ws;

      if (ws === undefined || ws.readyState === WebSocket.CLOSED) {
        return;
      }

      const closed = new Promise((resolve) => ws.once("close", resolve));

      // `terminate` destroys the TCP connection without sending a close frame.
      ws.terminate();
      await closed;
    },
    stop: async () => {
      if (stopped) {
        return;
      }

      stopped = true;
      connectionHistory.forEach(({ ws }) => ws.terminate());
      upstreams.forEach((upstream) => upstream.terminate());
      websockets.close();
      http.closeAllConnections();
      await new Promise((resolve) => http.close(resolve));
    },
  };

  return proxy;
};
