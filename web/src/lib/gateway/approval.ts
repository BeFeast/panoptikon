/**
 * Signed approvals of a Gateway change (docs/ADR-gateway-commit-confirm.md
 * §9.3), independent of React: the request file for `panoptikon-signer`, the
 * approval that comes back, and the confirm with a passkey.
 *
 * Nothing here decides anything. The device builds the statement from its own
 * state and checks the signature against that. These checks only spare the
 * operator a signature that the signer or the device would refuse. Error
 * texts never quote the input, because Core or a file has written it.
 */

// ─── Wire types ────────────────────────────────────────────────────────

/** `Approval` in routerd-protocol/src/transaction.rs. */
export interface Approval {
  key_id: string;
  scheme: "ed25519" | "webauthn";
  /** Standard base64 with padding, like the two below. */
  signature: string;
  authenticator_data?: string;
  client_data?: string;
}

/** `ApprovalStatement` in routerd-protocol/src/transaction.rs. */
export interface ApprovalStatement {
  purpose: string;
  device_id: string;
  store_epoch: string;
  boot_id: string;
  transaction_id: string;
  generation: number;
  base_generation: number;
  document_digest: string;
  plan_digest: string;
  challenge: string;
}

type Json = Record<string, unknown>;

/** `Request` in routerd/src/signer/request.rs. `plan` stays as the device has sent it. */
export interface SignerRequest {
  format: typeof SIGNER_FORMAT;
  plan: Json;
  statement: ApprovalStatement;
}

/** An enrolled passkey: an assertion names the credential, the device wants the key. */
export interface Passkey {
  /** base64url without padding. */
  credential_id: string;
  key_id: string;
  rp_id?: string;
}

/**
 * Optional fields of the change resource. No API sends them yet and the ADR
 * names none of them, so they are provisional until Core exposes them. The
 * request comes whole in `signing_request`, or as `plan` and
 * `approval_statement`.
 */
export interface SigningFields {
  signing_request?: unknown;
  plan?: unknown;
  approval_statement?: unknown;
  /** base64url without padding: SHA-256 of what a signer would sign. */
  webauthn_challenge?: unknown;
  passkeys?: unknown;
}

export interface SigningInfo {
  /** What `panoptikon-signer` can be asked to sign. */
  request: SignerRequest | null;
  /** The plan as the device has signed it, also if there is no request or the plan cannot be approved. */
  plan: Json | null;
  statement: ApprovalStatement | null;
  challenge: string | null;
  /** Empty if the Gateway names none. */
  passkeys: Passkey[];
  /** Why the reported fields cannot be used. */
  error: string | null;
}

// ─── Shapes ────────────────────────────────────────────────────────────

const SIGNER_FORMAT = "panoptikon-signer/request/v1";
const CONFIRM_PURPOSE = "panoptikon-routerd/confirm/v1";

const SHA256 = /^[0-9a-f]{64}$/;
const UUID = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const CHALLENGE = /^[0-9a-f]{32}$/;
const BASE64 = /^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/;
const BASE64URL = /^[A-Za-z0-9_-]+$/;

const text = (pattern: RegExp) => (v: unknown) => typeof v === "string" && pattern.test(v);
const generation = (v: unknown) => Number.isSafeInteger(v) && (v as number) >= 0;

const STATEMENT: Record<keyof ApprovalStatement, (v: unknown) => boolean> = {
  purpose: (v) => v === CONFIRM_PURPOSE,
  device_id: text(UUID),
  store_epoch: text(UUID),
  boot_id: text(UUID),
  transaction_id: text(UUID),
  generation,
  base_generation: generation,
  document_digest: text(SHA256),
  plan_digest: text(SHA256),
  challenge: text(CHALLENGE),
};

const PLAN = [
  "plan_digest", "capability_digest", "base", "valid", "no_change", "affected", "diagnostics",
  "risk", "management_touched", "external_effects", "device_signature",
];

