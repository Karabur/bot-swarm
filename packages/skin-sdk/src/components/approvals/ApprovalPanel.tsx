import { useState, type ReactNode } from "react";
import { useSkinClient } from "../../sdk-context.js";
import type {
  AccessRequestView,
  ApprovalKind,
  BotId,
  BrowserTakeoverView,
  GrantScope,
  PackageChangeItem,
  PendingConfigTrustItem,
  PermissionDelta,
  ProjectId,
  SelfUpdateView,
  UpstreamPrReview,
  WorkflowApprovalItem,
} from "../../types.js";
import "./Approvals.css";
import { useApprovalPanel, type ApprovalEntry } from "./use-approval-panel.js";

export interface ApprovalPanelProps {
  /** The Bot of the chat that is open here. */
  botId?: BotId | null;
  /** The Project of the chat or view that is open here. */
  projectId?: ProjectId | null;
  /** `true` in the Packages view. */
  packages?: boolean;
}

/**
 * The approvals that wait in this view: the chat of a Bot (and its Project), a Project, or the
 * Packages view. Nothing shows while nothing waits here. Each item opens to its full content,
 * and the user approves or rejects it in place.
 *
 * Put it where it does not scroll away: above a composer, at the top of a view. It never takes
 * the focus and never opens a window (docs/ux-rules.md, "One context, no interruptions").
 *
 * Text that a Bot wrote (a rationale, a summary, a reason, a diff, a config) is always shown as
 * text, never as HTML. Core checks each decision again: the exact reviewed content, a hash that
 * changed since the item was read, and Touch ID for a sensitive approval.
 */
export function ApprovalPanel({ botId, projectId, packages }: ApprovalPanelProps): ReactNode {
  const panel = useApprovalPanel({
    bot_id: botId ?? null,
    project_id: projectId ?? null,
    packages: packages === true,
  });
  if (panel.entries.length === 0 && panel.errors.length === 0) return null;
  return (
    <section className="bs-approval-panel" aria-label="Waiting for your approval">
      <div className="bs-approval-panel-head">
        <span>Waiting for your approval</span>
        <span className="bs-approval-panel-count">{panel.entries.length}</span>
      </div>
      {panel.errors.map(({ kind, message }) => (
        <div key={kind} className="bs-approval-error" role="alert">
          {KIND_LABELS[kind]}: {message}
        </div>
      ))}
      <div className="bs-approval-list">
        {panel.entries.map((entry) => (
          <details key={entry.key} className="bs-approval-row" data-kind={entry.kind}>
            <summary>
              <span className="bs-approval-kind">{KIND_LABELS[entry.kind]}</span>
              <span className="bs-approval-title">{entryTitle(entry)}</span>
            </summary>
            <ApprovalCard
              entry={entry}
              hold={(on) => panel.hold(entry, on)}
              reload={panel.reload}
            />
          </details>
        ))}
      </div>
    </section>
  );
}

const KIND_LABELS: Record<ApprovalKind, string> = {
  self_update: "Self-update",
  access: "Access request",
  browser_takeover: "Browser takeover",
  package: "Package change",
  workflow: "Workflow step",
  upstream_pr: "Pull request",
  config: "Config change",
};

function entryTitle(entry: ApprovalEntry): string {
  switch (entry.kind) {
    case "self_update":
      return entry.item.request.summary;
    case "access":
      return entry.item.summary;
    case "browser_takeover":
      return `${entry.item.url || "Sandboxed browser"} — ${entry.item.reason}`;
    case "package":
      return `${entry.item.target_package_id}: ${entry.item.rationale}`;
    case "workflow":
      return `${entry.item.workflow_id} · ${entry.item.step_id}`;
    case "upstream_pr":
      return entry.item.request.title;
    case "config":
      return `${configFile(entry.item)} of ${entry.item.name}`;
  }
}

interface CardProps<T> {
  item: T;
  hold(on: boolean): void;
  reload(): Promise<void>;
}

