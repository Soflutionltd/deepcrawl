// Network guard: every request deepcrawl sends goes through this file.
//
// - http: and https: only, no credentials in the URL.
// - The host is resolved, and the request is refused when one of its addresses is loopback,
//   private, link-local or otherwise reserved. The check runs inside the socket's DNS lookup,
//   so the address that was checked is the address that is connected to.
// - Redirects are followed by hand, with the same checks at every hop and a cap on hops.
// - Responses are read as a stream and cut at a byte limit, per response and per operation.
// - DEEPCRAWL_ALLOW_PRIVATE=1 lifts the address check (to read your own development server).

import { lookup as dnsLookup, type LookupAddress } from "node:dns";
import * as http from "node:http";
import * as https from "node:https";
import { BlockList, connect as netConnect, isIP, type LookupFunction, type Socket } from "node:net";
import type { Readable } from "node:stream";
import * as zlib from "node:zlib";

export const MAX_REDIRECTS = 5;
const DEFAULT_MAX_RESPONSE_BYTES = 10 * 1024 * 1024;
const DEFAULT_MAX_TOTAL_BYTES = 100 * 1024 * 1024;

const ALLOW_PRIVATE_HINT = "Set DEEPCRAWL_ALLOW_PRIVATE=1 to allow requests to local and private networks.";

/** A request refused by policy (scheme, address, origin), as opposed to one that failed. */
export class RefusedError extends Error {
  override name = "RefusedError";
}

/** One response went over DEEPCRAWL_MAX_RESPONSE_BYTES. */
export class ResponseTooLargeError extends Error {
  override name = "ResponseTooLargeError";
}

/** The operation went over DEEPCRAWL_MAX_TOTAL_BYTES. */
export class BudgetExhaustedError extends Error {
  override name = "BudgetExhaustedError";
}

// ─── Addresses ───────────────────────────────────────────────────────

const blockedV4 = new BlockList();
for (const [prefix, bits] of [
  ["0.0.0.0", 8], // "this network"
  ["10.0.0.0", 8], // private
  ["100.64.0.0", 10], // carrier-grade NAT
  ["127.0.0.0", 8], // loopback
  ["169.254.0.0", 16], // link-local, cloud metadata
  ["172.16.0.0", 12], // private
  ["192.0.0.0", 24], // IETF protocol assignments
  ["192.0.2.0", 24], // documentation
  ["192.168.0.0", 16], // private
  ["198.18.0.0", 15], // benchmarking
  ["198.51.100.0", 24], // documentation
  ["203.0.113.0", 24], // documentation
  ["224.0.0.0", 4], // multicast
  ["240.0.0.0", 4], // reserved, broadcast
] as const) {
  blockedV4.addSubnet(prefix, bits, "ipv4");
}

const blockedV6 = new BlockList();
for (const [prefix, bits] of [
  ["64:ff9b:1::", 48], // local-use NAT64
  ["100::", 64], // discard
  ["2001::", 32], // Teredo
  ["2001:db8::", 32], // documentation
  ["fc00::", 7], // unique local
  ["fe80::", 10], // link-local
  ["fec0::", 10], // site-local (deprecated)
  ["ff00::", 8], // multicast
] as const) {
  blockedV6.addSubnet(prefix, bits, "ipv6");
}

/** The eight 16-bit groups of a valid IPv6 address. */
function ipv6Groups(address: string): number[] {
  let text = address;
  const lastColon = text.lastIndexOf(":");
  const tail = text.slice(lastColon + 1);
  if (tail.includes(".")) {
    const [a, b, c, d] = tail.split(".").map(Number) as [number, number, number, number];
    text = `${text.slice(0, lastColon + 1)}${((a << 8) | b).toString(16)}:${((c << 8) | d).toString(16)}`;
  }
  const [head, rest] = text.split("::") as [string, string | undefined];
  const left = head ? head.split(":") : [];
  const right = rest ? rest.split(":") : [];
  const zeros = rest === undefined ? 0 : 8 - left.length - right.length;
  return [...left, ...Array<string>(zeros).fill("0"), ...right].map((group) => parseInt(group, 16));
}

