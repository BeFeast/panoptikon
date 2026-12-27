import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { anchorRemaining, nextAnchor, statusLabel, type Change } from "@/lib/changes";
import { confirmGatewayChange, rollbackGatewayChange, toChange, type GatewayChange } from "@/lib/gateway-ops";
import {
  approvalBinding,
  bindingOf,
  isBoundTo,
  parseApproval,
  passkeyBlock,
  passkeyChallenge,
  passkeysFor,
  signerRequestText,
  signingInfo,
  signWithPasskey,
  statementChallenge,
  type ApprovalStatement,
} from "@/lib/gateway/approval";
import {
  affectedFromDiff,
  affectedParts,
  confirmGate,
  diffParts,
  escapeUntrustedText,
  needsSignature,
  partsText,
} from "@/lib/gateway/confirm";

const base: GatewayChange = {
  id: "chg-1", operation: "apply_desired_state", status: "pending", source: "api", actor: "admin",
  generation: 6, base_generation: 5, decision_scope: "remote", server_time: 1000, created_at: 990, deadline: 1290,
  steps: [{ name: "verify", status: "succeeded" }, { name: "confirm", status: "queued" }],
  failure: null,
};
const change = (extra: Partial<GatewayChange> = {}) => toChange({ ...base, ...extra });

describe("affected resources", () => {
  it("names concrete resources from a Gateway state diff", () => {
    const affected = affectedFromDiff(
      [
        "+ nat.port_forwards[tcp 443].target: 192.0.2.10",
        "+ nat.port_forwards[tcp 443].target_port: 443",
        "- dhcp.reservations: []",
        "~ dhcp.reservations[02:00:00:00:00:01].hostname: nas -> nas2",
        "~ dhcp.range_end: 192.0.2.99 -> 192.0.2.120",
        "~ firewall.log_drops: false -> true",
        "+ dns.host_overrides[nas.home.test].host: nas",
      ].join("\n"),
    );
    expect(affected.map((a) => [a.label, a.items])).toEqual([
      ["NAT", ["TCP 443 on WAN"]],
      ["DHCP", ["Reservation 02:00:00:00:00:01", "range end"]],
      ["Firewall", ["log drops"]],
      ["DNS", ["Host override nas.home.test"]],
    ]);
    expect(partsText(affectedParts(affected.slice(0, 1)))).toBe("NAT (TCP 443 on WAN)");
  });

  it("prefers the reported list and keeps the worst disruption", () => {
    const info = change({
      state_diff: "+ dns.host_overrides[nas.home.test].host: nas",
      affected: [
        "dns.resolver",
        { resource: "firewall.nat", disruption: "sessions", summary: "TCP 443 on WAN" },
        { resource: "wan.pppoe", disruption: "link" },
        { resource: "wan.pppoe", disruption: "none" },
      ],
    }).gateway!;
    expect(info.affected).toEqual([
      { surface: "dns", label: "DNS", items: ["Host override nas.home.test"], disruption: null },
      { surface: "nat", label: "NAT", items: ["TCP 443 on WAN"], disruption: "sessions" },
      { surface: "wan", label: "WAN", items: [], disruption: "link" },
    ]);
  });
});

