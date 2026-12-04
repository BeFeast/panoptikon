/**
 * Pure helpers of the Gateway pages: formatting, the nftables JSON reader,
 * a line diff and the client-side WAN sample history.
 */

import type { GatewayStatus, NftRuleset } from "./gateway";

// ─── Formatting ──────────────────────────────────────────────────────────

export function formatDuration(totalSecs: number | null | undefined): string {
  if (totalSecs == null || !Number.isFinite(totalSecs) || totalSecs < 0) return "—";
  const s = Math.floor(totalSecs);
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d > 0) return `${d}d ${h}h ${m}m`;
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m ${s % 60}s`;
  return `${s}s`;
}

export function formatEpoch(epoch: number | null | undefined): string {
  if (!epoch) return "—";
  const d = new Date(epoch * 1000);
  return d.toLocaleString(undefined, {
    year: "numeric",
    month: "short",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

/** "5m ago" relative to `nowSecs` (defaults to the browser clock). */
export function epochAgo(epoch: number | null | undefined, nowSecs = Date.now() / 1000): string {
  if (!epoch) return "never";
  const diff = Math.max(0, nowSecs - epoch);
  if (diff < 60) return `${Math.floor(diff)}s ago`;
  return `${formatDuration(diff).split(" ").slice(0, 2).join(" ")} ago`;
}

export function formatBytesShort(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes)) return "—";
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let v = bytes;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v >= 100 || i === 0 ? v.toFixed(0) : v.toFixed(1)} ${units[i]}`;
}

/** Bits per second from a bytes/s rate. */
export function formatRate(bytesPerSec: number | null | undefined): string {
  if (bytesPerSec == null || !Number.isFinite(bytesPerSec)) return "—";
  const bps = bytesPerSec * 8;
  if (bps < 1000) return `${bps.toFixed(0)} bit/s`;
  if (bps < 1e6) return `${(bps / 1e3).toFixed(1)} kbit/s`;
  if (bps < 1e9) return `${(bps / 1e6).toFixed(1)} Mbit/s`;
  return `${(bps / 1e9).toFixed(2)} Gbit/s`;
}

// ─── WAN health ──────────────────────────────────────────────────────────

export type Health = "up" | "degraded" | "down" | "unknown";

/** Overall WAN health: PPP unit, link and the monitor verdict (worst wins). */
export function wanHealth(wan: GatewayStatus["wan"]): Health {
  if (wan.unit_state !== "active" || !wan.link_up) return "down";
  const m = wan.monitor?.state;
  if (m === "down") return "down";
  if (m === "degraded") return "degraded";
  if (m === "up") return "up";
  return "unknown";
}

export function serviceHealth(activeState: string): Health {
  if (activeState === "active") return "up";
  if (activeState === "activating" || activeState === "reloading" || activeState === "deactivating") {
    return "degraded";
  }
  if (activeState === "failed" || activeState === "inactive") return "down";
  return "unknown";
}

// ─── Client-side sample history ──────────────────────────────────────────

export interface WanSample {
  /** Gateway clock (epoch seconds) of the status snapshot. */
  time: number;
  rxBytes: number | null;
  txBytes: number | null;
  rxRate: number | null;
  txRate: number | null;
  lossPercent: number | null;
  rttMs: number | null;
  state: Health;
}

export const MAX_SAMPLES = 120;

/**
 * Append a status snapshot to the history and compute rx/tx byte rates
 * from the previous one. Counter resets (PPP reconnect) give no rate.
 */
export function appendSample(history: WanSample[], status: GatewayStatus): WanSample[] {
  const prev = history[history.length - 1];
  if (prev && status.time <= prev.time) return history;
  const rx = status.wan.rx_bytes ?? null;
  const tx = status.wan.tx_bytes ?? null;
  const rate = (now: number | null, before: number | null | undefined) => {
    if (!prev || now == null || before == null) return null;
    const dt = status.time - prev.time;
    if (dt <= 0 || now < before) return null;
    return (now - before) / dt;
  };
  const sample: WanSample = {
    time: status.time,
    rxBytes: rx,
    txBytes: tx,
    rxRate: rate(rx, prev?.rxBytes),
    txRate: rate(tx, prev?.txBytes),
    lossPercent: status.wan.monitor?.loss_percent ?? null,
    rttMs: status.wan.monitor?.rtt_avg_ms ?? null,
    state: wanHealth(status.wan),
  };
  const next = [...history, sample];
  return next.length > MAX_SAMPLES ? next.slice(next.length - MAX_SAMPLES) : next;
}