function ApprovalCard({
  entry,
  hold,
  reload,
}: {
  entry: ApprovalEntry;
  hold(on: boolean): void;
  reload(): Promise<void>;
}): ReactNode {
  switch (entry.kind) {
    case "self_update":
      return <SelfUpdateCard item={entry.item} hold={hold} reload={reload} />;
    case "access":
      return <AccessCard item={entry.item} hold={hold} reload={reload} />;
    case "browser_takeover":
      return <BrowserTakeoverCard item={entry.item} hold={hold} reload={reload} />;
    case "package":
      return <PackageCard item={entry.item} hold={hold} reload={reload} />;
    case "workflow":
      return <WorkflowCard item={entry.item} hold={hold} reload={reload} />;
    case "upstream_pr":
      return <PullRequestCard item={entry.item} hold={hold} reload={reload} />;
    case "config":
      return <ConfigCard item={entry.item} hold={hold} reload={reload} />;
  }
}

/**
 * One decision of a card. While it runs the buttons are disabled and the card stays on the
 * panel. A failed decision leaves the card with the error; a decision with a result to read
 * (an install, a failed submit) leaves the card with the result.
 */
function useDecision({ hold, reload }: Pick<CardProps<unknown>, "hold" | "reload">) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<{ text: string; failed: boolean } | null>(null);

  /** `call` returns a result to keep on the card, or nothing when the item may go. */
  const run = async (
    call: () => Promise<{ text: string; failed: boolean } | void>,
  ): Promise<void> => {
    setBusy(true);
    setError(null);
    setResult(null);
    hold(true);
    let shown: { text: string; failed: boolean } | void;
    try {
      shown = await call();
    } catch (err) {
      setError(String(err));
      setBusy(false);
      return;
    }
    if (shown) {
      setResult(shown);
      return;
    }
    setBusy(false);
    hold(false);
    await reload();
  };

  const reviewAgain = (): void => {
    setError(null);
    hold(false);
    void reload();
  };

  const close = (): void => {
    setResult(null);
    setBusy(false);
    hold(false);
    void reload();
  };

  const status = (
    <>
      {error != null && (
        <div className="bs-approval-error" role="alert">
          <div>Error: {error}</div>
          <div className="bs-approval-hint">
            Nothing was decided. The item may have changed since it was shown: review it again
            before you decide.{" "}
            <button type="button" className="bs-btn" onClick={reviewAgain}>
              Review again
            </button>
          </div>
        </div>
      )}
      {result != null && (
        <div
          className={result.failed ? "bs-approval-error" : "bs-approval-status"}
          role="status"
        >
          {result.text}{" "}
          <button type="button" className="bs-btn" onClick={close}>
            Close
          </button>
        </div>
      )}
    </>
  );

  return { busy: busy || result != null, run, status };
}

function Meta({ fields }: { fields: Array<[string, string | number | null | undefined]> }) {
  return (
    <dl className="bs-approval-meta">
      {fields.map(([name, value]) => (
        <div key={name}>
          <dt>{name}</dt>
          <dd>{String(value ?? "")}</dd>
        </div>
      ))}
    </dl>
  );
}

/** Words of the Bot: a marked quote of plain text. */
function BotWords({ label, text }: { label: string; text: string }) {
  return (
    <div className="bs-approval-quote">
      <div className="bs-approval-sub">{label}</div>
      <blockquote>{text}</blockquote>
    </div>
  );
}

function Note({
  value,
  onChange,
  placeholder,
}: {
  value: string;
  onChange(value: string): void;
  placeholder?: string;
}) {
  return (
    <textarea
      className="bs-textarea bs-approval-note"
      value={value}
      placeholder={placeholder ?? "Optional reviewer note..."}
      aria-label="Note"
      onChange={(event) => onChange(event.target.value)}
    />
  );
}

/** A unified diff, as text, with the added and removed lines marked. */
export function DiffText({ text }: { text: string }) {
  const lines = (text || "(no file diff)").split("\n");
  return (
    <pre className="bs-approval-diff">
      {lines.map((line, i) => (
        <span key={i} data-line={diffLineKind(line)}>
          {line}
          {"\n"}
        </span>
      ))}
    </pre>
  );
}

