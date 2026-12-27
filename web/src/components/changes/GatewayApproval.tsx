"use client";

/**
 * How an operator signs a Gateway change: the request for the standalone
 * `panoptikon-signer`, the approval that it returns, and a passkey
 * (docs/ADR-gateway-commit-confirm.md §9.3). The checks are in
 * `@/lib/gateway/approval`.
 */
import { useEffect, useState } from "react";
import { Check, ClipboardCopy, Download, KeyRound, Upload, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { Textarea } from "@/components/ui/textarea";
import { copyToClipboard } from "@/lib/utils";
import type { Change } from "@/lib/changes";
import {
  bindingOf,
  currentPage,
  MAX_APPROVAL,
  parseApproval,
  PASSKEY_BLOCK_TEXT,
  passkeyBlock,
  passkeysFor,
  signerRequestText,
  signWithPasskey,
  type RelyingParty,
  type SignerRequest,
  type SigningInfo,
} from "@/lib/gateway/approval";
import { confirmGate, needsSignature } from "@/lib/gateway/confirm";
import { useChange, useChangeCountdown } from "./ChangeProvider";

const PASSKEY_TIMEOUT_MS = 120_000;
const CONSOLE = "run ctl confirm on the device console";

function RequestButtons({ request }: { request: SignerRequest }) {
  // No toast: it would cover Roll back and Confirm below.
  const [copied, setCopied] = useState<boolean | null>(null);
  useEffect(() => {
    if (!copied) return;
    const id = setTimeout(() => setCopied(null), 3_000);
    return () => clearTimeout(id);
  }, [copied]);
  const copy = async () => setCopied(await copyToClipboard(signerRequestText(request)));
  const download = () => {
    const url = URL.createObjectURL(new Blob([signerRequestText(request)], { type: "application/json" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = `panoptikon-signing-request-generation-${request.statement.generation}.json`;
    a.click();
    // Safari can drop the download if the URL is gone at once.
    setTimeout(() => URL.revokeObjectURL(url), 1_000);
  };
  return (
    <div className="flex flex-wrap gap-2">
      <Button size="sm" variant="outline" onClick={copy}>
        {copied ? <Check aria-hidden className="h-3.5 w-3.5" /> : <ClipboardCopy aria-hidden className="h-3.5 w-3.5" />}
        <span aria-live="polite">{copied ? "Copied" : "Copy JSON"}</span>
      </Button>
      <Button size="sm" variant="outline" onClick={download}>
        <Download aria-hidden className="h-3.5 w-3.5" />
        Download JSON
      </Button>
      {copied === false && (
        <p role="alert" className="w-full text-xs text-status-offline">
          The browser did not allow the copy. Download the request instead.
        </p>
      )}
    </div>
  );
}

/** `binding`: what the operator is asked to sign here. The key of this element, so it does not change. */
function ApprovalInput({ binding }: { binding: string }) {
  const { attachApproval } = useChange();
  const [draft, setDraft] = useState("");
  const [error, setError] = useState<string | null>(null);

  const take = (text: string) => {
    setDraft(text);
    if (!text.trim()) {
      setError(null);
      return;
    }
    const parsed = parseApproval(text);
    setError(parsed.ok ? null : parsed.error);
    if (parsed.ok) attachApproval(parsed.approval, binding);
  };
  const takeFile = async (file: File | undefined) => {
    if (!file) return;
    if (file.size > MAX_APPROVAL) {
      setError("This is too long for an approval.");
      return;
    }
    take(await file.text());
  };

  return (
    <div className="grid gap-1.5">
      <Label htmlFor="approval-json">Approval from the signer</Label>
      <Textarea
        id="approval-json"
        data-testid="approval-input"
        rows={4}
        spellCheck={false}
        autoComplete="off"
        value={draft}
        onChange={(e) => take(e.target.value)}
        placeholder={'{"key_id": "…", "scheme": "ed25519", "signature": "…"}'}
        aria-invalid={error !== null}
        aria-describedby={error ? "approval-error" : undefined}
        className="font-mono text-xs"
      />
      {error && (
        <p id="approval-error" role="alert" data-testid="approval-error" className="text-xs text-status-offline">
          {error}
        </p>
      )}
      <Button size="sm" variant="outline" asChild className="w-fit focus-within:ring-2 focus-within:ring-mesh-accent/30">
        <label className="cursor-pointer">
          <Upload aria-hidden className="h-3.5 w-3.5" />
          Open approval file
          <input
            type="file"
            accept="application/json,.json"
            data-testid="approval-file"
            className="sr-only"
            onChange={(e) => {
              void takeFile(e.target.files?.[0]);
              e.target.value = "";
            }}
          />
        </label>
      </Button>
    </div>
  );
}

/** Why there is no passkey button, or null if there is one. */
function passkeyProblem(signing: SigningInfo, hasNoValues: boolean): string | null {
  const page = currentPage();
  const block = passkeyBlock(page);
  if (block) return PASSKEY_BLOCK_TEXT[block];
  // The signer refuses such a plan too, and only it can compare the digest of a document.
  if (hasNoValues) return "There are no values of this change to show, so a passkey would sign what nobody can see.";
  if (signing.passkeys.length === 0) return "This Gateway names no enrolled passkey.";
  return passkeysFor(signing.passkeys, page.hostname).length > 0 ? null : "No enrolled passkey belongs to this domain name.";
}

function PasskeyConfirm({ change, signing }: { change: Change; signing: SigningInfo }) {
  const { busy, contactLost, confirmWith } = useChange();
  const remaining = useChangeCountdown();
  const [asking, setAsking] = useState(false);
  const binding = bindingOf(change);
  const [failure, setFailure] = useState<{ binding: string; text: string } | null>(null);
  // What went wrong with an earlier challenge says nothing about this one.
  const error = failure?.binding === binding ? failure.text : null;
  const problem = passkeyProblem(signing, typeof change.gateway?.stateDiff?.text !== "string");
  if (problem) {
    return (
      <p data-testid="passkey-unavailable" className="text-xs">
        {problem} {signing.request ? `Sign the request with panoptikon-signer, or ${CONSOLE}.` : `Instead, ${CONSOLE}.`}
      </p>
    );
  }
  // Everything but the signature has to be there before the browser asks for one.
  const ready = confirmGate(change, remaining, contactLost, true).canConfirm;
  const parties = passkeysFor(signing.passkeys, window.location.hostname);
  const sign = async (party: RelyingParty) => {
    setAsking(true);
    setFailure(null);
    try {
      const timeout = Math.min(remaining ?? PASSKEY_TIMEOUT_MS, PASSKEY_TIMEOUT_MS);
      await confirmWith(await signWithPasskey(signing, party, timeout), binding);
    } catch (e) {
      setFailure({ binding, text: e instanceof Error ? e.message : "The browser could not use a passkey. Nothing was confirmed." });
    } finally {
      setAsking(false);
    }
  };
  return (
    <div className="grid gap-1.5">
      {parties.map((party) => (
        <Button key={party.rpId} size="sm" className="w-fit" disabled={!ready || busy || asking} onClick={() => sign(party)}>
          <KeyRound aria-hidden className="h-3.5 w-3.5" />
          {asking ? "Waiting for the passkey…" : `Confirm with Passkey${parties.length > 1 ? ` of ${party.rpId}` : ""}`}
        </Button>
      ))}
      <p className="text-xs">
        A passkey trusts what this page shows. Only panoptikon-signer checks the signature of the device on the plan.
      </p>
      {error && (
        <p role="alert" data-testid="passkey-error" className="text-xs text-status-offline">
          {error}
        </p>
      )}
    </div>
  );
}

/** What an operator can do about a missing signed approval. Renders nothing if none is needed. */
export function SignedApproval({ change }: { change: Change }) {
  const { approval, attachApproval } = useChange();
  const info = change.gateway;
  if (change.status !== "pending" || !needsSignature(info)) return null;
  const signing = info?.signing;
  if (!signing || signing.error) {
    return (
      <p
        data-testid="signing-unavailable"
        role={signing ? "alert" : undefined}
        className={signing ? "text-xs text-status-offline" : "text-xs"}
      >
        {signing?.error ?? "This Gateway sends nothing that could be signed here."} Instead, {CONSOLE}.
      </p>
    );
  }
  return (
    <div data-testid="signed-approval" className="grid gap-3 rounded-md border border-mesh-border bg-mesh-bg p-3">
      {signing.request && (
        <div className="grid gap-2">
          <h4 className="font-semibold text-mesh-text">Standalone signer</h4>
          <p className="text-xs">
            Take this request to the machine with your key, run{" "}
            <code className="whitespace-nowrap font-mono text-mesh-text">panoptikon-signer --dir DIR sign --request FILE</code> and bring the
            result back.
          </p>
          <RequestButtons request={signing.request} />
          {approval ? (
            <div data-testid="approval-attached" className="flex items-center justify-between gap-2 text-xs text-status-online">
              <span className="min-w-0 break-words">
                Approval attached: {approval.scheme}, key {approval.key_id.slice(0, 12)}. Confirm sends it, and the device
                checks it.
              </span>
              <Button size="sm" variant="ghost" onClick={() => attachApproval(null, bindingOf(change))}>
                <X aria-hidden className="h-3.5 w-3.5" />
                Remove
              </Button>
            </div>
          ) : (
            <ApprovalInput key={bindingOf(change)} binding={bindingOf(change)} />
          )}
        </div>
      )}
      <div className="grid gap-2">
        <h4 className="font-semibold text-mesh-text">Passkey</h4>
        <PasskeyConfirm change={change} signing={signing} />
      </div>
    </div>
  );
}
