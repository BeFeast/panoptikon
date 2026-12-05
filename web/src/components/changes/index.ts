/**
 * Shared change workflow UI (Ingress and Gateway).
 *
 * - <ChangeProvider> + useChange(): mounted once in app/(app)/layout.tsx.
 * - <ChangeBanner>: full-width bar under the top bar (steps, countdown,
 *   Diff / Roll back / Confirm, then the outcome).
 * - <ApplyChangeDialog>: the Apply modal for a planned change.
 * - <ChangeFieldsTable>, <ChangeJsonDiff>: the "What changes" pieces.
 * API client and types: "@/lib/changes"; Gateway adapter: "@/lib/gateway/changes".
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
export { ChangeFieldsTable, ChangeJsonDiff } from "./ChangeDiff";