function diffLineKind(line: string): string | undefined {
  if (line.startsWith("+") && !line.startsWith("+++")) return "add";
  if (line.startsWith("-") && !line.startsWith("---")) return "del";
  if (line.startsWith("@@")) return "hunk";
  return undefined;
}

/** What a change adds to (`risk`) and removes from (`safe`) the permissions of a package. */
export function PermissionBadges({ delta }: { delta: PermissionDelta }) {
  const items: Array<[string, "risk" | "safe"]> = [];
  const add = (list: string[] | undefined, label: string, tone: "risk" | "safe"): void => {
    for (const value of list ?? []) items.push([`${label}${value}`, tone]);
  };
  add(delta.added_exec, "+exec: ", "risk");
  add(delta.added_net, "+net: ", "risk");
  add(delta.added_fs, "+fs: ", "risk");
  add(delta.added_sandbox, "+sandbox ", "risk");
  add(delta.added_agents, "+agent tools for: ", "risk");
  add(delta.added_secrets, "+secret: ", "risk");
  add(delta.removed_exec, "-exec: ", "safe");
  add(delta.removed_net, "-net: ", "safe");
  add(delta.removed_fs, "-fs: ", "safe");
  add(delta.removed_sandbox, "-sandbox ", "safe");
  add(delta.removed_agents, "-agent tools for: ", "safe");
  add(delta.removed_secrets, "-secret: ", "safe");
  if (items.length === 0) items.push(["No permission escalation", "safe"]);
  return (
    <div className="bs-approval-tags">
      {items.map(([text, tone], i) => (
        <span key={i} className="bs-approval-tag" data-tone={tone}>
          {text}
        </span>
      ))}
    </div>
  );
}

function Actions({ children }: { children: ReactNode }) {
  return <div className="bs-approval-actions">{children}</div>;
}

function PackageCard(props: CardProps<PackageChangeItem>) {
  const { item } = props;
  const client = useSkinClient();
  const [note, setNote] = useState("");
  const decision = useDecision(props);
  const resolve = (approved: boolean) =>
    decision.run(async () => {
      await client.approval_resolve({ req_id: item.req_id, approved, note: note.trim() || null });
    });
  return (
    <div className="bs-approval-card">
      <Meta
        fields={[
          ["Package", item.target_package_id],
          ["Request", item.req_id],
          ["Bot", item.bot_id ?? "user/core"],
          ["Session", item.session_id ?? "n/a"],
        ]}
      />
      <BotWords label="The Bot's reason. Bot Swarm did not check it." text={item.rationale} />
      <PermissionBadges delta={item.permission_delta} />
      <DiffText text={item.diff_text} />
      <Note value={note} onChange={setNote} />
      {decision.status}
      <Actions>
        <button
          type="button"
          className="bs-btn"
          disabled={decision.busy}
          onClick={() => resolve(false)}
        >
          Reject
        </button>
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="approve"
          disabled={decision.busy}
          onClick={() => resolve(true)}
        >
          {item.requires_touchid ? "Approve (Touch ID)" : "Approve"}
        </button>
      </Actions>
    </div>
  );
}

function configFile(item: PendingConfigTrustItem): string {
  return item.kind === "bot" ? "bot.toml" : "project.toml";
}

function ConfigCard(props: CardProps<PendingConfigTrustItem>) {
  const { item } = props;
  const client = useSkinClient();
  const [note, setNote] = useState("");
  const decision = useDecision(props);
  const resolve = (approved: boolean) =>
    decision.run(async () => {
      await client.config_trust_resolve({
        kind: item.kind,
        project_id: item.project_id,
        bot_id: item.bot_id,
        sha256: item.sha256,
        approved,
        note: note.trim() || null,
      });
    });
  const fields: Array<[string, string | null]> = [
    ["Config", `${configFile(item)} (${item.previously_trusted ? "modified" : "new"})`],
    ["Name", item.name],
    ["Project", item.project_id ?? "global"],
  ];
  if (item.bot_id) fields.push(["Bot", item.bot_id]);
  const count = item.kind === "bot" ? item.trigger_count : item.context_mount_count;
  return (
    <div className="bs-approval-card">
      <Meta fields={fields} />
      <div className="bs-approval-sub bs-approval-path">{item.config_path}</div>
      <div className="bs-approval-tags">
        <span className="bs-approval-tag" data-tone={count > 0 ? "risk" : "safe"}>
          {item.kind === "bot" ? "[[triggers]]: " : "[[context]] mounts: "}
          {count}
        </span>
        <span className="bs-approval-tag">sha256 {item.sha256.slice(0, 12)}…</span>
      </div>
      <pre className="bs-approval-text">{item.content}</pre>
      {item.parse_error != null && (
        <div className="bs-approval-error">Cannot activate as-is: {item.parse_error}</div>
      )}
      <Note value={note} onChange={setNote} />
      {decision.status}
      <Actions>
        <button
          type="button"
          className="bs-btn"
          disabled={decision.busy}
          onClick={() => resolve(false)}
        >
          Keep untrusted
        </button>
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="approve"
          disabled={decision.busy || item.parse_error != null}
          onClick={() => resolve(true)}
        >
          Trust this exact content
        </button>
      </Actions>
    </div>
  );
}