// ─── nftables JSON ───────────────────────────────────────────────────────

export interface NftChain {
  family: string;
  table: string;
  name: string;
  hook?: string;
  type?: string;
  policy?: string;
  prio?: number | string;
}

export interface NftRuleView {
  family: string;
  table: string;
  chain: string;
  handle?: number;
  comment?: string;
  text: string;
  verdict: string;
  packets?: number;
  bytes?: number;
  raw: Record<string, unknown>;
}

export interface ExposedPort {
  protocol: string;
  port: string;
  target: string;
  targetPort: string;
  comment?: string;
}

export interface FirewallView {
  chains: { chain: NftChain; rules: NftRuleView[] }[];
  exposed: ExposedPort[];
}

type J = Record<string, unknown>;
const isObj = (v: unknown): v is J => typeof v === "object" && v !== null && !Array.isArray(v);

/** Render one libnftables expression value (`right` side, addresses, sets). */
export function nftValue(v: unknown): string {
  if (v == null) return "";
  if (typeof v === "string" || typeof v === "number" || typeof v === "boolean") return String(v);
  if (Array.isArray(v)) return v.map(nftValue).join(",");
  if (!isObj(v)) return JSON.stringify(v);
  if ("set" in v) {
    const items = Array.isArray(v.set) ? v.set : [v.set];
    return `{ ${items.map(nftValue).join(", ")} }`;
  }
  if ("prefix" in v && isObj(v.prefix)) return `${nftValue(v.prefix.addr)}/${nftValue(v.prefix.len)}`;
  if ("range" in v && Array.isArray(v.range)) return `${nftValue(v.range[0])}-${nftValue(v.range[1])}`;
  if ("meta" in v && isObj(v.meta)) return `meta ${nftValue(v.meta.key)}`;
  if ("payload" in v && isObj(v.payload)) {
    const p = v.payload;
    return p.protocol ? `${nftValue(p.protocol)} ${nftValue(p.field)}` : `@${nftValue(p.base)},${nftValue(p.offset)},${nftValue(p.len)}`;
  }
  if ("ct" in v && isObj(v.ct)) return `ct ${nftValue(v.ct.key)}`;
  if ("tcp option" in v && isObj(v["tcp option"])) {
    const o = v["tcp option"] as J;
    return `tcp option ${nftValue(o.name)}${o.field ? ` ${nftValue(o.field)}` : ""}`;
  }
  if ("&" in v && Array.isArray(v["&"])) return (v["&"] as unknown[]).map(nftValue).join(" & ");
  if ("|" in v && Array.isArray(v["|"])) return `(${(v["|"] as unknown[]).map(nftValue).join(" | ")})`;
  return JSON.stringify(v);
}

function leftText(left: unknown): string {
  if (isObj(left) && "meta" in left && isObj(left.meta)) {
    const key = nftValue(left.meta.key);
    // `iifname`, `oifname`, `l4proto`, `nfproto` read naturally without "meta".
    return ["iifname", "oifname", "iif", "oif"].includes(key) ? key : `meta ${key}`;
  }
  return nftValue(left);
}

const VERDICTS = ["accept", "drop", "reject", "return", "jump", "goto", "continue", "queue"];