function v4FromGroups(high: number, low: number): string {
  return `${high >> 8}.${high & 0xff}.${low >> 8}.${low & 0xff}`;
}

/**
 * True when `address` must not be requested: loopback, private, link-local, carrier-grade NAT,
 * multicast, documentation and reserved ranges, in IPv4, in IPv6, and for an IPv4 address carried
 * inside an IPv6 one (mapped, compatible, NAT64, 6to4). Anything that is not an IP address is blocked.
 */
export function isBlockedAddress(address: string): boolean {
  const ip = address.split("%")[0]!;
  const family = isIP(ip);
  if (family === 4) return blockedV4.check(ip, "ipv4");
  if (family !== 6) return true;
  const g = ipv6Groups(ip) as [number, number, number, number, number, number, number, number];
  const firstFiveZero = g[0] === 0 && g[1] === 0 && g[2] === 0 && g[3] === 0 && g[4] === 0;
  if (firstFiveZero && g[5] === 0xffff) return blockedV4.check(v4FromGroups(g[6], g[7]), "ipv4"); // ::ffff:a.b.c.d
  if (firstFiveZero && g[5] === 0) return true; // ::, ::1 and IPv4-compatible ::a.b.c.d
  if (g[0] === 0 && g[1] === 0 && g[2] === 0 && g[3] === 0 && g[4] === 0xffff && g[5] === 0) {
    return blockedV4.check(v4FromGroups(g[6], g[7]), "ipv4"); // IPv4-translated ::ffff:0:a.b.c.d
  }
  if (g[0] === 0x64 && g[1] === 0xff9b && g[2] === 0 && g[3] === 0 && g[4] === 0 && g[5] === 0) {
    return blockedV4.check(v4FromGroups(g[6], g[7]), "ipv4"); // NAT64 64:ff9b::/96
  }
  if (g[0] === 0x2002) return blockedV4.check(v4FromGroups(g[1], g[2]), "ipv4"); // 6to4
  return blockedV6.check(ip, "ipv6");
}

// ─── Policy ──────────────────────────────────────────────────────────

export interface NetworkPolicy {
  /** True when requests to loopback, private and reserved addresses are allowed. */
  allowPrivate: boolean;
  isBlocked: (address: string) => boolean;
}

/** The policy in force: closed unless DEEPCRAWL_ALLOW_PRIVATE=1. */
export function currentPolicy(): NetworkPolicy {
  return { allowPrivate: process.env.DEEPCRAWL_ALLOW_PRIVATE === "1", isBlocked: isBlockedAddress };
}

function refuseAddress(host: string, address: string): RefusedError {
  const what = host === address ? `${host} is` : `${host} resolves to ${address},`;
  return new RefusedError(`Refused: ${what} a loopback, private or reserved address. ${ALLOW_PRIVATE_HINT}`);
}

/**
 * Parses a URL and applies the checks that need no network: http or https only, no credentials,
 * and no blocked address written as the host. The URL parser has already turned decimal, octal
 * and hexadecimal IPv4 forms (http://2130706433, http://0x7f.1) into dotted form.
 */
export function assertUrlAllowed(rawUrl: string, policy: NetworkPolicy = currentPolicy()): URL {
  let url: URL;
  try {
    url = new URL(rawUrl);
  } catch {
    throw new RefusedError(`Refused: "${rawUrl}" is not a valid URL.`);
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") {
    throw new RefusedError(`Refused: only http and https URLs are fetched, not "${url.protocol}" (${rawUrl}).`);
  }
  if (url.username || url.password) {
    throw new RefusedError(`Refused: URLs with a user name or password are not fetched (${url.origin}).`);
  }
  const host = url.hostname.replace(/^\[|\]$/g, "");
  if (isIP(host) && !policy.allowPrivate && policy.isBlocked(host)) throw refuseAddress(host, host);
  return url;
}

/**
 * A DNS lookup for http.request and net.connect that fails when one of the addresses of the host
 * is blocked. The socket connects to the addresses this function returns, so a host cannot pass
 * the check with one address and be reached at another.
 */