function WorkflowCard(props: CardProps<WorkflowApprovalItem>) {
  const { item } = props;
  const client = useSkinClient();
  const decision = useDecision(props);
  const resolve = (approved: boolean) =>
    decision.run(async () => {
      await client.workflow_approval_resolve({
        session_id: item.session_id,
        step_id: item.step_id,
        approved,
      });
    });
  const fields: Array<[string, string | null]> = [
    ["Workflow", item.workflow_id],
    ["Step", item.step_id],
    ["Session", item.session_title ?? item.session_id],
    ["Project", item.project_id ?? "global"],
  ];
  if (item.bot_id) fields.push(["Bot", item.bot_id]);
  return (
    <div className="bs-approval-card">
      <Meta fields={fields} />
      {/* The question comes from the workflow file: text only. */}
      <pre className="bs-approval-text">{item.prompt}</pre>
      {decision.status}
      <Actions>
        <button
          type="button"
          className="bs-btn"
          disabled={decision.busy}
          onClick={() => resolve(false)}
        >
          Deny (stop the workflow)
        </button>
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="approve"
          disabled={decision.busy}
          onClick={() => resolve(true)}
        >
          Approve and continue
        </button>
      </Actions>
    </div>
  );
}

function PullRequestCard(props: CardProps<UpstreamPrReview>) {
  const { item } = props;
  const req = item.request;
  const client = useSkinClient();
  const decision = useDecision(props);
  const resolve = (submit: boolean) =>
    decision.run(async () => {
      const status = await client.upstream_pr_resolve({ request_id: item.request_id, submit });
      // The submit was tried and failed at GitHub: the request is decided, so the card stays
      // with the reason.
      if (status.state === "failed") return { text: `Not submitted: ${status.error}`, failed: true };
    });
  return (
    <div className="bs-approval-card">
      <Meta
        fields={[
          ["Package", item.package_id],
          ["Upstream", `${req.upstream_owner}/${req.upstream_repo} (${req.base_branch})`],
          ["Branch", req.branch_name],
          ["Title", req.title],
          ["Files", req.files.length],
          ["Redacted", item.redactions.length],
        ]}
      />
      <div className="bs-approval-sub">
        This is published on GitHub under your account. Everything below is exactly what is
        sent; secrets, keys, tokens, passwords, e-mail addresses and home paths were replaced.
      </div>
      <pre className="bs-approval-text">{req.body}</pre>
      {req.files.map(([path, content]) => (
        <details key={path} className="bs-approval-more">
          <summary>{path}</summary>
          <pre className="bs-approval-text">{content}</pre>
        </details>
      ))}
      {decision.status}
      <Actions>
        <button
          type="button"
          className="bs-btn"
          disabled={decision.busy}
          onClick={() => resolve(false)}
        >
          Discard
        </button>
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="approve"
          disabled={decision.busy}
          onClick={() => resolve(true)}
        >
          Submit pull request
        </button>
      </Actions>
    </div>
  );
}