function isObject(v: unknown): v is Json {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function hasExactly(v: Json, required: string[], optional: string[] = []): boolean {
  const known = [...required, ...optional];
  return required.every((k) => Object.hasOwn(v, k)) && Object.keys(v).every((k) => known.includes(k));
}

function toBase64(bytes: Uint8Array): string {
  let binary = "";
  for (const b of bytes) binary += String.fromCharCode(b);
  return btoa(binary);
}

const toBase64Url = (bytes: Uint8Array) => toBase64(bytes).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");

function fromBase64(value: string): Uint8Array<ArrayBuffer> | null {
  if (!BASE64.test(value)) return null;
  const bytes = Uint8Array.from(atob(value), (c) => c.charCodeAt(0));
  // The device refuses a second spelling of the same bytes (stray bits at the end).
  return toBase64(bytes) === value ? bytes : null;
}

function fromBase64Url(value: string): Uint8Array<ArrayBuffer> | null {
  if (!BASE64URL.test(value)) return null;
  const plain = value.replace(/-/g, "+").replace(/_/g, "/");
  return fromBase64(plain.padEnd(Math.ceil(plain.length / 4) * 4, "="));
}

// ─── Request for the signer ────────────────────────────────────────────

const BAD_STATEMENT = "The Gateway sent a confirm statement that this page does not understand.";
const BAD_PLAN = "The Gateway sent a signed plan that this page does not understand.";
const OTHER_CHANGE = "The Gateway sent something to sign that does not belong to this change.";
const NOT_APPROVABLE = "The device says that this plan is not valid or changes nothing, so there is nothing to sign.";
const NOTHING_TO_SIGN = "The Gateway sent a plan of the device, but nothing that could be signed for it.";

function statementOf(v: unknown): ApprovalStatement | null {
  if (!isObject(v) || !hasExactly(v, Object.keys(STATEMENT))) return null;
  const fits = Object.entries(STATEMENT).every(([field, check]) => check(v[field]));
  return fits ? (v as unknown as ApprovalStatement) : null;
}

function planOf(v: unknown): Json | null {
  if (!isObject(v) || !hasExactly(v, PLAN, ["state_diff"])) return null;
  const known =
    isObject(v.base) &&
    isObject(v.device_signature) &&
    Array.isArray(v.diagnostics) &&
    typeof v.valid === "boolean" &&
    typeof v.no_change === "boolean" &&
    (v.state_diff === undefined || typeof v.state_diff === "string");
  return known ? v : null;
}

/** Whether the plan leads to this generation. A statement names both numbers, and so does the change. */
function planLeadsTo(plan: Json, to: { generation?: number | null; base_generation?: number | null }): boolean {
  const base = plan.base as Json;
  const from = to.base_generation ?? base.confirmed_generation;
  const next = to.generation ?? (base.head_generation as number) + 1;
  return base.confirmed_generation === from && base.head_generation === next - 1;
}

/** With `isApprovable`, the comparisons of `Request::verify` that need no key and no digest. */
function planFits(plan: Json, s: ApprovalStatement): boolean {
  return plan.plan_digest === s.plan_digest && (plan.base as Json).store_epoch === s.store_epoch && planLeadsTo(plan, s);
}

function isApprovable(plan: Json): boolean {
  return plan.valid === true && plan.no_change === false && (plan.diagnostics as unknown[]).length === 0;
}

/** What this change offers to sign, or null if the Gateway reports nothing of it. */
export function signingInfo(
  c: SigningFields & { generation?: number | null; base_generation?: number | null },
): SigningInfo | null {
  const whole = c.signing_request ?? null;
  const challenge = c.webauthn_challenge ?? null;
  let plan = c.plan ?? null;
  let statement = c.approval_statement ?? null;
  if (whole === null && plan === null && statement === null && challenge === null) return null;

  const failed = (error: string, known: Json | null = null): SigningInfo => ({
    request: null, plan: known, statement: null, challenge: null, passkeys: [], error,
  });
  if (whole !== null) {
    if (!isObject(whole) || !hasExactly(whole, ["format", "plan", "statement"]) || whole.format !== SIGNER_FORMAT) {
      return failed("The Gateway sent a signing request that this page does not understand.");
    }
    plan = whole.plan ?? null;
    statement = whole.statement ?? null;
    if (plan === null) return failed(BAD_PLAN);
    if (statement === null) return failed(BAD_STATEMENT);
  }
  const s = statement === null ? null : statementOf(statement);
  if (statement !== null && !s) return failed(BAD_STATEMENT);
  const p = plan === null ? null : planOf(plan);
  if (plan !== null && !p) return failed(BAD_PLAN);
  if (s && ((c.generation ?? s.generation) !== s.generation || (c.base_generation ?? s.base_generation) !== s.base_generation)) {
    return failed(OTHER_CHANGE);
  }
  if (p && (!planLeadsTo(p, c) || (s && !planFits(p, s)))) return failed(OTHER_CHANGE);
  if (p && !isApprovable(p)) return failed(NOT_APPROVABLE, p);
  if (p && !s && challenge === null) return failed(NOTHING_TO_SIGN, p);
  if (challenge !== null && (typeof challenge !== "string" || fromBase64Url(challenge)?.length !== 32)) {
    return failed("The Gateway sent a passkey challenge that this page does not understand.", p);
  }
  return {
    request: s && p ? { format: SIGNER_FORMAT, plan: p, statement: s } : null,
    plan: p,
    statement: s,
    challenge: challenge as string | null,
    passkeys: passkeysOf(c.passkeys),
    error: null,
  };
}

/**
 * The file for `panoptikon-signer inspect` and `sign`. Everything but ASCII is
 * escaped: that is the same JSON, and a mark that changes the direction cannot
 * reorder the text in the editor of somebody who opens it.
 */
export function signerRequestText(request: SignerRequest): string {
  const json = JSON.stringify(request, null, 2);
  return `${json.replace(/[\u007f-\uffff]/g, (c) => `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`)}\n`;
}

/** An approval is good for one statement only; a new challenge needs a new one. */
export function approvalBinding(changeId: string, signing: SigningInfo | null | undefined): string {
  const statement = signing?.statement ? canonicalStatement(signing.statement) : "";
  return [changeId, statement, signing?.challenge ?? ""].join("\n");
}

type Bound = { id: string; gateway?: { signing: SigningInfo | null } };

export const bindingOf = (change: Bound) => approvalBinding(change.id, change.gateway?.signing);

/** Whether `change` is still the one, with the same thing to sign, that `binding` was made for. */
export const isBoundTo = (change: Bound | null, binding: string) => change !== null && bindingOf(change) === binding;

// ─── Approval ──────────────────────────────────────────────────────────

/** An approval with all fields has less than 5 KiB. */
export const MAX_APPROVAL = 16 * 1024;

export type ParsedApproval = { ok: true; approval: Approval } | { ok: false; error: string };

/** Read the JSON that `panoptikon-signer sign` writes. */
export function parseApproval(input: string): ParsedApproval {
  if (input.length > MAX_APPROVAL) return { ok: false, error: "This is too long for an approval." };
  let value: unknown;
  try {
    value = JSON.parse(input);
  } catch {
    return { ok: false, error: "This is not JSON. Paste the whole output of panoptikon-signer sign." };
  }
  return checkApproval(value);
}

function checkApproval(value: unknown): ParsedApproval {
  const refuse = (error: string): ParsedApproval => ({ ok: false, error });
  if (!isObject(value)) return refuse("An approval is one JSON object.");
  if (Object.hasOwn(value, "statement")) return refuse("This is the request. Paste the approval that the signer returns.");
  for (const field of ["key_id", "scheme", "signature"]) {
    if (!Object.hasOwn(value, field)) return refuse(`The approval has no ${field}.`);
  }
  if (!hasExactly(value, ["key_id", "scheme", "signature"], ["authenticator_data", "client_data"])) {
    return refuse("The approval has a field that does not belong there.");
  }
  if (!text(SHA256)(value.key_id)) return refuse("key_id has to be 64 lowercase hexadecimal digits.");
  if (value.scheme !== "ed25519" && value.scheme !== "webauthn") return refuse("scheme has to be ed25519 or webauthn.");
  const bytesOf = (field: string, max: number) => {
    const v = value[field];
    return typeof v === "string" && v.length > 0 && v.length <= max ? fromBase64(v) : null;
  };
  const signature = bytesOf("signature", 1024);
  if (!signature) return refuse("signature has to be base64 with padding.");
  if (value.scheme === "ed25519") {
    if (signature.length !== 64) return refuse("An ed25519 signature has 64 bytes.");
    if (Object.hasOwn(value, "authenticator_data") || Object.hasOwn(value, "client_data")) {
      return refuse("authenticator_data and client_data belong to webauthn only.");
    }
  } else if (!bytesOf("authenticator_data", 1024) || !bytesOf("client_data", 2048)) {
    return refuse("A webauthn approval needs authenticator_data and client_data in base64 with padding.");
  }
  return { ok: true, approval: value as unknown as Approval };
}

// ─── Passkey ───────────────────────────────────────────────────────────

/** Canonical JSON (RFC 8785): sorted fields; every value here is ASCII text or a safe integer. */
function canonicalStatement(s: ApprovalStatement): string {
  return JSON.stringify(Object.fromEntries(Object.entries(s).sort(([a], [b]) => (a < b ? -1 : 1))));
}

/** SHA-256 over the domain string, a zero byte and the canonical statement. */
export async function statementChallenge(s: ApprovalStatement): Promise<Uint8Array<ArrayBuffer>> {
  const message = new TextEncoder().encode(`${s.purpose}\0${canonicalStatement(s)}`);
  return new Uint8Array(await crypto.subtle.digest("SHA-256", message));
}

/**
 * The challenge for the browser. The statement decides; a challenge that the
 * Gateway sends next to it has to be the same.
 */
export async function passkeyChallenge(signing: SigningInfo): Promise<Uint8Array<ArrayBuffer>> {
  const sent = signing.challenge ? fromBase64Url(signing.challenge) : null;
  if (!signing.statement) {
    if (!sent) throw new Error("The Gateway sent nothing that a passkey could sign.");
    return sent;
  }
  const own = await statementChallenge(signing.statement);
  if (sent && toBase64Url(sent) !== toBase64Url(own)) {
    throw new Error("The passkey challenge of the Gateway does not belong to this change.");
  }
  return own;
}

/** What decides whether a browser lets this page use a passkey. */
export interface PageContext {
  protocol: string;
  /** As in `location.hostname`: an IPv6 address has brackets. */
  hostname: string;
  isSecureContext: boolean;
  hasCredentials: boolean;
}

export function currentPage(): PageContext {
  return {
    protocol: window.location.protocol,
    hostname: window.location.hostname,
    isSecureContext: window.isSecureContext,
    hasCredentials: typeof navigator.credentials?.get === "function",
  };
}

export type PasskeyBlock = "http" | "ip" | "single_label" | "unsupported";

function isIpAddress(hostname: string): boolean {
  const last = hostname.split(".").at(-1) ?? "";
  // As in routerd: with a number at the end, a browser takes the name for an IPv4 address.
  return hostname.includes(":") || /^(\d+|0x[0-9a-f]*)$/i.test(last);
}

/** `is_domain` in routerd-engine/src/webauthn.rs: the names that a passkey can be enrolled for. */
function isDomain(name: string): boolean {
  const label = /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/;
  const labels = name.split(".");
  return name.length <= 253 && labels.length >= 2 && labels.every((l) => label.test(l)) && !isIpAddress(name);
}

/** Why passkeys cannot be used on this page, or null (ADR §9.3: HTTPS and a full domain name). */
export function passkeyBlock(page: PageContext): PasskeyBlock | null {
  if (isIpAddress(page.hostname)) return "ip";
  if (page.protocol !== "https:") return "http";
  if (!page.hostname.includes(".")) return "single_label";
  return isDomain(page.hostname) && page.isSecureContext && page.hasCredentials ? null : "unsupported";
}

export const PASSKEY_BLOCK_TEXT: Record<PasskeyBlock, string> = {
  http: "This page is open over HTTP. Passkeys work only over HTTPS and with a domain name.",
  ip: "This page is open by IP address. Passkeys work only over HTTPS and with a domain name.",
  single_label: "This page is open by a short name. Passkeys work only over HTTPS and with a full domain name.",
  unsupported: "This browser does not offer passkeys on this page.",
};

function passkeysOf(v: unknown): Passkey[] {
  if (!Array.isArray(v)) return [];
  return v.filter(
    (p): p is Passkey =>
      isObject(p) &&
      typeof p.credential_id === "string" &&
      fromBase64Url(p.credential_id) !== null &&
      text(SHA256)(p.key_id) &&
      (p.rp_id === undefined || (typeof p.rp_id === "string" && isDomain(p.rp_id))),
  );
}

export interface RelyingParty {
  rpId: string;
  keys: Passkey[];
}

/**
 * The passkeys that a browser would use on this host, the closest relying
 * party first. One prompt can ask for one relying party only, so with keys of
 * a parent domain too the operator has to choose.
 */
export function passkeysFor(passkeys: Passkey[], hostname: string): RelyingParty[] {
  const parties = new Map<string, Passkey[]>();
  for (const p of passkeys) {
    const rpId = p.rp_id ?? hostname;
    if (hostname === rpId || hostname.endsWith(`.${rpId}`)) parties.set(rpId, [...(parties.get(rpId) ?? []), p]);
  }
  return Array.from(parties, ([rpId, keys]) => ({ rpId, keys })).sort((a, b) => b.rpId.length - a.rpId.length);
}

/** Ask the browser for a passkey signature over this change. Throws an `Error` with text for the operator. */
export async function signWithPasskey(signing: SigningInfo, own: RelyingParty, timeoutMs: number): Promise<Approval> {
  const challenge = await passkeyChallenge(signing);
  let credential: PublicKeyCredential | null;
  try {
    credential = (await navigator.credentials.get({
      publicKey: {
        challenge,
        rpId: own.rpId,
        allowCredentials: own.keys.map((k) => ({ type: "public-key", id: fromBase64Url(k.credential_id)! })),
        userVerification: "required",
        timeout: timeoutMs,
      },
    })) as PublicKeyCredential | null;
  } catch (e) {
    if (e instanceof DOMException && e.name === "NotAllowedError") {
      throw new Error("The passkey prompt was cancelled or timed out. Nothing was confirmed.");
    }
    throw new Error("The browser could not use a passkey. Nothing was confirmed.");
  }
  const id = credential ? toBase64Url(new Uint8Array(credential.rawId)) : null;
  const key = own.keys.find((k) => k.credential_id === id);
  if (!credential || !key) throw new Error("The browser answered with a passkey that is not enrolled.");
  const response = credential.response as AuthenticatorAssertionResponse;
  const checked = checkApproval({
    key_id: key.key_id,
    scheme: "webauthn",
    signature: toBase64(new Uint8Array(response.signature)),
    authenticator_data: toBase64(new Uint8Array(response.authenticatorData)),
    client_data: toBase64(new Uint8Array(response.clientDataJSON)),
  });
  if (!checked.ok) throw new Error("The passkey made a signature that the device would not accept.");
  return checked.approval;
}
