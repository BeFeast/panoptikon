import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { addCloudflareTunnelRoute, deleteCloudflareTunnelRoute } from "@/lib/api";

const ROUTE = { hostname: "app.example.com", path: "^/a b ", service: "http://192.0.2.1" };

describe("Cloudflare tunnel writes", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("wait longer than the server can need, then ask for a reload", async () => {
    let signal: AbortSignal | undefined;
    vi.stubGlobal(
      "fetch",
      vi.fn((_url: string, init: RequestInit) => {
        signal = init.signal ?? undefined;
        return new Promise((_resolve, reject) => {
          signal?.addEventListener("abort", () =>
            reject(new DOMException("aborted", "AbortError")),
          );
        });
      }),
    );
    const failed = expect(deleteCloudflareTunnelRoute(ROUTE)).rejects.toThrow(
      /may have been made: reload the routes/,
    );
    await vi.advanceTimersByTimeAsync(135_000);
    expect(signal?.aborted).toBe(false);
    await vi.advanceTimersByTimeAsync(20_000);
    await failed;
  });

  it("ask for a reload when a proxy gives up, and show other answers", async () => {
    const answer = (status: number, body: string) =>
      vi.stubGlobal("fetch", vi.fn(async () => new Response(body, { status })));

    answer(504, "<html></html>");
    await expect(addCloudflareTunnelRoute(ROUTE)).rejects.toThrow(/reload the routes/);
    answer(409, JSON.stringify({ message: "already exists" }));
    await expect(addCloudflareTunnelRoute(ROUTE)).rejects.toThrow("API error 409: already exists");
  });

  it("name the exact path and the service that the page shows", async () => {
    const fetch = vi.fn(async (_url: string) => new Response(JSON.stringify({ success: true })));
    vi.stubGlobal("fetch", fetch);
    await deleteCloudflareTunnelRoute(ROUTE);
    const url = new URL(fetch.mock.calls[0][0], "http://localhost");
    expect(url.searchParams.get("path")).toBe(ROUTE.path);
    expect(url.searchParams.get("service")).toBe(ROUTE.service);
  });
});