function CodeList<T>({
  title,
  items,
  open,
  line,
}: {
  title: string;
  items: T[];
  open?: boolean;
  line(item: T): [string, string];
}) {
  return (
    <details className="bs-approval-more" open={open}>
      <summary>
        {title} ({items.length})
      </summary>
      <ul>
        {items.map((item, i) => {
          const [code, text] = line(item);
          return (
            <li key={i}>
              <code>{code}</code>
              {text ? ` ${text}` : null}
            </li>
          );
        })}
      </ul>
    </details>
  );
}

function SelfUpdateCard(props: CardProps<SelfUpdateView>) {
  const view = props.item;
  const req = view.request;
  const client = useSkinClient();
  const [note, setNote] = useState("");
  const [installing, setInstalling] = useState(false);
  const decision = useDecision(props);
  const resolve = (approved: boolean) =>
    decision.run(async () => {
      setInstalling(approved);
      try {
        const done = await client.self_update_resolve({
          request_id: req.id,
          approved,
          note: note.trim() || null,
        });
        // The request no longer waits (for example, the approved install failed).
        if (done.status === "closed") return { text: done.message, failed: true };
        // After an approval the card stays, with the result, until the app restarts.
        if (approved) return { text: done.message, failed: false };
      } finally {
        setInstalling(false);
      }
    });
  return (
    <div className="bs-approval-card">
      <Meta
        fields={[
          ["Request", req.id],
          ["Bot", req.bot_id ?? "unknown"],
          ["Branch", req.branch ?? "n/a"],
          ["Commit", req.commit.slice(0, 12)],
          ["Running build", req.base_build_id ?? "unknown"],
          ["New build", req.build_id ?? "n/a"],
          [
            "Build",
            `passed in Core's sandbox${req.build_seconds != null ? ` (${req.build_seconds} s)` : ""}`,
          ],
        ]}
      />
      <BotWords label="The Bot says. Bot Swarm did not check it." text={req.summary} />
      {req.flags.length > 0 && (
        <div className="bs-approval-box" data-tone="risk">
          <strong>
            This update changes sensitive areas. Read these parts of the diff with care:
          </strong>
          <ul>
            {req.flags.map((flag, i) => (
              <li key={i}>
                {flag.title}
                <ul>
                  {flag.paths.map((path) => (
                    <li key={path}>
                      <code>{path}</code>
                    </li>
                  ))}
                </ul>
              </li>
            ))}
          </ul>
        </div>
      )}
      {req.warnings.length > 0 && (
        <div className="bs-approval-box" data-tone="warning">
          <ul>
            {req.warnings.map((warning, i) => (
              <li key={i}>{warning}</li>
            ))}
          </ul>
        </div>
      )}
      {req.reverts.length > 0 && (
        <CodeList
          title="Commits of the running build that this update removes"
          items={req.reverts}
          open
          line={(c) => [c.sha, c.subject]}
        />
      )}
      <CodeList title="Commits added" items={req.commits} open line={(c) => [c.sha, c.subject]} />
      <CodeList
        title="Files changed"
        items={req.files}
        line={(f) => [
          `${f.status} ${f.path}`,
          f.additions == null ? "(binary)" : `+${f.additions} −${f.deletions ?? 0}`,
        ]}
      />
      <div className="bs-approval-section">Diff against the running build</div>
      <DiffText text={view.diff} />
      {view.diff_truncated && (
        <div className="bs-approval-sub">
          The diff is longer than this panel shows. Read the rest with git: git diff{" "}
          {(req.base_commit ?? "").slice(0, 12)} {req.commit.slice(0, 12)}
        </div>
      )}
      <details className="bs-approval-more">
        <summary>End of the build log</summary>
        <pre className="bs-approval-text">{view.log_tail}</pre>
      </details>
      <Note
        value={note}
        onChange={setNote}
        placeholder="Optional note for the Bot (why you reject, what to change)..."
      />
      {decision.status}
      <div className="bs-approval-sub">
        {installing
          ? "Installing… Bot Swarm restarts when the install is done."
          : "Approve installs this build and restarts Bot Swarm. Running tasks are stopped. If the new build does not start, the previous build starts again."}
      </div>
      <Actions>
        <button
          type="button"
          className="bs-btn"
          disabled={decision.busy}
          onClick={() => resolve(false)}
        >
          Reject
        </button>
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="approve"
          disabled={decision.busy}
          onClick={() => resolve(true)}
        >
          Approve, install and restart
        </button>
      </Actions>
    </div>
  );
}

