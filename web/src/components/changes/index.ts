/**
 * Shared change workflow UI (Ingress now; DNS / Gateway adopt it next).
 *
 * - <ChangeProvider> + useChange(): mounted once in app/(app)/layout.tsx.
 * - <ChangeBanner>: full-width bar under the top bar (steps, countdown,
 *   Diff / Roll back / Confirm, then the outcome).
 * - <GatewayChangeDetails>: the side panel of a Gateway change (affected
 *   resources, path evidence, approval, health, what a revert cannot undo).
 * - <SignedApproval>: in that panel, the signer handoff and the passkey.
 * - <ApplyChangeDialog>: the Apply modal for a planned change.
 * - <GatewayApplyDialog>: the same for a Gateway change (`planGatewayChange`).
 * - <ChangeFieldsTable>, <ChangeJsonDiff>: the "What changes" pieces.
 * API client and types: "@/lib/changes".
 */
export {
  ChangeProvider,
  useChange,
  useOptionalChange,
  useChangeCountdown,
  useConfirmGate,
  formatCountdown,
  type ChangeContextValue,
} from "./ChangeProvider";
export { ChangeBanner, ChangeSteps, ChangeStatusPill, ChangeDiffDialog, PendingChangePill } from "./ChangeBanner";
export { GatewayChangeDetails, HealthRegressions } from "./GatewayChangeDetails";
export { ApplyChangeDialog } from "./ApplyChangeDialog";
export { GatewayApplyDialog } from "./GatewayApplyDialog";
export { ChangeFieldsTable, ChangeJsonDiff } from "./ChangeDiff";