export function guardedLookup(policy: NetworkPolicy = currentPolicy()): LookupFunction {
  return (hostname, options, callback) => {
    dnsLookup(hostname, { ...options, all: true }, (error, addresses: LookupAddress[]) => {
      if (error) return callback(error, "", 0);
      if (addresses.length === 0) return callback(new Error(`No address found for ${hostname}`), "", 0);
      if (!policy.allowPrivate) {
        const blocked = addresses.find((entry) => policy.isBlocked(entry.address));
        if (blocked) return callback(refuseAddress(hostname, blocked.address), "", 0);
      }
      if (options.all) return callback(null, addresses);
      callback(null, addresses[0]!.address, addresses[0]!.family);
    });
  };
}

/** Resolves the host of `rawUrl` and throws a RefusedError when the URL or one of its addresses is blocked. */
export async function assertUrlResolvesAllowed(rawUrl: string, policy: NetworkPolicy = currentPolicy()): Promise<URL> {
  const url = assertUrlAllowed(rawUrl, policy);
  const host = url.hostname.replace(/^\[|\]$/g, "");
  if (isIP(host)) return url;
  await new Promise<void>((resolve, reject) => {
    guardedLookup(policy)(host, { all: true }, (error) => (error ? reject(error) : resolve()));
  });
  return url;
}

// ─── Size limits ─────────────────────────────────────────────────────

function positiveIntFromEnv(name: string, fallback: number): number {
  const raw = process.env[name];
  if (raw === undefined || raw === "") return fallback;
  if (!/^\d+$/.test(raw) || Number(raw) <= 0 || !Number.isSafeInteger(Number(raw))) {
    throw new Error(`Invalid ${name}="${raw}": expected a positive whole number of bytes.`);
  }
  return Number(raw);
}

export interface SizeLimits {
  maxResponseBytes: number;
  maxTotalBytes: number;
}

/** Limits from DEEPCRAWL_MAX_RESPONSE_BYTES (default 10 MiB) and DEEPCRAWL_MAX_TOTAL_BYTES (default 100 MiB). */
export function readSizeLimits(): SizeLimits {
  return {
    maxResponseBytes: positiveIntFromEnv("DEEPCRAWL_MAX_RESPONSE_BYTES", DEFAULT_MAX_RESPONSE_BYTES),
    maxTotalBytes: positiveIntFromEnv("DEEPCRAWL_MAX_TOTAL_BYTES", DEFAULT_MAX_TOTAL_BYTES),
  };
}

/** Bytes one operation (one tool call) may still download. */
export class ByteBudget {
  used = 0;
  constructor(readonly limit: number) {}
  get remaining(): number {
    return this.limit - this.used;
  }
  exhausted(): BudgetExhaustedError {
    return new BudgetExhaustedError(
      `Stopped: this operation reached its download limit of ${this.limit} bytes (DEEPCRAWL_MAX_TOTAL_BYTES).`,
    );
  }
}

// ─── Fetch ───────────────────────────────────────────────────────────

export interface FetchOptions {
  timeoutMs: number;
  headers: Record<string, string>;
  /** Limit for this response, in bytes after decompression. */
  maxBytes: number;
  budget?: ByteBudget;
  /** When set, the URL and every redirect must stay on this origin. */
  stayOnOrigin?: string;
  policy?: NetworkPolicy;
}

export interface FetchedResponse {
  status: number;
  finalUrl: string;
  body: Buffer;
}

function requestOnce(url: URL, headers: Record<string, string>, policy: NetworkPolicy, signal: AbortSignal): Promise<http.IncomingMessage> {
  return new Promise((resolve, reject) => {
    const send = url.protocol === "https:" ? https.request : http.request;
    const request = send(url, { method: "GET", headers, lookup: guardedLookup(policy), agent: false, signal }, resolve);
    request.on("error", reject);
    request.end();
  });
}