const SCOPE_LABELS: Record<GrantScope, string> = {
  once: "This time only",
  session: "This session",
  bot: "This Bot",
  project: "This project",
  global: "Every Bot",
};

const ACCESS_SOURCES: Record<string, string> = {
  bot: "Asked by the Bot",
  egress_proxy: "Network gateway",
  ssh_agent: "SSH agent",
};

function AccessCard(props: CardProps<AccessRequestView>) {
  const request = props.item;
  const client = useSkinClient();
  const [scope, setScope] = useState<GrantScope | "">(request.scopes[0] ?? "");
  const decision = useDecision(props);
  const answer = (approve: boolean) =>
    decision.run(async () => {
      await client.access_resolve({
        request_id: request.id,
        approve,
        scope: approve && scope ? scope : null,
      });
    });
  const fields: Array<[string, string]> = [
    ["Asked by", request.bot_id ? `Bot ${request.bot_id}` : `Session ${request.session_id}`],
    ["Source", ACCESS_SOURCES[request.source] ?? request.source],
  ];
  if (request.project_id) fields.push(["Project", request.project_id]);
  return (
    <div className="bs-approval-card">
      <Meta fields={fields} />
      {/* Written by Bot Swarm. */}
      <div>{request.summary}</div>
      {request.reason ? (
        <BotWords
          label="Reason in the Bot's own words. Bot Swarm did not check it."
          text={request.reason}
        />
      ) : request.source === "bot" ? (
        <div className="bs-approval-sub">The Bot gave no reason.</div>
      ) : null}
      {decision.status}
      <Actions>
        <span className="bs-approval-sub">Allow for</span>
        <select
          className="bs-select bs-approval-scope"
          aria-label="How far the permission reaches"
          value={scope}
          disabled={decision.busy || request.scopes.length === 0}
          onChange={(event) => setScope(event.target.value as GrantScope)}
        >
          {request.scopes.map((s) => (
            <option key={s} value={s}>
              {SCOPE_LABELS[s] ?? s}
            </option>
          ))}
        </select>
        <button
          type="button"
          className="bs-btn"
          disabled={decision.busy}
          onClick={() => answer(false)}
        >
          Deny
        </button>
        {/* A request with no possible scope can only be denied. */}
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="approve"
          disabled={decision.busy || request.scopes.length === 0}
          onClick={() => answer(true)}
        >
          Allow
        </button>
      </Actions>
    </div>
  );
}

function BrowserTakeoverCard(props: CardProps<BrowserTakeoverView>) {
  const item = props.item;
  const client = useSkinClient();
  const decision = useDecision(props);
  const openTakeover = () =>
    decision.run(async () => {
      await client.browser_takeover_open({ request_id: item.request_id });
    });
  const cancelTakeover = () =>
    decision.run(async () => {
      await client.browser_takeover_cancel({ request_id: item.request_id });
    });
  const fields: Array<[string, string]> = [
    ["URL", item.url || "(blank)"],
    ["Profile", item.profile_id],
    ["Asked by", item.bot_id ? `Bot ${item.bot_id}` : `Session ${item.session_id}`],
  ];
  if (item.project_id) fields.push(["Project", item.project_id]);
  return (
    <div className="bs-approval-card">
      <Meta fields={fields} />
      <BotWords
        label="The Bot's reason. Bot Swarm did not check it."
        text={item.reason}
      />
      <div className="bs-approval-sub">
        Expands the browser view inside this window so you can take control. While you have
        control, the Bot is paused and cannot see your screen or keystrokes.
      </div>
      {decision.status}
      <Actions>
        <button
          type="button"
          className="bs-btn"
          disabled={decision.busy}
          onClick={cancelTakeover}
        >
          Cancel
        </button>
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="approve"
          disabled={decision.busy}
          onClick={openTakeover}
        >
          {item.status === "active" ? "Open Browser View" : "Take Control"}
        </button>
      </Actions>
    </div>
  );
}