/** One rule's expressions as nft-like text, plus its verdict. */
export function nftRuleText(expr: unknown[]): { text: string; verdict: string; packets?: number; bytes?: number } {
  const parts: string[] = [];
  let verdict = "";
  let packets: number | undefined;
  let bytes: number | undefined;
  for (const e of expr) {
    if (!isObj(e)) continue;
    const [key] = Object.keys(e);
    const val = e[key];
    if (key === "match" && isObj(val)) {
      const op = val.op && val.op !== "==" && val.op !== "in" ? `${nftValue(val.op)} ` : "";
      parts.push(`${leftText(val.left)} ${op}${nftValue(val.right)}`.trim());
    } else if (key === "counter") {
      if (isObj(val)) {
        packets = typeof val.packets === "number" ? val.packets : undefined;
        bytes = typeof val.bytes === "number" ? val.bytes : undefined;
      }
    } else if (VERDICTS.includes(key)) {
      verdict = key;
      const target = isObj(val) && val.target ? ` ${nftValue(val.target)}` : "";
      parts.push(`${key}${target}`);
    } else if (key === "dnat" || key === "snat") {
      verdict = key;
      const v = isObj(val) ? val : {};
      parts.push(`${key} to ${nftValue(v.addr)}${v.port != null ? `:${nftValue(v.port)}` : ""}`);
    } else if (key === "masquerade") {
      verdict = "masquerade";
      const flags = isObj(val) && val.flags ? ` ${nftValue(val.flags)}` : "";
      parts.push(`masquerade${flags}`);
    } else if (key === "mangle" && isObj(val)) {
      parts.push(`${nftValue(val.key)} set ${nftValue(val.value)}`);
    } else if (key === "log") {
      const prefix = isObj(val) && val.prefix ? ` prefix "${nftValue(val.prefix)}"` : "";
      parts.push(`log${prefix}`);
    } else if (key === "limit" && isObj(val)) {
      parts.push(`limit rate ${nftValue(val.rate)}/${nftValue(val.per)}`);
    } else {
      parts.push(`${key} ${nftValue(val)}`.trim());
    }
  }
  return { text: parts.join(" "), verdict, packets, bytes };
}

function matchValue(expr: unknown[], pred: (left: unknown) => boolean): unknown {
  for (const e of expr) {
    if (isObj(e) && isObj(e.match) && pred(e.match.left)) return e.match.right;
  }
  return undefined;
}

const isMetaKey = (key: string) => (left: unknown) =>
  isObj(left) && isObj(left.meta) && left.meta.key === key;
const isPayloadField = (field: string) => (left: unknown) =>
  isObj(left) && isObj(left.payload) && left.payload.field === field;

/** Parse `nft -j list ruleset`: chains with readable rules and WAN DNATs. */
export function parseRuleset(ruleset: NftRuleset | null | undefined, wanIf: string): FirewallView {
  const items = Array.isArray(ruleset?.nftables) ? ruleset!.nftables : [];
  const chains: { chain: NftChain; rules: NftRuleView[] }[] = [];
  const byKey = new Map<string, { chain: NftChain; rules: NftRuleView[] }>();
  const exposed: ExposedPort[] = [];

  for (const item of items) {
    if (isObj(item.chain)) {
      const c = item.chain as J;
      const chain: NftChain = {
        family: String(c.family ?? ""),
        table: String(c.table ?? ""),
        name: String(c.name ?? ""),
        hook: c.hook != null ? String(c.hook) : undefined,
        type: c.type != null ? String(c.type) : undefined,
        policy: c.policy != null ? String(c.policy) : undefined,
        prio: c.prio as number | string | undefined,
      };
      const entry = { chain, rules: [] as NftRuleView[] };
      chains.push(entry);
      byKey.set(`${chain.family}/${chain.table}/${chain.name}`, entry);
    }
  }

  for (const item of items) {
    if (!isObj(item.rule)) continue;
    const r = item.rule as J;
    const expr = Array.isArray(r.expr) ? r.expr : [];
    const { text, verdict, packets, bytes } = nftRuleText(expr);
    const view: NftRuleView = {
      family: String(r.family ?? ""),
      table: String(r.table ?? ""),
      chain: String(r.chain ?? ""),
      handle: typeof r.handle === "number" ? r.handle : undefined,
      comment: typeof r.comment === "string" ? r.comment : undefined,
      text,
      verdict,
      packets,
      bytes,
      raw: r,
    };
    const key = `${view.family}/${view.table}/${view.chain}`;
    let entry = byKey.get(key);
    if (!entry) {
      entry = { chain: { family: view.family, table: view.table, name: view.chain }, rules: [] };
      chains.push(entry);
      byKey.set(key, entry);
    }
    entry.rules.push(view);

    if (verdict === "dnat") {
      const iif = matchValue(expr, isMetaKey("iifname"));
      if (iif !== undefined && nftValue(iif) !== wanIf) continue;
      const dnat = expr.find((e) => isObj(e) && isObj(e.dnat)) as J | undefined;
      const d = (dnat?.dnat ?? {}) as J;
      let protocol = "";
      const dportLeft = expr.find(
        (e) => isObj(e) && isObj(e.match) && isPayloadField("dport")(e.match.left),
      ) as J | undefined;
      if (dportLeft && isObj(dportLeft.match) && isObj((dportLeft.match as J).left)) {
        const payload = ((dportLeft.match as J).left as J).payload as J;
        protocol = payload.protocol === "th" ? "" : nftValue(payload.protocol);
      }
      if (!protocol) {
        const l4 = matchValue(expr, isMetaKey("l4proto"));
        protocol = l4 !== undefined ? nftValue(l4).replace(/[{} ]/g, "").replace(",", "/") : "any";
      }
      const dport = matchValue(expr, isPayloadField("dport"));
      exposed.push({
        protocol,
        port: dport !== undefined ? nftValue(dport) : "any",
        target: nftValue(d.addr),
        targetPort: d.port != null ? nftValue(d.port) : dport !== undefined ? nftValue(dport) : "",
        comment: view.comment,
      });
    }
  }
  return { chains, exposed };
}

