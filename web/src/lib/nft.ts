/**
 * Readable view of libnftables JSON (`nft -j list ruleset`), as served by
 * the Gateway at `GET /firewall/ruleset`: chains with their rules in nft
 * syntax, the verdict and counters split out, and the WAN exposure
 * (DNAT port forwards and WAN input the Gateway accepts).
 */

type Json = unknown;
type Obj = Record<string, Json>;

const isObj = (v: Json): v is Obj => !!v && typeof v === "object" && !Array.isArray(v);

export interface NftChain {
  family: string;
  table: string;
  name: string;
  hook?: string;
  type?: string;
  prio?: number | string;
  policy?: string;
  rules: NftRule[];
}

export interface NftRule {
  handle?: number;
  /** Matches and statements in nft syntax, without verdict and counter. */
  text: string;
  verdict: string | null;
  packets: number | null;
  bytes: number | null;
  comment: string | null;
  expr: Json[];
}

export interface NftSet {
  family: string;
  table: string;
  name: string;
  type?: string;
  elements: string[];
}

export interface ParsedRuleset {
  chains: NftChain[];
  sets: NftSet[];
}

function value(v: Json): string {
  if (v === null || v === undefined) return "";
  if (typeof v === "string" || typeof v === "number" || typeof v === "boolean") return String(v);
  if (Array.isArray(v)) return v.map(value).join(",");
  if (!isObj(v)) return JSON.stringify(v);
  if ("set" in v) return `{ ${(Array.isArray(v.set) ? v.set : [v.set]).map(value).join(", ")} }`;
  if ("range" in v && Array.isArray(v.range)) return `${value(v.range[0])}-${value(v.range[1])}`;
  if ("prefix" in v && isObj(v.prefix)) return `${value(v.prefix.addr)}/${value(v.prefix.len)}`;
  if ("payload" in v && isObj(v.payload)) {
    const p = v.payload;
    return p.protocol ? `${value(p.protocol)} ${value(p.field)}` : `@${value(p.base)},${value(p.offset)},${value(p.len)}`;
  }
  if ("meta" in v && isObj(v.meta)) return `meta ${value(v.meta.key)}`;
  if ("ct" in v && isObj(v.ct)) return `ct ${value(v.ct.key)}`;
  if ("rt" in v && isObj(v.rt)) return `rt ${value(v.rt.key)}`;
  if ("tcp option" in v && isObj(v["tcp option"])) return `tcp option ${value(v["tcp option"].name)} ${value(v["tcp option"].field)}`;
  if ("elem" in v && isObj(v.elem)) return value(v.elem.val);
  if ("concat" in v && Array.isArray(v.concat)) return v.concat.map(value).join(" . ");
  if ("&" in v || "|" in v) {
    const [op, args] = Object.entries(v)[0];
    return Array.isArray(args) ? args.map(value).join(` ${op} `) : value(args);
  }
  const [k, inner] = Object.entries(v)[0] ?? ["", ""];
  return inner === null ? k : `${k} ${value(inner)}`;
}

function match(m: Obj): string {
  const left = value(m.left);
  const op = typeof m.op === "string" ? m.op : "==";
  let right = value(m.right);
  // nft prints a meta/ct list as comma separated: ct state established,related
  if (Array.isArray(m.right)) right = m.right.map(value).join(",");
  const shownLeft = left.startsWith("meta ") && ["iifname", "oifname", "iif", "oif", "l4proto", "nfproto", "mark"].includes(left.slice(5)) ? left.slice(5) : left;
  if (op === "==" || op === "in") return `${shownLeft} ${right}`;
  return `${shownLeft} ${op} ${right}`;
}

const VERDICTS = ["accept", "drop", "reject", "return", "continue", "queue"];