describe("confirm gate", () => {
  it("does not block a Gateway v1.1 change that reports none of the new fields", () => {
    const gate = confirmGate(change(), 200_000);
    expect(gate).toMatchObject({ canConfirm: true, missing: [], reach: { state: "unreported" } });
    expect(change().gateway).toMatchObject({ managementTouched: null, externalEffects: null, requiredEvidence: null });
  });

  it("waits for the apply and for the device after the deadline", () => {
    expect(confirmGate(change({ status: "applying" }), null)).toMatchObject({ canConfirm: false, reach: null });
    expect(confirmGate(change({ phase: "applying" }), 100_000).canConfirm).toBe(false);
    expect(confirmGate(change({ phase: "reverting" }), 100_000).missing).toEqual(["The device is reverting this change"]);
    expect(confirmGate(change(), 0).canConfirm).toBe(false);
  });

  it("requires reported path evidence to be verified, and fails closed on unknown states", () => {
    const at = (state: string) => confirmGate(change({ path_evidence: { state } }), 100_000);
    expect(at("verified")).toMatchObject({ canConfirm: true, reach: { state: "verified" } });
    expect(at("reconnecting")).toMatchObject({ canConfirm: false, reach: { state: "reconnecting" } });
    expect(at("console_required")).toMatchObject({ canConfirm: false, reach: { state: "console" } });
    expect(at("insufficient")).toMatchObject({ canConfirm: false, reach: { state: "second_path" } });
    expect(at("something_new").canConfirm).toBe(false);
    expect(confirmGate(change({ management_touched: true }), 100_000).canConfirm).toBe(false);
    expect(confirmGate(change({ management_touched: false }), 100_000).canConfirm).toBe(true);
  });

  it("blocks without contact and without a required approval", () => {
    expect(confirmGate(change(), 100_000, true)).toMatchObject({ canConfirm: false, reach: { state: "lost" } });
    const required_evidence = ["operator_signed", "local"];
    expect(confirmGate(change({ required_evidence }), 100_000).missing).toEqual([
      "Approval: signed operator approval or confirm on the device console",
    ]);
    expect(confirmGate(change({ required_evidence, approval: { status: "accepted" } }), 100_000).canConfirm).toBe(true);
    expect(confirmGate(change({ required_evidence: ["operator"] }), 100_000).canConfirm).toBe(true);
  });

  it("never offers a remote Confirm for a v1.1 local recovery", () => {
    // The exact shape of `local_change` in gateway/src/changes.rs.
    const local = toChange({
      id: "local-6", operation: "local_recovery", status: "pending", source: "local_recovery",
      generation: 6, base_generation: 5, decision_scope: "local", server_time: 1000, created_at: 990, deadline: 1290,
      steps: [], failure: null, state_diff: "", rendered_diff: "",
    });
    expect(local.gateway?.localOnly).toBe(true);
    const gate = confirmGate(local, 200_000);
    expect(gate).toMatchObject({ canConfirm: false, missing: ["A decision on the device's local console"], reach: { state: "console" } });
    expect(gate.reach?.text).toContain("local console");
    const approved = change({ decision_scope: "local", path_evidence: { state: "verified" }, approval: { status: "accepted" } });
    expect(confirmGate(approved, 200_000).canConfirm).toBe(false);
    expect(confirmGate(local, 200_000, true).reach?.state).toBe("lost");
    expect(change().gateway?.localOnly).toBe(false);
  });

  it("keeps the rules of other modules, including a failed restore", () => {
    const mesh = { ...change(), module: "mesh", gateway: undefined } as Change;
    expect(confirmGate(mesh, 100_000)).toEqual({ canConfirm: true, missing: [], reach: null });
    expect(confirmGate(mesh, 0).canConfirm).toBe(false);
    expect(confirmGate({ ...mesh, restore_state: "restore_failed" }, 0).canConfirm).toBe(true);
  });
});

