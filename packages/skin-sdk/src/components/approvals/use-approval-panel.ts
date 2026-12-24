import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { SkinSdkClient } from "../../ipc.js";
import { useSkinClient } from "../../sdk-context.js";
import type {
  AccessRequestView,
  ApprovalKind,
  ApprovalSubject,
  BrowserTakeoverView,
  McpRequestView,
  PackageChangeItem,
  PendingConfigTrustItem,
  SelfUpdateView,
  UpstreamPrReview,
  WorkflowApprovalItem,
} from "../../types.js";
import { approvalBelongsTo, useApprovals } from "./approvals-store.js";

/** One item of the panel, with the key that Core gives it in `approvals_state`. */
export type ApprovalEntry =
  | { key: string; kind: "self_update"; item: SelfUpdateView }
  | { key: string; kind: "package"; item: PackageChangeItem }
  | { key: string; kind: "config"; item: PendingConfigTrustItem }
  | { key: string; kind: "workflow"; item: WorkflowApprovalItem }
  | { key: string; kind: "upstream_pr"; item: UpstreamPrReview }
  | { key: string; kind: "access"; item: AccessRequestView }
  | { key: string; kind: "browser_takeover"; item: BrowserTakeoverView }
  | { key: string; kind: "mcp_request"; item: McpRequestView };

type EntryOf<K extends ApprovalKind> = Extract<ApprovalEntry, { kind: K }>;

interface KindSpec<K extends ApprovalKind> {
  list(client: SkinSdkClient): Promise<Array<EntryOf<K>["item"]>>;
  /** The same key as Core makes in `approval_inbox.rs`. */
  key(item: EntryOf<K>["item"]): string;
}

/** Every kind of item: the call that lists it and its key. In the order the panel shows them. */
const KINDS: { [K in ApprovalKind]: KindSpec<K> } = {
  self_update: {
    list: (client) => client.self_update_list(),
    key: (view) => `self-update:${view.request.id}`,
  },
  access: {
    list: (client) => client.access_requests_pending(),
    key: (request) => `access:${request.id}`,
  },
  browser_takeover: {
    list: (client) => client.browser_takeovers_pending(),
    key: (item) => `browser-takeover:${item.request_id}`,
  },
  mcp_request: {
    list: (client) => client.mcp_requests_pending(),
    key: (item) => `mcp-request:${item.request_id}`,
  },
  package: {
    list: (client) => client.approval_list_pending(),
    key: (item) => `package:${item.req_id}`,
  },
  workflow: {
    list: (client) => client.workflow_approvals_list(),
    key: (item) => `workflow:${item.run_id}/${item.step_id}`,
  },
  upstream_pr: {
    list: (client) => client.upstream_prs_pending(),
    key: (item) => `upstream-pr:${item.request_id}`,
  },
  config: {
    list: (client) => client.config_trust_list_pending(),
    key: (item) => `config:${item.config_path}:${item.sha256}`,
  },
};

const KIND_ORDER = Object.keys(KINDS) as ApprovalKind[];

/** The key of a list item of `kind`: the key that Core gives it in `approvals_state`. */
export function approvalKey<K extends ApprovalKind>(kind: K, item: EntryOf<K>["item"]): string {
  return KINDS[kind].key(item);
}

async function listKind<K extends ApprovalKind>(
  client: SkinSdkClient,
  kind: K,
): Promise<ApprovalEntry[]> {
  const spec = KINDS[kind];
  const items = (await spec.list(client)) ?? [];
  return items.map((item) => ({ key: spec.key(item), kind, item }) as ApprovalEntry);
}

export interface ApprovalPanelState {
  /** The items that wait in this context, and items whose decision runs or shows its result. */
  entries: ApprovalEntry[];
  /** A list that could not be read, by kind. */
  errors: Array<{ kind: ApprovalKind; message: string }>;
  /** Reads every list again. */
  reload(): Promise<void>;
  /**
   * Keeps the entry `key` on the panel while `on`, also after it no longer waits: a decision
   * runs, or its result or error is on the card. Release it to let it go.
   */
  hold(entry: ApprovalEntry, on: boolean): void;
}

/**
 * The items that wait for the user in the context `subject`, read with the approval calls.
 * Core's `bs://approvals` event says which keys wait where; the items come from the list calls
 * and are kept current when the keys change.
 */
export function useApprovalPanel(subject: ApprovalSubject): ApprovalPanelState {
  const client = useSkinClient();
  const approvals = useApprovals();
  const bot = subject.bot_id ?? null;
  const project = subject.project_id ?? null;
  const packages = subject.packages === true;

  const waiting = useMemo(
    () =>
      approvals.waiting.filter((item) =>
        approvalBelongsTo(item, { bot_id: bot, project_id: project, packages }),
      ),
    [approvals, bot, project, packages],
  );
  // Strings, so a new event with the same items reads nothing again.
  const keysSig = waiting
    .map((item) => item.key)
    .sort()
    .join("\n");
  const kindsSig = KIND_ORDER.filter((kind) => waiting.some((item) => item.kind === kind)).join(",");

  const [entries, setEntries] = useState<ApprovalEntry[]>([]);
  const [errors, setErrors] = useState<ApprovalPanelState["errors"]>([]);
  const held = useRef(new Map<string, ApprovalEntry>());
  const generation = useRef(0);

  const withHeld = useCallback((list: ApprovalEntry[]): ApprovalEntry[] => {
    const next = [...list];
    for (const [key, entry] of held.current) {
      if (!next.some((e) => e.key === key)) next.push(entry);
    }
    return next;
  }, []);

  const reload = useCallback(async (): Promise<void> => {
    const gen = ++generation.current;
    const keys = new Set(keysSig ? keysSig.split("\n") : []);
    const kinds = (kindsSig ? kindsSig.split(",") : []) as ApprovalKind[];
    const lists = await Promise.all(
      kinds.map((kind) =>
        listKind(client, kind).then(
          (items) => ({ kind, items, error: null as string | null }),
          (err: unknown) => ({ kind, items: [] as ApprovalEntry[], error: String(err) }),
        ),
      ),
    );
    if (gen !== generation.current) return;
    const next: ApprovalEntry[] = [];
    const failed: ApprovalPanelState["errors"] = [];
    for (const { kind, items, error } of lists) {
      if (error != null) failed.push({ kind, message: error });
      for (const entry of items) if (keys.has(entry.key)) next.push(entry);
    }
    setEntries(withHeld(next));
    setErrors(failed);
  }, [client, keysSig, kindsSig, withHeld]);

  useEffect(() => {
    void reload();
  }, [reload]);

  const hold = useCallback(
    (entry: ApprovalEntry, on: boolean): void => {
      if (on) {
        held.current.set(entry.key, entry);
        return;
      }
      if (!held.current.delete(entry.key)) return;
      const keys = new Set(keysSig ? keysSig.split("\n") : []);
      if (!keys.has(entry.key)) setEntries((list) => list.filter((e) => e.key !== entry.key));
    },
    [keysSig],
  );

  return { entries, errors, reload, hold };
}
