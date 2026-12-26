// Answers as the server would, where there is no Rust. The answers are recorded from the real one, and
// crates/server/tests/web.rs checks that it still gives them.

import { readFileSync } from "node:fs";
import { createServer, type IncomingMessage } from "node:http";
import type { AddressInfo } from "node:net";

export interface Exchange {
  /** For example `GET /web/folder/…`. */
  ask: string;
  headers: Record<string, string>;
  body?: string;
  /** Has one of `text`, `hex` and `file`, which is one of our own files. */
  answer: {
    status: number;
    headers: Record<string, string>;
    text?: string;
    hex?: string;
    file?: string;
  };
}

const recorded: Exchange[] = JSON.parse(
  readFileSync(new URL("recorded.json", import.meta.url), "utf8"),
);

export function find(ask: string, number = 0): Exchange {
  const found = recorded.filter((exchange) => exchange.ask === ask)[number];
  if (!found) throw new Error(`not recorded: ${ask}`);
  return found;
}

export function bodyOf({ answer }: Exchange): Buffer {
  if (answer.file) return readFileSync(new URL(`../${answer.file}`, import.meta.url));
  return answer.hex ? Buffer.from(answer.hex, "hex") : Buffer.from(answer.text ?? "");
}

export interface StandIn {
  port: number;
  /** What the real server was never asked. A test with one of these proves nothing. */
  unknown: string[];
  /** Every request, with the status of the answer. */
  log: string[];
  /** Every upload breaks off before the server has done it, or only the next answer is lost. */
  breakUpload: "before" | "after" | undefined;
  /** The answers for this address are ready, but do not arrive before that. */
  hold: { url: string; until: Promise<void> } | undefined;
  /** Folders that are too large to be recorded, as JSON by id. */
  large: Map<string, string>;
  /** From now on nobody is logged in any more. */
  revoke(): void;
  close(): void;
}

export async function standIn(): Promise<StandIn> {
  const unknown: string[] = [];
  const log: string[] = [];
  // The last one that changed something. What was recorded after it is true now.
  let now = -1;
  const answer = (request: IncomingMessage, body: string): Exchange | undefined => {
    const matches = (exchange: Exchange) =>
      exchange.ask === `${request.method} ${request.url}` &&
      (exchange.body ?? "") === body &&
      ["cookie", "sec-fetch-site", "cloud-file"].every(
        // Our own files are the same for everyone.
        (name) => exchange.answer.file || exchange.headers[name] === request.headers[name],
      );
    let index = recorded.findIndex((exchange, index) => index > now && matches(exchange));
    if (index < 0) index = recorded.findLastIndex(matches);
    const found = recorded[index];
    if (request.method === "POST" && found?.answer.status === 200) now = index;
    return found;
  };
  const large = new Map<string, string>();
  const server = createServer(async (request, response) => {
    let body = "";
    for await (const part of request.setEncoding("utf8")) body += part;
    const breaks = request.url === "/web/upload" ? standIn.breakUpload : undefined;
    if (breaks === "before") {
      request.socket.destroy();
      return;
    }
    if (breaks) standIn.breakUpload = undefined;
    const folder = large.get(request.url?.replace("/web/folder/", "") ?? "");
    if (folder) {
      log.push(`${request.method} ${request.url} large`);
      response.writeHead(200, find("GET /web/folder/" + "0".repeat(32), 2).answer.headers);
      response.end(folder);
      return;
    }
    const found = answer(request, body);
    if (!found) {
      unknown.push(`${request.method} ${request.url} ${JSON.stringify(request.headers)} ${body}`);
      response.writeHead(500).end();
      return;
    }
    log.push(`${found.ask} ${found.answer.status}`);
    if (breaks === "after") {
      request.socket.destroy();
      return;
    }
    const { hold } = standIn;
    if (hold && hold.url === request.url) await hold.until;
    response.writeHead(found.answer.status, found.answer.headers).end(bodyOf(found));
  });
  await new Promise<void>((resolve) => server.listen(0, "localhost", resolve));
  const standIn: StandIn = {
    port: (server.address() as AddressInfo).port,
    unknown,
    log,
    breakUpload: undefined,
    hold: undefined,
    large,
    revoke: () => {
      now = recorded.findLastIndex(({ ask }) => ask === "POST /web/logout");
    },
    close: () => {
      server.close();
      server.closeAllConnections();
    },
  };
  return standIn;
}
