/**
 * Shared change workflow UI (Ingress now; DNS / Gateway adopt it next).
 *
 * - <ChangeProvider> + useChange(): mounted once in app/(app)/layout.tsx.
 * - <ChangeBanner>: full-width bar under the top bar (steps, countdown,
 *   Diff / Roll back / Confirm, then the outcome).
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
  formatCountdown,
  type ChangeContextValue,
} from "./ChangeProvider";
export { ChangeBanner, ChangeSteps, ChangeStatusPill, ChangeDiffDialog, PendingChangePill } from "./ChangeBanner";
export { ApplyChangeDialog } from "./ApplyChangeDialog";
export { GatewayApplyDialog } from "./GatewayApplyDialog";
export { ChangeFieldsTable, ChangeJsonDiff } from "./ChangeDiff";
