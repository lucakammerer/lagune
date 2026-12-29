// What is in front of a server at home: Cloudflare lets no large request through, and Traefik gives none
// much time. Both only hang up.

import { once } from "node:events";
import { createServer, type IncomingMessage, request, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { setTimeout as sleep } from "node:timers/promises";

export interface Proxy {
  url: string;
  /** So many of the next large requests break off in the middle. */
  cuts: number;
  /** How many requests were too large. */
  refused: number;
  /** How many have broken off, for one of the two reasons. */
  broken: number;
  /** Nothing comes through any more, also of what is on its way. */
  isDown: boolean;
  close(): void;
}

interface Rules {
  /** In bytes. */
  largest?: number;
  /** For each request, in milliseconds. */
  time?: number;
  /** How fast the line is, in bytes per millisecond. */
  speed?: number;
}

const LARGE = 1_000_000;

export async function startProxy(to: string, { largest = 100_000_000, time = 60_000, speed }: Rules = {}): Promise<Proxy> {
  const pass = async (from: IncomingMessage, response: ServerResponse) => {
    if (proxy.isDown) {
      proxy.broken += 1;
      from.destroy();
      return;
    }
    const size = Number(from.headers["content-length"] ?? 0);
    if (size > largest) {
      proxy.refused += 1;
      from.resume();
      response.writeHead(413).end();
      return;
    }
    let end = Infinity;
    if (size > LARGE && proxy.cuts > 0) {
      proxy.cuts -= 1;
      end = size / 2;
    }
    const { method = "GET", headers } = from;
    const onward = request(new URL(from.url ?? "/", to), { method, headers, agent: false }, (answer) => {
      response.writeHead(answer.statusCode ?? 502, answer.headers);
      answer.pipe(response);
    });
    // `from` does not close it any more after the last byte of the request.
    const { socket } = from;
    const hangUp = () => {
      onward.destroy();
      socket.destroy();
    };
    const timer = setTimeout(() => {
      proxy.broken += 1;
      hangUp();
    }, time);
    onward.on("error", hangUp);
    response.on("close", () => {
      clearTimeout(timer);
      onward.destroy();
    });
    let sent = 0;
    for await (const bytes of from) {
      sent += bytes.length;
      if (sent > end || proxy.isDown) {
        proxy.broken += 1;
        return hangUp();
      }
      if (speed) await sleep(bytes.length / speed);
      if (!onward.write(bytes)) await once(onward, "drain");
    }
    onward.end();
  };
  const http = createServer((from, response) => {
    // Whoever has asked hung up, or this one did.
    pass(from, response).catch(() => from.destroy());
  });
  await new Promise<void>((resolve) => http.listen(0, "localhost", resolve));
  const proxy: Proxy = {
    url: `http://localhost:${(http.address() as AddressInfo).port}`,
    cuts: 0,
    refused: 0,
    broken: 0,
    isDown: false,
    close: () => {
      http.close();
      http.closeAllConnections();
    },
  };
  return proxy;
}