export type ChainGroup = "wan-input" | "forward" | "nat" | "other";

export function chainGroup(chain: NftChain): ChainGroup {
  if (chain.type === "nat" || chain.hook === "prerouting" || chain.hook === "postrouting") return "nat";
  if (chain.hook === "input") return "wan-input";
  if (chain.hook === "forward") return "forward";
  return "other";
}

// ─── Line diff ───────────────────────────────────────────────────────────

export interface DiffLine {
  kind: " " | "+" | "-";
  text: string;
}

/** Minimal LCS line diff (inputs are a few hundred lines of JSON). */
export function diffLines(before: string, after: string): DiffLine[] {
  const a = before === "" ? [] : before.split("\n");
  const b = after === "" ? [] : after.split("\n");
  const n = a.length;
  const m = b.length;
  const lcs: number[][] = Array.from({ length: n + 1 }, () => new Array<number>(m + 1).fill(0));
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      lcs[i][j] = a[i] === b[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
    }
  }
  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (a[i] === b[j]) {
      out.push({ kind: " ", text: a[i] });
      i++;
      j++;
    } else if (lcs[i + 1][j] >= lcs[i][j + 1]) {
      out.push({ kind: "-", text: a[i++] });
    } else {
      out.push({ kind: "+", text: b[j++] });
    }
  }
  while (i < n) out.push({ kind: "-", text: a[i++] });
  while (j < m) out.push({ kind: "+", text: b[j++] });
  return out;
}

export type DiffHunk = { kind: "lines"; lines: DiffLine[] } | { kind: "skip"; count: number };

/** Keep changed lines with `context` lines around them; fold the rest. */
export function collapseDiff(lines: DiffLine[], context = 3): DiffHunk[] {
  const keep = new Array<boolean>(lines.length).fill(false);
  lines.forEach((l, i) => {
    if (l.kind === " ") return;
    for (let k = Math.max(0, i - context); k <= Math.min(lines.length - 1, i + context); k++) keep[k] = true;
  });
  const hunks: DiffHunk[] = [];
  let buf: DiffLine[] = [];
  let skip = 0;
  lines.forEach((l, i) => {
    if (keep[i]) {
      if (skip) hunks.push({ kind: "skip", count: skip });
      skip = 0;
      buf.push(l);
    } else {
      if (buf.length) hunks.push({ kind: "lines", lines: buf });
      buf = [];
      skip++;
    }
  });
  if (buf.length) hunks.push({ kind: "lines", lines: buf });
  if (skip) hunks.push({ kind: "skip", count: skip });
  return hunks;
}

/** Stable pretty JSON with sorted object keys, for diffs and export. */
export function stableJson(value: unknown): string {
  const sort = (v: unknown): unknown => {
    if (Array.isArray(v)) return v.map(sort);
    if (isObj(v)) {
      return Object.fromEntries(
        Object.keys(v)
          .sort()
          .map((k) => [k, sort(v[k])]),
      );
    }
    return v;
  };
  return JSON.stringify(sort(value), null, 2);
}