function readBody(response: http.IncomingMessage, maxBytes: number, budget: ByteBudget | undefined): Promise<Buffer> {
  const tooLarge = () =>
    new ResponseTooLargeError(`Response larger than ${maxBytes} bytes (DEEPCRAWL_MAX_RESPONSE_BYTES): reading stopped, nothing kept.`);

  return new Promise((resolve, reject) => {
    const fail = (error: Error) => {
      response.destroy();
      reject(error);
    };
    const encoding = (response.headers["content-encoding"] ?? "").toLowerCase();
    const declared = Number(response.headers["content-length"]);
    if (!encoding && declared > maxBytes) return fail(tooLarge());
    if (!encoding && budget && declared > budget.remaining) return fail(budget.exhausted());

    let stream: Readable = response;
    if (encoding === "gzip" || encoding === "x-gzip") stream = response.pipe(zlib.createGunzip());
    else if (encoding === "deflate") stream = response.pipe(zlib.createInflate());
    else if (encoding === "br") stream = response.pipe(zlib.createBrotliDecompress());

    // Counted after decompression, chunk by chunk: a small compressed body cannot expand past the limits.
    const chunks: Buffer[] = [];
    let size = 0;
    stream.on("data", (chunk: Buffer) => {
      size += chunk.length;
      if (budget) budget.used += chunk.length;
      if (size > maxBytes) return fail(tooLarge());
      if (budget && budget.remaining < 0) return fail(budget.exhausted());
      chunks.push(chunk);
    });
    stream.on("end", () => resolve(Buffer.concat(chunks)));
    stream.on("error", fail);
    if (stream !== response) response.on("error", fail);
  });
}

/**
 * GET `rawUrl` with the checks of this file at every hop. Rejects with a RefusedError when the
 * policy forbids the request, a ResponseTooLargeError or BudgetExhaustedError when a size limit
 * is reached, and a plain Error for a time-out, a network failure or too many redirects.
 * Any HTTP status is returned as it is; the caller decides what a 404 means.
 */
export async function fetchGuarded(rawUrl: string, options: FetchOptions): Promise<FetchedResponse> {
  const policy = options.policy ?? currentPolicy();
  if (options.budget && options.budget.remaining <= 0) throw options.budget.exhausted();
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), options.timeoutMs);
  try {
    let current = rawUrl;
    for (let hop = 0; ; hop++) {
      const url = assertUrlAllowed(current, policy);
      if (options.stayOnOrigin && url.origin !== options.stayOnOrigin) {
        throw new RefusedError(`Refused: ${url.href} is outside ${options.stayOnOrigin}${hop > 0 ? ` (redirect from ${rawUrl})` : ""}.`);
      }
      const response = await requestOnce(url, options.headers, policy, controller.signal);
      const status = response.statusCode ?? 0;
      const location = response.headers.location;
      if (status >= 300 && status < 400 && location) {
        response.destroy();
        if (hop >= MAX_REDIRECTS) throw new Error(`Too many redirects (more than ${MAX_REDIRECTS}) from ${rawUrl}`);
        current = new URL(location, url).href;
        continue;
      }
      const body = await readBody(response, options.maxBytes, options.budget);
      return { status, finalUrl: url.href, body };
    }
  } catch (error) {
    if (controller.signal.aborted) throw new Error(`Timed out after ${options.timeoutMs} ms: ${rawUrl}`);
    throw error;
  } finally {
    clearTimeout(timer);
  }
}

// ─── Guard proxy for the headless browser ────────────────────────────

export interface GuardProxy {
  /** http://127.0.0.1:<port>, to give to the browser as its proxy. */
  url: string;
  /** The refusal message for a URL the proxy refused, if it did. */
  refusalFor(url: string): string | undefined;
  /** True once the operation's download limit was reached and the proxy cut its connections. */
  budgetExhausted(): boolean;
  close(): Promise<void>;
}

/**
 * A forward proxy on 127.0.0.1 for one browser session. A browser resolves names and follows
 * redirects on its own, so its traffic is sent through here: every request (page, redirect,
 * subresource, WebSocket) gets the same URL and address checks as fetchGuarded, and the bytes
 * that come back count against the operation's budget.
 */