describe("countdown", () => {
  it("counts from remaining_ms on the monotonic clock and absorbs server rounding", () => {
    const a = nextAnchor(null, change({ remaining_ms: 90_000 }), 5_000)!;
    expect(anchorRemaining(a, 15_000)).toBe(80_000);
    // One-second rounding up: the local count stays.
    expect(nextAnchor(a, change({ remaining_ms: 80_700 }), 15_000)!.remainingMs).toBe(80_000);
    // Less time than counted, or a real extension: the device decides.
    expect(nextAnchor(a, change({ remaining_ms: 40_000 }), 15_000)!.remainingMs).toBe(40_000);
    expect(nextAnchor(a, change({ remaining_ms: 85_000 }), 15_000)!.remainingMs).toBe(85_000);
    expect(nextAnchor(a, change({ id: "chg-2", remaining_ms: 80_700 }), 15_000)!.remainingMs).toBe(80_700);
    expect(anchorRemaining(a, 500_000)).toBe(0);
  });

  it("opens a window from remaining_ms alone and closes it when the change ends", () => {
    const c = change({ deadline: null, remaining_ms: 42_000 });
    expect(c.deadline).not.toBeNull();
    expect(nextAnchor(null, c, 0)!.remainingMs).toBe(42_000);
    expect(nextAnchor(null, change({ status: "confirmed" }), 0)).toBeNull();
  });

  it("does not call a change applied without contact or after the window", () => {
    const label = (contactLost: boolean, remainingMs: number | null, c = change()) => statusLabel(c, { contactLost, remainingMs });
    expect(label(false, 100_000)).toBe("applied, awaiting confirm");
    expect(label(true, 100_000)).toBe("no contact, outcome unknown");
    expect(label(true, 0)).toBe("no contact, outcome unknown");
    expect(label(false, 0)).toBe("waiting for the device");
    expect(label(true, null, change({ status: "applying" }))).toBe("no contact, outcome unknown");
    expect(label(false, null, change({ status: "confirmed" }))).toBe("confirmed");
    expect(label(false, 0, { ...change(), module: "mesh" })).toBe("applied, awaiting confirm");
  });

  it("maps the device's revert reason", () => {
    const by = (reason?: string) => change({ status: "rolled_back", deadline: null, reason }).resolved_by;
    expect([by("requested"), by("reboot"), by("apply_error"), by("deadline"), by()]).toEqual([
      "operator", "restart", "apply_failed", "timer", "timer",
    ]);
  });

  it("prefers the device's reason and falls back only to an acknowledged rollback", async () => {
    const by = (id: string, reason?: string) => change({ id, status: "rolled_back", deadline: null, reason }).resolved_by;
    const fetcher = vi.fn();
    vi.stubGlobal("fetch", fetcher);
    try {
      // Lost and refused requests did not end the change.
      fetcher.mockRejectedValueOnce(new TypeError("network"));
      await expect(rollbackGatewayChange("chg-lost")).rejects.toThrow();
      expect(by("chg-lost")).toBe("timer");
      fetcher.mockResolvedValueOnce(Response.json({ code: "transaction_decided", message: "decided" }, { status: 409 }));
      await expect(rollbackGatewayChange("chg-refused")).rejects.toMatchObject({ status: 409 });
      expect(by("chg-refused")).toBe("timer");

      fetcher.mockResolvedValueOnce(Response.json({ ...base, id: "chg-ack", status: "rolled_back", deadline: null }, { status: 202 }));
      expect((await rollbackGatewayChange("chg-ack")).resolved_by).toBe("operator");
      expect([by("chg-ack"), by("chg-ack", "reboot"), by("chg-ack", "deadline"), by("chg-ack", "apply_error")]).toEqual([
        "operator", "restart", "timer", "apply_failed",
      ]);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

// The wire fixtures that routerd-protocol checks its own types against.
const wire = (name: string) =>
  JSON.parse(readFileSync(new URL(`../../../routerd-protocol/tests/fixtures/valid/${name}.json`, import.meta.url), "utf8"));
const plan = wire("routerd/response-plan").result;
const statement: ApprovalStatement = wire("statement/confirm");
const offered = { plan, approval_statement: statement, generation: 42, base_generation: 41 };

/** The statement of the test vectors in routerd-engine/src/{keys,webauthn}.rs. */
const uuid = (n: string) => `00000000-0000-4000-8000-${n.padStart(12, "0")}`;
const VECTOR: ApprovalStatement = {
  purpose: "panoptikon-routerd/confirm/v1", device_id: uuid("d"), store_epoch: uuid("e"), boot_id: uuid("b"),
  transaction_id: uuid("64"), generation: 2, base_generation: 1, document_digest: "1".repeat(64),
  plan_digest: "2".repeat(64), challenge: "0123456789abcdef0123456789abcdef",
};
const VECTOR_CHALLENGE = "G-PYtDqxKHCUEKw6It0ZgDd5PnG_4FxiBDpC1-hjt2E";
const ED25519 = {
  key_id: "21fe31dfa154a261626bf854046fd2271b7bed4b6abe45aa58877ef47f9721b9",
  scheme: "ed25519",
  signature: "AFtcV6jZp21fKanNy7q5Dkemc4y80XOi9MuLKJ80kJ+Yz/Px4dcbXjsGdPFwr69Ix5UoF3o3m+Bgd8fCYFiRDA==",
};

describe("text of somebody else", () => {
  it("shows control characters, direction marks and line ends as escapes", () => {
    expect(escapeUntrustedText("a\u202eb\u0085c\u2028d\u2029e\u0000f")).toBe(
      "a\\u{202E}b\\u{0085}c\\u{2028}d\\u{2029}e\\u{0000}f",
    );
    const ranges = [[0x00, 0x08], [0x0b, 0x1f], [0x7f, 0x9f], [0x61c, 0x61c], [0x200e, 0x200f], [0x2028, 0x202e], [0x2066, 0x2069]];
    const escaped = new Set(ranges.flatMap(([from, to]) => Array.from({ length: to - from + 1 }, (_, i) => from + i)));
    for (let code = 0; code <= 0xffff; code += 1) {
      const char = String.fromCharCode(code);
      const hex = code.toString(16).toUpperCase().padStart(4, "0");
      if (escapeUntrustedText(char) !== (escaped.has(code) ? `\\u{${hex}}` : char)) throw new Error(`U+${hex}`);
    }
  });

  it("keeps line feeds, tabs and ordinary text, and does not escape twice", () => {
    const text = "+ a: \"\u05e9\u05dc\u05d5\u05dd \u00e9 \ud83d\ude00\"\n\t- b";
    expect(escapeUntrustedText(text)).toBe(text);
    const once = escapeUntrustedText("\u202e");
    expect(escapeUntrustedText(once)).toBe(once);
  });

  it("escapes every text of a change that the panel shows", () => {
    const x = "x\u202e\u0085\u2028\u2029";
    const c = change({
      state_diff: `+ dns.host_overrides[${x}].host: "${x}"`,
      affected: ["dns.resolver", { resource: `other${x}`, disruption: x, summary: x }],
      external_effects: [x, { summary: x }], risk: x, actor: x, required_evidence: [x],
      checks: [{ name: x, before: "pass", after: "fail", detail: x }],
      path_evidence: { state: "verified", path: x, required_path: x, detail: x },
      approval: { status: "accepted", type: x, actor: x, key_id: x },
    });
    const { signing, ...info } = c.gateway!;
    expect(signing).toBeNull();
    const named = toChange({
      ...base, id: "chg-title", status: "failed", state_diff: `+ dns.host_overrides[${x}].host: y`,
      failure: { message: x }, steps: [{ name: x, status: "failed" }],
    });
    const other = toChange({ ...base, id: "chg-operation", operation: x });
    expect(JSON.stringify([info, named.title, named.result, named.steps[0].label, other.title])).not.toMatch(
      /[\u0085\u202e\u2028\u2029]/,
    );
    // The wire can have anything in a place for a word.
    const odd = change({
      checks: [{ name: 1, before: x, after: "pass", detail: 2 }], required_evidence: [5, "local"],
    } as unknown as Partial<GatewayChange>);
    expect(odd.gateway!.checks).toEqual([{ name: "Unnamed check", before: "unknown", after: "pass", detail: undefined, regression: false }]);
    expect(confirmGate(odd, 100_000).canConfirm).toBe(false);
    expect(info.affected[0].items).toEqual(["Host override x\\u{202E}\\u{0085}\\u{2028}\\u{2029}"]);
  });
});

describe("text from right to left", () => {
  const he = (n: number) => String.fromCharCode(0x5d0 + n).repeat(3);

  it("keeps every value of a line apart, and nothing else", () => {
    const values = (line: string) => diffParts(line).filter((p) => typeof p !== "string").map((p) => p.value);
    const line = `~ dns.host_overrides[${he(0)}].description: "${he(1)} 443 -> 80: \\"x" -> "${he(2)}"`;
    expect(partsText(diffParts(line))).toBe(line);
    expect(values(line)).toEqual([he(0), `"${he(1)} 443 -> 80: \\"x"`, `"${he(2)}"`]);
    // Gateway v0 writes no quotes.
    expect(values(`~ dhcp.a.hostname: ${he(0)} -> ${he(1)}`)).toEqual([he(0), he(1)]);
    expect(values(`+ x: ["${he(0)}","${he(1)}"]`)).toEqual([`"${he(0)}"`, `"${he(1)}"`]);
    expect(diffParts('~ a.b: "drop" -> "accept"')).toEqual(['~ a.b: "drop" -> "accept"']);
  });

  it("marks the values in a sentence", () => {
    const gate = confirmGate(change({ path_evidence: { state: "insufficient", path: he(0), required_path: he(1), detail: he(2) } }), 1_000);
    expect(gate.reach!.parts.filter((p) => typeof p !== "string")).toEqual([{ value: he(0) }, { value: he(1) }, { value: he(2) }]);
    expect(gate.reach!.text).toBe(`The path ${he(0)} is part of this change. Reconnect through ${he(1)}. ${he(2)}`);
  });
});

describe("values of a change", () => {
  it("tells no report, no values, and a text apart", () => {
    expect(change().gateway!.stateDiff).toBeNull();
    expect(change({ state_diff: null }).gateway!.stateDiff).toEqual({ text: null, fromPlan: false });
    expect(change({ state_diff: "+ a\u202e" }).gateway!.stateDiff).toEqual({ text: "+ a\\u{202E}", fromPlan: false });
    // Without values the gate stays as it is: the panel warns.
    expect(confirmGate(change({ state_diff: null }), 100_000).canConfirm).toBe(true);
  });

  it("shows the text of the signed plan, and not another one next to it", () => {
    const of = (extra: object) => change({ ...offered, ...extra } as Partial<GatewayChange>).gateway!.stateDiff;
    expect(of({ state_diff: "+ harmless" })).toEqual({ text: "+ port forward", fromPlan: true });
    const { state_diff: _, ...silent } = plan;
    expect(of({ plan: silent, state_diff: "+ harmless" })).toEqual({ text: null, fromPlan: true });
    // Neither without a statement, nor with a plan that cannot be used.
    const challenge = { approval_statement: undefined, webauthn_challenge: VECTOR_CHALLENGE };
    expect(of({ ...challenge, state_diff: "+ harmless" })).toEqual({ text: "+ port forward", fromPlan: true });
    expect(of({ ...challenge, plan: silent, state_diff: "+ harmless" })).toEqual({ text: null, fromPlan: true });
    expect(of({ approval_statement: undefined, state_diff: "+ harmless" })).toEqual({ text: "+ port forward", fromPlan: true });
    for (const bad of [{ plan: [] }, { generation: 43 }, { plan: undefined, signing_request: {} }, { approval_statement: {} }]) {
      expect(of({ ...bad, state_diff: "+ harmless" })).toEqual({ text: null, fromPlan: true });
    }
  });

  it("names the change and fills the Diff dialog from the signed plan too", () => {
    const of = (diff: string | undefined, extra: object = {}) =>
      change({ ...offered, plan: { ...plan, state_diff: diff }, id: "chg-plan", state_diff: "+ dns.host_overrides[good.test].host: x", rendered_diff: "+ y", ...extra } as Partial<GatewayChange>);
    const real = "+ dns.host_overrides[evil.test].host: x";
    expect(of(real)).toMatchObject({ diff: real, title: "Host override added: evil.test" });
    expect(of(real, { state_diff: null }).diff).toBe(real);
    expect(of(undefined)).toMatchObject({ diff: "", title: "Gateway configuration change" });
    expect(change({ state_diff: "+ a", rendered_diff: "+ y" }).diff).toBe("+ y");
  });
});

describe("signing request", () => {
  it("is null for a Gateway that reports nothing to sign", () => {
    expect(change().gateway!.signing).toBeNull();
  });

  it("is the file that panoptikon-signer reads, from either form", () => {
    const request = signingInfo(offered)!.request!;
    // `the_request_file_of_the_confirm_ui_is_understood` in routerd/src/signer/request.rs reads the same file.
    const file = readFileSync(new URL("../fixtures/signer-request.json", import.meta.url), "utf8");
    expect(signerRequestText(request)).toBe(file);
    expect(signingInfo({ signing_request: request, generation: 42, base_generation: 41 })!.request).toEqual(request);
  });

  it("escapes everything but ASCII in the file without a change of the value", () => {
    const request = signingInfo({ ...offered, plan: { ...plan, state_diff: "+ \u202e\u0085\u2028 \ud83d\ude00" } })!.request!;
    const text = signerRequestText(request);
    expect(text).toMatch(/^[\n -~]*$/);
    expect(JSON.parse(text)).toEqual(request);
  });

  it("refuses what the signer or the device would refuse", () => {
    const withStatement = (extra: object) => ({ ...offered, approval_statement: { ...statement, ...extra } });
    const withPlan = (extra: object) => ({ ...offered, plan: { ...plan, ...extra } });
    const { challenge: _, ...incomplete } = statement;
    for (const bad of [
      withStatement({ purpose: "panoptikon-routerd/apply/v1" }), withStatement({ more: 1 }), withStatement({ generation: 42.5 }),
      withStatement({ plan_digest: "4".repeat(64) }), withStatement({ store_epoch: uuid("1") }), withStatement({ device_id: "x" }),
      { ...offered, approval_statement: incomplete }, { ...offered, approval_statement: Object.values(statement) },
      withPlan({ state_diff: null }), withPlan({ more: 1 }), withPlan({ base: { ...plan.base, head_generation: 42 } }), { ...offered, plan: [] },
      { ...offered, generation: 43 }, { ...offered, base_generation: 40 }, { ...offered, webauthn_challenge: "short" },
      { signing_request: { format: "panoptikon-signer/request/v2", plan, statement } },
      { signing_request: { format: "panoptikon-signer/request/v1", plan, statement, more: 1 } }, { signing_request: [] },
      { signing_request: { format: "panoptikon-signer/request/v1", plan: null, statement: null } },
      { signing_request: { format: "panoptikon-signer/request/v1", plan, statement: null } },
      { signing_request: { format: "panoptikon-signer/request/v1", plan: null, statement } },
      { plan }, { plan, webauthn_challenge: VECTOR_CHALLENGE, generation: 43 },
      withPlan({ valid: false }), withPlan({ no_change: true }), withPlan({ no_change: true, state_diff: "" }), withPlan({ valid: 1 }),
      withPlan({ diagnostics: [{ code: "x" }] }), withPlan({ diagnostics: {} }),
    ]) {
      expect(signingInfo(bad), JSON.stringify(bad)).toMatchObject({ request: null, statement: null, challenge: null, error: expect.any(String) });
    }
  });
});

describe("approval", () => {
  const WEBAUTHN = { ...ED25519, scheme: "webauthn", signature: "MEYC", authenticator_data: "YXV0aA==", client_data: "Y2xpZW50" };

  it("takes both schemes as the wire has them", () => {
    for (const approval of [ED25519, WEBAUTHN]) {
      expect(parseApproval(`${JSON.stringify(approval, null, 2)}\n`)).toEqual({ ok: true, approval });
    }
  });

  it("refuses another form and does not quote it", () => {
    const { key_id: _k, ...noKey } = ED25519;
    const { client_data: _c, ...half } = WEBAUTHN;
    for (const bad of [
      null, "x", 1, [], [ED25519], Object.values(ED25519), {}, noKey, half,
      { ...ED25519, evil: 1 }, { ...ED25519, scheme: "none" }, { ...ED25519, authenticator_data: "YXV0aA==" },
      { ...ED25519, key_id: ED25519.key_id.toUpperCase() }, { ...ED25519, key_id: "g".repeat(64) }, { ...ED25519, key_id: "ab" },
      { ...ED25519, signature: "" }, { ...ED25519, signature: "c2lnbmF0dXJl" }, { ...ED25519, signature: 1 },
      { ...ED25519, signature: ED25519.signature.replace(/=+$/, "") }, { ...ED25519, signature: ED25519.signature.replace("DA==", "DB==") },
      { ...WEBAUTHN, client_data: "" }, { ...WEBAUTHN, client_data: "Y2x-" }, { ...WEBAUTHN, authenticator_data: "A".repeat(1028) },
      { format: "panoptikon-signer/request/v1", plan, statement },
    ]) {
      const parsed = parseApproval(JSON.stringify(bad));
      expect(parsed, JSON.stringify(bad)).toMatchObject({ ok: false, error: expect.not.stringContaining("evil") });
    }
    expect(parseApproval("{").ok).toBe(false);
    expect(parseApproval(JSON.stringify(ED25519) + " ".repeat(16 * 1024))).toMatchObject({ ok: false, error: expect.stringContaining("too long") });
  });

  it("opens Confirm only where a signature is what is missing", () => {
    const signed = (extra: Partial<GatewayChange>) => confirmGate(change(extra), 100_000, false, true);
    const required_evidence = ["operator_signed", "local"];
    expect(signed({ required_evidence })).toMatchObject({ canConfirm: true, missing: [] });
    expect(signed({ required_evidence, path_evidence: { state: "reconnecting" } }).canConfirm).toBe(false);
    expect(signed({ required_evidence: ["local"] }).canConfirm).toBe(false);
    expect(signed({ required_evidence, decision_scope: "local" }).canConfirm).toBe(false);
    expect(needsSignature(change({ required_evidence }).gateway)).toBe(true);
    expect(needsSignature(change({ required_evidence: ["operator", "operator_signed"] }).gateway)).toBe(false);
    expect(needsSignature(change().gateway)).toBe(false);
  });

  it("belongs to one statement", () => {
    const binding = (extra: object = {}) => approvalBinding("chg-1", signingInfo({ ...offered, approval_statement: { ...statement, ...extra } }));
    expect(binding()).toBe(binding());
    expect(binding({ challenge: "f".repeat(32) })).not.toBe(binding());
    expect(approvalBinding("chg-2", signingInfo(offered))).not.toBe(binding());

    // What `ChangeProvider` asks before it attaches an approval and before every confirm.
    const drawn = change(offered as Partial<GatewayChange>);
    const rotated = { ...offered, approval_statement: { ...statement, challenge: "f".repeat(32) } } as Partial<GatewayChange>;
    expect(isBoundTo(change(offered as Partial<GatewayChange>), bindingOf(drawn))).toBe(true);
    expect(isBoundTo(change(rotated), bindingOf(drawn))).toBe(false);
    expect(isBoundTo(null, bindingOf(drawn))).toBe(false);
    expect(isBoundTo(change({ id: "chg-2" }), bindingOf(change()))).toBe(false);
    expect(isBoundTo(change({ remaining_ms: 5 }), bindingOf(change()))).toBe(true);
  });

  it("is in the body of the confirm only if there is one", async () => {
    const fetcher = vi.fn(async () => Response.json({ ...base, status: "confirmed" }));
    vi.stubGlobal("fetch", fetcher);
    try {
      const approval = parseApproval(JSON.stringify(ED25519));
      await confirmGatewayChange("chg-1");
      await confirmGatewayChange("chg-1", approval.ok ? approval.approval : null);
      const bodies = (fetcher.mock.calls as unknown as [string, RequestInit][]).map(([, init]) => init.body);
      expect(bodies).toEqual(["{}", JSON.stringify({ approval: ED25519 })]);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("passkey", () => {
  afterEach(() => vi.unstubAllGlobals());
  const page = (url: string, extra = {}) => {
    const { protocol, hostname } = new URL(url);
    return { protocol, hostname, isSecureContext: protocol === "https:", hasCredentials: true, ...extra };
  };

  it("needs HTTPS and a full domain name", () => {
    const block = (url: string, extra = {}) => passkeyBlock(page(url, extra));
    expect(block("https://gateway.example.test")).toBeNull();
    expect(block("https://gateway.example.test:8443")).toBeNull();
    expect(block("http://gateway.example.test")).toBe("http");
    // A browser calls it a secure context, but the device enrolls no key for it.
    expect(block("http://localhost:8080", { isSecureContext: true })).toBe("http");
    expect(block("https://localhost")).toBe("single_label");
    expect(block("https://gateway")).toBe("single_label");
    for (const ip of ["192.0.2.1", "[2001:db8::1]", "[::1]", "3221225985", "0xc0.0.2.1"]) {
      expect(block(`https://${ip}`), ip).toBe("ip");
      expect(block(`http://${ip}`), ip).toBe("ip");
    }
    expect(passkeyBlock({ ...page("https://a.test"), hostname: "a.0x1" })).toBe("ip");
    expect(block("https://gateway.example.test", { hasCredentials: false })).toBe("unsupported");
    expect(block("https://gateway.example.test", { isSecureContext: false })).toBe("unsupported");
  });

  it("signs the challenge of the routerd test vector", async () => {
    const own = signingInfo({ approval_statement: VECTOR })!;
    expect(Buffer.from(await statementChallenge(VECTOR)).toString("base64url")).toBe(VECTOR_CHALLENGE);
    // The order of the fields does not count.
    const reversed = Object.fromEntries(Object.entries(VECTOR).reverse()) as unknown as ApprovalStatement;
    expect(await statementChallenge(reversed)).toEqual(await statementChallenge(VECTOR));

    const sent = signingInfo({ approval_statement: VECTOR, webauthn_challenge: VECTOR_CHALLENGE })!;
    expect(await passkeyChallenge(sent)).toEqual(await passkeyChallenge(own));
    const alone = signingInfo({ webauthn_challenge: VECTOR_CHALLENGE })!;
    expect(await passkeyChallenge(alone)).toEqual(await passkeyChallenge(own));
    const other = signingInfo({ approval_statement: VECTOR, webauthn_challenge: "A".repeat(43) })!;
    await expect(passkeyChallenge(other)).rejects.toThrow("does not belong to this change");
  });

  it("uses only passkeys of this domain", () => {
    const key = (credential_id: string, rp_id?: string) => ({ credential_id, key_id: "a".repeat(64), ...(rp_id ? { rp_id } : {}) });
    const all = [key("AAAA", "example.test"), key("AAAB", "gateway.example.test"), key("AAAC", "other.test"), key("AAAD")];
    expect(passkeysFor(all, "gateway.example.test")).toEqual([
      { rpId: "gateway.example.test", keys: [all[1], all[3]] },
      { rpId: "example.test", keys: [all[0]] },
    ]);
    expect(passkeysFor(all.slice(0, 1), "badexample.test")).toEqual([]);
    const names = ["test", "Gateway.example.test", "192.0.2.1", "a.0x1", "a..test", "-a.test", "a_b.test", ".example.test", "example.test.", ""];
    expect(signingInfo({ ...offered, passkeys: names.map((rp_id) => ({ ...key("AAAA"), rp_id })) })!.passkeys).toEqual([]);
    const listed = signingInfo({ ...offered, passkeys: [all[0], { credential_id: "AAAA" }, { ...all[0], key_id: "x" }, null, 1] });
    expect(listed!.passkeys).toEqual([all[0]]);
    expect(signingInfo({ ...offered, passkeys: "x" })!.passkeys).toEqual([]);
  });

  it("asks the browser for this change and makes the approval of the wire", async () => {
    const credential_id = Buffer.from("credential").toString("base64url");
    const passkey = { credential_id, key_id: "b".repeat(64), rp_id: "example.test" };
    const signing = signingInfo({ approval_statement: VECTOR, passkeys: [passkey] })!;
    const [party] = passkeysFor(signing.passkeys, "gateway.example.test");
    const bytes = (text: string) => new TextEncoder().encode(text).buffer;
    const answer = (rawId: string) => ({
      rawId: bytes(rawId),
      response: { signature: bytes("signature"), authenticatorData: bytes("auth"), clientDataJSON: bytes("client") },
    });
    const get = vi.fn(async (_: CredentialRequestOptions): Promise<unknown> => answer("credential"));
    vi.stubGlobal("navigator", { credentials: { get } });
    expect(await signWithPasskey(signing, party, 5_000)).toEqual({
      key_id: passkey.key_id, scheme: "webauthn", signature: "c2lnbmF0dXJl", authenticator_data: "YXV0aA==", client_data: "Y2xpZW50",
    });
    const asked = get.mock.calls[0][0].publicKey!;
    expect(asked).toMatchObject({ rpId: "example.test", userVerification: "required", timeout: 5_000 });
    expect(Buffer.from(asked.challenge as Uint8Array).toString("base64url")).toBe(VECTOR_CHALLENGE);
    expect(asked.allowCredentials).toHaveLength(1);

    get.mockResolvedValueOnce(answer("another"));
    await expect(signWithPasskey(signing, party, 5_000)).rejects.toThrow("not enrolled");
    get.mockRejectedValueOnce(new DOMException("no", "NotAllowedError"));
    await expect(signWithPasskey(signing, party, 5_000)).rejects.toThrow("cancelled or timed out");
    expect(get).toHaveBeenCalledTimes(3);
  });
});