function statement(e: Obj): { text?: string; verdict?: string; counter?: { packets: number; bytes: number } } {
  const [k, v] = Object.entries(e)[0] ?? ["", null];
  if (k === "match" && isObj(v)) return { text: match(v) };
  if (k === "counter") return { counter: isObj(v) ? { packets: Number(v.packets ?? 0), bytes: Number(v.bytes ?? 0) } : { packets: 0, bytes: 0 } };
  if (VERDICTS.includes(k)) return { verdict: k === "reject" && isObj(v) && v.type ? `reject with ${value(v.type)}` : k };
  if ((k === "jump" || k === "goto") && isObj(v)) return { verdict: `${k} ${value(v.target)}` };
  if (k === "log") return { text: isObj(v) && v.prefix !== undefined ? `log prefix "${value(v.prefix)}"` : "log" };
  if (k === "limit" && isObj(v)) return { text: `limit rate ${value(v.rate)}/${value(v.per)}${v.burst ? ` burst ${value(v.burst)} packets` : ""}` };
  if ((k === "dnat" || k === "snat") && isObj(v)) {
    const addr = v.addr !== undefined ? value(v.addr) : "";
    const port = v.port !== undefined ? `:${value(v.port)}` : "";
    return { text: `${k} to ${addr}${port}`, verdict: k };
  }
  if (k === "masquerade" || k === "redirect") {
    const flags = isObj(v) && Array.isArray(v.flags) ? ` ${v.flags.join(",")}` : "";
    const port = isObj(v) && v.port !== undefined ? ` to :${value(v.port)}` : "";
    return { text: `${k}${port}${flags}`, verdict: k };
  }
  if (k === "mangle" && isObj(v)) return { text: `${value(v.key)} set ${value(v.value)}` };
  if (k === "xt") return { text: "xt (iptables compat)" };
  return { text: v === null ? k : `${k} ${value(v)}` };
}

export function describeRule(expr: Json[]): Pick<NftRule, "text" | "verdict" | "packets" | "bytes"> {
  const parts: string[] = [];
  let verdict: string | null = null;
  let packets: number | null = null;
  let bytes: number | null = null;
  for (const e of expr) {
    if (!isObj(e)) continue;
    const s = statement(e);
    if (s.counter) {
      packets = s.counter.packets;
      bytes = s.counter.bytes;
    }
    if (s.text && !(s.verdict && VERDICTS.includes(s.verdict))) parts.push(s.text);
    if (s.verdict) verdict = s.verdict;
  }
  return { text: parts.join(" "), verdict, packets, bytes };
}

export function parseRuleset(doc: { nftables?: Json[] } | null | undefined): ParsedRuleset {
  const chains: NftChain[] = [];
  const sets: NftSet[] = [];
  const key = (f: Json, t: Json, n: Json) => `${value(f)}/${value(t)}/${value(n)}`;
  const byKey = new Map<string, NftChain>();
  for (const item of doc?.nftables ?? []) {
    if (!isObj(item)) continue;
    if (isObj(item.chain)) {
      const c = item.chain;
      const chain: NftChain = {
        family: value(c.family),
        table: value(c.table),
        name: value(c.name),
        hook: c.hook !== undefined ? value(c.hook) : undefined,
        type: c.type !== undefined ? value(c.type) : undefined,
        prio: typeof c.prio === "number" || typeof c.prio === "string" ? c.prio : undefined,
        policy: c.policy !== undefined ? value(c.policy) : undefined,
        rules: [],
      };
      chains.push(chain);
      byKey.set(key(c.family, c.table, c.name), chain);
    } else if (isObj(item.rule)) {
      const r = item.rule;
      const expr = Array.isArray(r.expr) ? r.expr : [];
      let chain = byKey.get(key(r.family, r.table, r.chain));
      if (!chain) {
        chain = { family: value(r.family), table: value(r.table), name: value(r.chain), rules: [] };
        chains.push(chain);
        byKey.set(key(r.family, r.table, r.chain), chain);
      }
      chain.rules.push({
        handle: typeof r.handle === "number" ? r.handle : undefined,
        comment: typeof r.comment === "string" ? r.comment : null,
        expr,
        ...describeRule(expr),
      });
    } else if (isObj(item.set)) {
      const s = item.set;
      sets.push({
        family: value(s.family),
        table: value(s.table),
        name: value(s.name),
        type: s.type !== undefined ? value(s.type) : undefined,
        elements: Array.isArray(s.elem) ? s.elem.map(value) : [],
      });
    }
  }
  return { chains, sets };
}