export function startGuardProxy(policy: NetworkPolicy, budget: ByteBudget): Promise<GuardProxy> {
  const refusals = new Map<string, string>();
  const sockets = new Set<Socket>();
  let exhausted = false;

  const track = (socket: Socket) => {
    sockets.add(socket);
    socket.on("close", () => sockets.delete(socket));
  };
  const count = (bytes: number) => {
    budget.used += bytes;
    if (budget.remaining >= 0 || exhausted) return;
    exhausted = true;
    for (const socket of sockets) socket.destroy();
  };
  const refuse = (target: string, error: unknown): string => {
    const message = error instanceof Error ? error.message : String(error);
    if (error instanceof RefusedError) refusals.set(target, message);
    return message;
  };

  const server = http.createServer((clientRequest, clientResponse) => {
    const target = clientRequest.url ?? "";
    const reply = (status: number, message: string) => {
      if (!clientResponse.headersSent) clientResponse.writeHead(status, { "content-type": "text/plain; charset=utf-8" });
      clientResponse.end(message);
    };
    let url: URL;
    try {
      if (exhausted) throw budget.exhausted();
      url = assertUrlAllowed(target, policy);
      if (url.protocol !== "http:") throw new RefusedError(`Refused: ${target} was sent to the proxy without a tunnel.`);
    } catch (error) {
      return reply(403, refuse(target, error));
    }
    const headers = { ...clientRequest.headers };
    delete headers["proxy-connection"];
    delete headers["proxy-authorization"];
    const upstream = http.request(url, { method: clientRequest.method, headers, lookup: guardedLookup(policy), agent: false }, (upstreamResponse) => {
      clientResponse.writeHead(upstreamResponse.statusCode ?? 502, upstreamResponse.headers);
      upstreamResponse.on("data", (chunk: Buffer) => count(chunk.length));
      upstreamResponse.on("error", () => clientResponse.destroy());
      upstreamResponse.pipe(clientResponse);
    });
    upstream.on("socket", track);
    // A refusal is answered, so that it can be reported; any other failure closes the connection,
    // and the browser sees a network error instead of a page made up by the proxy.
    upstream.on("error", (error) => {
      if (error instanceof RefusedError) reply(403, refuse(url.href, error));
      else clientResponse.destroy();
    });
    clientRequest.on("error", () => upstream.destroy());
    clientResponse.on("error", () => upstream.destroy());
    clientResponse.on("close", () => upstream.destroy());
    clientRequest.pipe(upstream);
  });

  server.on("connection", track);

  server.on("connect", (request, clientSocket: Socket, head: Buffer) => {
    const target = request.url ?? "";
    const reject = (error: unknown) => {
      refuse(`https://${target}`, error);
      clientSocket.end("HTTP/1.1 403 Forbidden\r\n\r\n");
    };
    let url: URL;
    try {
      if (exhausted) throw budget.exhausted();
      url = assertUrlAllowed(`https://${target}`, policy);
    } catch (error) {
      return reject(error);
    }
    const upstream = netConnect({ host: url.hostname.replace(/^\[|\]$/g, ""), port: Number(url.port || 443), lookup: guardedLookup(policy) });
    track(upstream);
    upstream.once("connect", () => {
      clientSocket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
      upstream.write(head);
      upstream.on("data", (chunk: Buffer) => count(chunk.length));
      upstream.pipe(clientSocket);
      clientSocket.pipe(upstream);
    });
    upstream.on("error", (error) => {
      if (upstream.connecting || !clientSocket.bytesWritten) reject(error);
      else clientSocket.destroy();
    });
    clientSocket.on("error", () => upstream.destroy());
    clientSocket.on("close", () => upstream.destroy());
  });

  return new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      if (address === null || typeof address === "string") return reject(new Error("The guard proxy did not get a port."));
      resolve({
        url: `http://127.0.0.1:${address.port}`,
        refusalFor: (url) => refusals.get(url),
        budgetExhausted: () => exhausted,
        close: () =>
          new Promise<void>((done) => {
            for (const socket of sockets) socket.destroy();
            server.close(() => done());
          }),
      });
    });
  });
}
