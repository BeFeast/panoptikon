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

function statementOf(v: unknown): ApprovalStatement | null {
  if (!isObject(v) || !hasExactly(v, Object.keys(STATEMENT))) return null;
  const fits = Object.entries(STATEMENT).every(([field, check]) => check(v[field]));
  return fits ? (v as unknown as ApprovalStatement) : null;
}

function planOf(v: unknown): Json | null {
  if (!isObject(v) || !hasExactly(v, PLAN, ["state_diff"])) return null;
  const known = isObject(v.base) && isObject(v.device_signature) && (v.state_diff === undefined || typeof v.state_diff === "string");
  return known ? v : null;
}

/** The comparisons of `Request::verify` that need no key and no digest. */
function planFits(plan: Json, s: ApprovalStatement): boolean {
  const base = plan.base as Json;
  return (
    plan.plan_digest === s.plan_digest &&
    base.store_epoch === s.store_epoch &&
    base.confirmed_generation === s.base_generation &&
    base.head_generation === s.generation - 1
  );
}

/** What this change offers to sign, or null if the Gateway reports nothing of it. */
export function signingInfo(
  c: SigningFields & { generation?: number | null; base_generation?: number | null },
): SigningInfo | null {
  const whole = c.signing_request ?? null;
  const challenge = c.webauthn_challenge ?? null;
  let plan = c.plan ?? null;
  let statement = c.approval_statement ?? null;
  if (whole === null && statement === null && challenge === null) return null;

  const failed = (error: string): SigningInfo => ({ request: null, statement: null, challenge: null, passkeys: [], error });
  if (whole !== null) {
    if (!isObject(whole) || !hasExactly(whole, ["format", "plan", "statement"]) || whole.format !== SIGNER_FORMAT) {
      return failed("The Gateway sent a signing request that this page does not understand.");
    }
    plan = whole.plan ?? null;
    statement = whole.statement ?? null;
  }
  const s = statement === null ? null : statementOf(statement);
  if (statement !== null && !s) return failed(BAD_STATEMENT);
  const p = plan === null ? null : planOf(plan);
  if (plan !== null && !p) return failed(BAD_PLAN);
  if (s && ((c.generation ?? s.generation) !== s.generation || (c.base_generation ?? s.base_generation) !== s.base_generation)) {
    return failed(OTHER_CHANGE);
  }
  if (s && p && !planFits(p, s)) return failed(OTHER_CHANGE);
  if (challenge !== null && (typeof challenge !== "string" || fromBase64Url(challenge)?.length !== 32)) {
    return failed("The Gateway sent a passkey challenge that this page does not understand.");
  }
  return {
    request: s && p ? { format: SIGNER_FORMAT, plan: p, statement: s } : null,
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

// ─── Approval ──────────────────────────────────────────────────────────

export type ParsedApproval = { ok: true; approval: Approval } | { ok: false; error: string };

/** Read the JSON that `panoptikon-signer sign` writes. */
export function parseApproval(input: string): ParsedApproval {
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

/** Why passkeys cannot be used on this page, or null (ADR §9.3: HTTPS and a full domain name). */
export function passkeyBlock(page: PageContext): PasskeyBlock | null {
  if (isIpAddress(page.hostname)) return "ip";
  if (page.protocol !== "https:") return "http";
  if (!/^[a-z0-9-]+(\.[a-z0-9-]+)+$/i.test(page.hostname)) return "single_label";
  return page.isSecureContext && page.hasCredentials ? null : "unsupported";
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
      (p.rp_id === undefined || typeof p.rp_id === "string"),
  );
}

/** The passkeys that a browser would use on this host. One prompt can ask for one relying party only. */
export function passkeysFor(passkeys: Passkey[], hostname: string): { rpId: string; keys: Passkey[] } | null {
  const rpOf = (p: Passkey) => p.rp_id ?? hostname;
  const usable = passkeys.filter((p) => hostname === rpOf(p) || hostname.endsWith(`.${rpOf(p)}`));
  if (usable.length === 0) return null;
  const rpId = usable.map(rpOf).reduce((a, b) => (b.length > a.length ? b : a));
  return { rpId, keys: usable.filter((p) => rpOf(p) === rpId) };
}

/** Ask the browser for a passkey signature over this change. Throws an `Error` with text for the operator. */
export async function signWithPasskey(signing: SigningInfo, hostname: string, timeoutMs: number): Promise<Approval> {
  const own = passkeysFor(signing.passkeys, hostname);
  if (!own) throw new Error("No enrolled passkey belongs to this domain name.");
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