/** Plain-words section a chain belongs to. */
export function chainSection(c: NftChain): "input" | "forward" | "nat" | "output" | "other" {
  if (c.type === "nat" || c.hook === "prerouting" || c.hook === "postrouting") return "nat";
  if (c.hook === "input") return "input";
  if (c.hook === "forward") return "forward";
  if (c.hook === "output") return "output";
  return "other";
}

function matches(expr: Json[]): Obj[] {
  return expr.filter(isObj).map((e) => e.match).filter(isObj);
}

function matchValue(expr: Json[], test: (left: string) => boolean): string | null {
  for (const m of matches(expr)) {
    if (test(value(m.left)) && (m.op === undefined || m.op === "==" || m.op === "in")) return Array.isArray(m.right) ? m.right.map(value).join(",") : value(m.right);
  }
  return null;
}

export interface ExposedForward {
  protocol: string;
  port: string;
  target: string;
  comment: string | null;
  packets: number | null;
}

export interface WanExposure {
  forwards: ExposedForward[];
  /** WAN input the Gateway itself accepts (beyond replies). */
  inputAccepts: NftRule[];
  inputPolicy: string | null;
  forwardPolicy: string | null;
}

/** What the internet can reach, judged from the loaded ruleset. */
export function wanExposure(rs: ParsedRuleset, wanIf: string): WanExposure {
  const isWan = (expr: Json[]) => {
    const iif = matchValue(expr, (l) => l === "meta iifname" || l === "meta iif");
    return iif === null || iif.replace(/"/g, "") === wanIf;
  };
  const forwards: ExposedForward[] = [];
  for (const c of rs.chains.filter((c) => c.hook === "prerouting")) {
    for (const r of c.rules) {
      const dnat = r.expr.filter(isObj).map((e) => e.dnat).find(isObj);
      if (!dnat || !isWan(r.expr)) continue;
      const iif = matchValue(r.expr, (l) => l === "meta iifname" || l === "meta iif");
      if (iif === null) continue; // not bound to an interface: not a WAN forward
      const proto =
        matchValue(r.expr, (l) => l === "meta l4proto") ??
        matches(r.expr)
          .map((m) => (isObj(m.left) && isObj(m.left.payload) ? value(m.left.payload.protocol) : ""))
          .find((p) => p === "tcp" || p === "udp" || p === "th") ??
        "any";
      const port = matchValue(r.expr, (l) => l.endsWith(" dport")) ?? "any";
      forwards.push({
        protocol: proto.replace(/[{}\s]/g, "").replace(/,/g, "/"),
        port,
        target: `${dnat.addr !== undefined ? value(dnat.addr) : "?"}${dnat.port !== undefined ? `:${value(dnat.port)}` : ""}`,
        comment: r.comment,
        packets: r.packets,
      });
    }
  }
  const inputChains = rs.chains.filter((c) => c.hook === "input");
  const inputAccepts = inputChains.flatMap((c) =>
    c.rules.filter((r) => {
      if (r.verdict !== "accept") return false;
      const iif = matchValue(r.expr, (l) => l === "meta iifname" || l === "meta iif");
      if (iif === null || iif.replace(/"/g, "") !== wanIf) return false;
      const ct = matchValue(r.expr, (l) => l === "ct state");
      return !(ct && /established|related/.test(ct) && !/new/.test(ct));
    }),
  );
  return {
    forwards,
    inputAccepts,
    inputPolicy: inputChains.find((c) => c.policy)?.policy ?? null,
    forwardPolicy: rs.chains.find((c) => c.hook === "forward" && c.policy)?.policy ?? null,
  };
}
