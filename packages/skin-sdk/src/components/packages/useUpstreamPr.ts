import { useEffect, useState } from "react";
import { useSkinClient } from "../../sdk-context.js";
import type { PackageSummary, UpstreamPrRequest, UpstreamPrStatus } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";

/** The result of the last package action: a status line or an error. */
export interface Notice {
  kind: "status" | "error";
  text: string;
}

/** What the user enters for a pull request. The package comes from the card of the form. */
export type PrFields = Omit<UpstreamPrRequest, "package_id">;

export interface UpstreamPr {
  /** The package whose pull request form is open, or `null`. */
  targetId: string | null;
  /** The owner, the repository and the description stay when the form closes. */
  fields: PrFields;
  /** Opens the form for `pkg`, with a branch name and a title made from the package. */
  open: (pkg: PackageSummary) => void;
  close: () => void;
  setField: (key: keyof PrFields, value: string) => void;
  /** Queues the pull request. The form closes when Core accepts the request. */
  submit: () => Promise<void>;
}

const FIRST_FIELDS: PrFields = {
  upstream_owner: "bot-swarm",
  upstream_repo: "packages",
  base_branch: "main",
  branch_name: "",
  title: "",
  body: "",
};

const POLL_MS = 3000;

function prNotice(status: UpstreamPrStatus): Notice {
  switch (status.state) {
    case "awaiting_approval":
      return {
        kind: "status",
        text:
          `Pull request for ${status.package_id} waits for your approval at the top of this ` +
          `view (${status.file_count} files, ${status.redaction_count} redactions).`,
      };
    case "submitted":
      return { kind: "status", text: `Opened PR #${status.pr_number}: ${status.pr_url}` };
    case "failed":
      return { kind: "error", text: `The pull request was not submitted: ${status.error}` };
    case "discarded":
      return {
        kind: "status",
        text: `The pull request for ${status.package_id} was discarded.`,
      };
  }
}

/**
 * The upstream pull request of a local package: the form, the request to Core, and the state
 * of the request after that. A skin can only queue a pull request. The user submits or
 * discards it in Core's approval panel, so the hook asks Core for the state every few seconds
 * until the user decides.
 *
 * `notify` gets a notice for each state. It must be a stable function (a state setter).
 */
export function useUpstreamPr(notify: (notice: Notice | null) => void): UpstreamPr {
  const client = useSkinClient();
  const [targetId, setTargetId] = useState<string | null>(null);
  const [fields, setFields] = useState(FIRST_FIELDS);
  /** The request that waits for the user's decision, or `null`. */
  const [waitingId, setWaitingId] = useState<string | null>(null);

  /** Shows the state of the request and follows it until the user decides. */
  function follow(status: UpstreamPrStatus): void {
    notify(prNotice(status));
    setWaitingId(status.state === "awaiting_approval" ? status.request_id : null);
  }

  useEffect(() => {
    if (!waitingId) return;
    let cancelled = false;
    const timer = setInterval(() => {
      client.package_upstream_pr_status(waitingId).then(
        (status) => {
          if (!cancelled) follow(status);
        },
        () => {
          // The request is gone (the app restarted); stop following it.
          if (!cancelled) setWaitingId(null);
        },
      );
    }, POLL_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
    // `follow` uses only `notify` and a state setter.
  }, [client, notify, waitingId]);

  async function submit(): Promise<void> {
    if (!targetId) return;
    notify(null);
    try {
      const status = await client.package_submit_upstream_pr({ package_id: targetId, ...fields });
      setTargetId(null);
      follow(status);
    } catch (err) {
      notify({ kind: "error", text: errorMessage(err) });
    }
  }

  return {
    targetId,
    fields,
    open: (pkg) => {
      setTargetId(pkg.id);
      setFields((prev) => ({
        ...prev,
        branch_name: `contrib/${pkg.id}`,
        title: `Update ${pkg.name ?? pkg.id}`,
      }));
    },
    close: () => setTargetId(null),
    setField: (key, value) => setFields((prev) => ({ ...prev, [key]: value })),
    submit,
  };
}
