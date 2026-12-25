import { useEffect, useEffectEvent, useRef, useState, type ReactNode } from "react";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type {
  AccessRequestView,
  ApprovalKind,
  ApprovalSubject,
  BotId,
  BrowserTakeoverView,
  GrantScope,
  McpRequestView,
  PackageChangeItem,
  PendingConfigTrustItem,
  PermissionDelta,
  ProjectId,
  SelfUpdateView,
  SetMcpAuthInput,
  UpstreamPrReview,
  WorkflowApprovalItem,
} from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { projectName } from "../../ui/ProjectIcon.js";
import { Face, botName } from "../crew/parts.js";
import "./Approvals.css";
import { useApprovalPanel, type ApprovalEntry, type ApprovalPanelState } from "./use-approval-panel.js";

/** One decision that waits: the place it belongs to, and the key that Core gave it. */
export interface DecisionRef {
  subject: ApprovalSubject;
  key: string;
}

export interface ApprovalPanelProps {
  /** The Bot of the chat that is open here. */
  botId?: BotId | null;
  /** The Project of the chat or view that is open here. */
  projectId?: ProjectId | null;
  /** `true` in the Packages view. */
  packages?: boolean;
  /**
   * "Review" of a large decision: show `<DecisionReview {...decision}>` beside the
   * conversation. Without it the card opens in place.
   */
  onReview?: (decision: DecisionRef) => void;
}

/**
 * The decisions that wait for the user in this view: the chat of a Bot (and its Project), a
 * Project, or the Packages view. Nothing shows while nothing waits here. Each one is a question
 * from a person: who asks, what they want, why, and the answers. The first answer is the
 * narrowest permission. A large or risky one (new code, new settings, a pull request) shows a
 * summary: its answers are in the review, with all details.
 *
 * Put it where it does not scroll away: above a composer, at the top of a view. It never takes
 * the focus and never opens a window (docs/ux-rules.md, "One context, no interruptions").
 *
 * Text that a Bot wrote (a rationale, a summary, a reason, a diff, a config) is always shown as
 * text, never as HTML. Core checks each decision again: the exact reviewed content, a hash that
 * changed since the item was read, and Touch ID for a sensitive approval.
 */
export function ApprovalPanel({ botId, projectId, packages, onReview }: ApprovalPanelProps): ReactNode {
  const subject = { bot_id: botId ?? null, project_id: projectId ?? null, packages: packages === true };
  const panel = useApprovalPanel(subject);
  if (panel.entries.length === 0 && panel.errors.length === 0) return null;
  return (
    <section className="bs-approval-panel" aria-label="Waiting for your decision">
      <PanelErrors panel={panel} />
      <div className="bs-approval-list">
        {panel.entries.map((entry) => (
          <DecisionCard
            key={entry.key}
            entry={entry}
            panel={panel}
            onReview={onReview && (() => onReview({ subject, key: entry.key }))}
          />
        ))}
      </div>
    </section>
  );
}

/**
 * One large decision with all its details and its answers, for the right side. `onDone` runs
 * when it no longer waits: the user decided, or it went away.
 */
export function DecisionReview({
  subject,
  decisionKey,
  onDone,
}: {
  subject: ApprovalSubject;
  decisionKey: string;
  onDone: () => void;
}): ReactNode {
  const panel = useApprovalPanel(subject);
  const entry = panel.entries.find((e) => e.key === decisionKey);
  const shown = useRef(false);
  const done = useEffectEvent(onDone);
  useEffect(() => {
    if (entry) shown.current = true;
    else if (shown.current) done();
  }, [entry]);
  return (
    <div className="bs-root bs-decision-review">
      <PanelErrors panel={panel} />
      {entry && <DecisionCard entry={entry} panel={panel} open />}
    </div>
  );
}

function PanelErrors({ panel }: { panel: ApprovalPanelState }): ReactNode {
  return panel.errors.map(({ kind, message }) => (
    <div key={kind} className="bs-approval-error" role="alert">
      {KIND_LABELS[kind]}: {message}
    </div>
  ));
}

const KIND_LABELS: Record<ApprovalKind, string> = {
  self_update: "Self-update",
  access: "Access request",
  browser_takeover: "Browser takeover",
  mcp_request: "MCP server",
  package: "Package change",
  workflow: "Workflow step",
  upstream_pr: "Pull request",
  config: "Settings change",
};

/** Large or risky: the user sees all details before the answers work. */
const REVIEW_KINDS: ReadonlySet<ApprovalKind> = new Set<ApprovalKind>([
  "self_update",
  "package",
  "upstream_pr",
  "config",
]);

/** The Bot that asks, when Core knows it. */
function askingBot(entry: ApprovalEntry): BotId | null {
  if (entry.kind === "self_update") return entry.item.request.bot_id ?? null;
  return "bot_id" in entry.item ? (entry.item.bot_id ?? null) : null;
}

/** The question, in the words of Bot Swarm. */
function entryTitle(entry: ApprovalEntry): string {
  switch (entry.kind) {
    case "self_update":
      return "Install a new version of Bot Swarm?";
    case "access":
      return accessQuestion(entry.item);
    case "browser_takeover":
      return "Can you take over the browser?";
    case "mcp_request":
      return mcpRequestTitle(entry.item);
    case "package":
      return `Change ${entry.item.target_package_id}?`;
    case "workflow":
      return `Continue the workflow ${entry.item.workflow_id}?`;
    case "upstream_pr":
      return `Publish a pull request to ${entry.item.request.upstream_owner}/${entry.item.request.upstream_repo}?`;
    case "config":
      return `Use the ${entry.item.previously_trusted ? "changed" : "new"} settings of ${entry.item.name}?`;
  }
}

function mcpRequestTitle(item: McpRequestView): string {
  const payload = item.payload ?? {};
  switch (item.kind) {
    case "create":
      return `Add MCP server "${item.server_name}" (${item.scope})`;
    case "update":
      return `Update MCP server "${item.server_name}" (${item.scope})`;
    case "set_enabled":
      return `${payload.enabled === true ? "Enable" : "Disable"} MCP server "${item.server_name}"`;
    case "delete":
      return `Delete MCP server "${item.server_name}" (${item.scope})`;
    case "revoke_auth":
      return `Revoke credentials for MCP server "${item.server_name}"`;
    default:
      return `Authorize MCP server "${item.server_name}"`;
  }
}

/** "Read files in /notes" of Core as a question of the Bot. */
function accessQuestion(request: AccessRequestView): string {
  const { summary } = request;
  // The words of an extension need not fit after "May I".
  if (!request.bot_id || request.kind === "extension") return `Allow this? ${summary}`;
  return `May I ${summary.charAt(0).toLowerCase()}${summary.slice(1).replace(/^se its /, "se my ")}?`;
}

/** One decision: who asks and what, then why and the answers. */
function DecisionCard({
  entry,
  panel,
  open: startOpen = false,
  onReview,
}: {
  entry: ApprovalEntry;
  panel: ApprovalPanelState;
  open?: boolean;
  onReview?: () => void;
}): ReactNode {
  const world = useWorld();
  const [open, setOpen] = useState(startOpen || !REVIEW_KINDS.has(entry.kind));
  const botId = askingBot(entry);
  return (
    <article className="bs-approval-row" data-kind={entry.kind}>
      <header className="bs-approval-head">
        {botId && <Face botId={botId} size={30} />}
        <div className="bs-approval-ask">
          <div className="bs-approval-who">
            <span>
              <strong>{botId ? botName(world, botId) : "Bot Swarm"}</strong>{" "}
              <span className="bs-approval-needs">needs you</span>
            </span>
            <span className="bs-approval-kind">{KIND_LABELS[entry.kind]}</span>
          </div>
          <div className="bs-approval-title">{entryTitle(entry)}</div>
        </div>
      </header>
      {open ? (
        <ApprovalCard entry={entry} hold={(on) => panel.hold(entry, on)} reload={panel.reload} />
      ) : (
        <div className="bs-approval-card">
          <Brief entry={entry} />
          <Actions>
            <button
              type="button"
              className="bs-btn bs-btn-primary"
              data-action="review"
              onClick={onReview ?? (() => setOpen(true))}
            >
              Review
            </button>
            <span className="bs-approval-sub">Read the details, then decide.</span>
          </Actions>
        </div>
      )}
    </article>
  );
}

/** What a large decision is about, in a few lines. */
function Brief({ entry }: { entry: ApprovalEntry }): ReactNode {
  switch (entry.kind) {
    case "self_update": {
      const { summary, flags } = entry.item.request;
      return (
        <>
          <BotWords label={UNCHECKED} text={summary} />
          {flags.length > 0 && (
            <div className="bs-approval-box" data-tone="risk">
              Changes sensitive areas: {flags.map((flag) => flag.title).join(", ")}
            </div>
          )}
        </>
      );
    }
    case "package":
      return (
        <>
          <BotWords label={UNCHECKED} text={entry.item.rationale} />
          <PermissionBadges delta={entry.item.permission_delta} />
        </>
      );
    case "upstream_pr":
      return <div>{entry.item.request.title}</div>;
    case "config":
      return entry.item.parse_error == null ? null : (
        <div className="bs-approval-error">Cannot use them as they are: {entry.item.parse_error}</div>
      );
    default:
      return null;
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
    case "mcp_request":
      return <McpRequestCard item={entry.item} hold={hold} reload={reload} />;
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

/** Ids and other technical facts, one click away. */
function Meta({ fields }: { fields: Array<[string, string | number | null | undefined]> }) {
  return (
    <details className="bs-approval-more">
      <summary>Details</summary>
      <dl className="bs-approval-meta">
        {fields.map(([name, value]) => (
          <div key={name}>
            <dt>{name}</dt>
            <dd>{String(value ?? "")}</dd>
          </div>
        ))}
      </dl>
    </details>
  );
}

const UNCHECKED = "In the Bot's own words. Bot Swarm did not check them.";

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
      placeholder={placeholder ?? "Note for the Bot (optional)"}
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

/** The two answers of a decision. The button that goes on is first and filled. */
function Answers(props: {
  yes: string;
  no: string;
  disabled: boolean;
  /** `yes` cannot be chosen; `no` can. */
  blocked?: boolean;
  onAnswer: (yes: boolean) => void;
}) {
  return (
    <Actions>
      <button
        type="button"
        className="bs-btn bs-btn-primary"
        data-action="approve"
        disabled={props.disabled || props.blocked}
        onClick={() => props.onAnswer(true)}
      >
        {props.yes}
      </button>
      <button
        type="button"
        className="bs-btn"
        data-action="reject"
        disabled={props.disabled}
        onClick={() => props.onAnswer(false)}
      >
        {props.no}
      </button>
    </Actions>
  );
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
      <BotWords label={UNCHECKED} text={item.rationale} />
      <PermissionBadges delta={item.permission_delta} />
      <DiffText text={item.diff_text} />
      <Meta
        fields={[
          ["Package", item.target_package_id],
          ["Request", item.req_id],
          ["Bot", item.bot_id ?? "user/core"],
          ["Session", item.session_id ?? "n/a"],
        ]}
      />
      <Note value={note} onChange={setNote} />
      {decision.status}
      <Answers
        yes={item.requires_touchid ? "Allow this change (Touch ID)" : "Allow this change"}
        no="Don't allow"
        disabled={decision.busy}
        onAnswer={resolve}
      />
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
        <div className="bs-approval-error">Cannot use them as they are: {item.parse_error}</div>
      )}
      <Meta fields={fields} />
      <Note value={note} onChange={setNote} />
      {decision.status}
      <Answers
        yes="Use these settings"
        no="Don't use them"
        disabled={decision.busy}
        blocked={item.parse_error != null}
        onAnswer={resolve}
      />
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
      {/* The question comes from the workflow file: text only. */}
      <pre className="bs-approval-text">{item.prompt}</pre>
      <Meta fields={fields} />
      {decision.status}
      <Answers yes="Continue" no="Stop the workflow" disabled={decision.busy} onAnswer={resolve} />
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
      <strong>{req.title}</strong>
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
      {decision.status}
      <Answers yes="Publish" no="Discard" disabled={decision.busy} onAnswer={resolve} />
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
      <BotWords label={UNCHECKED} text={req.summary} />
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
      <Note
        value={note}
        onChange={setNote}
        placeholder="Optional note for the Bot (why you reject, what to change)..."
      />
      {decision.status}
      <div className="bs-approval-sub">
        {installing
          ? "Installing… Bot Swarm restarts when the install is done."
          : "This installs the new build and restarts Bot Swarm. Running tasks are stopped. If the new build does not start, the previous build starts again."}
      </div>
      <Answers yes="Install and restart" no="Don't install" disabled={decision.busy} onAnswer={resolve} />
    </div>
  );
}

const ACCESS_SOURCES: Record<string, string> = {
  bot: "Asked by the Bot",
  egress_proxy: "Network gateway",
  ssh_agent: "SSH agent",
};

/** What each scope of a permission means here, as the text of its button. */
function useScopeLabels(request: AccessRequestView): Record<GrantScope, string> {
  const world = useWorld();
  const session = world.getSession(request.session_id);
  return {
    once: "Allow once",
    session: session && session.kind !== "chat" ? "Allow for this task" : "Allow in this topic",
    bot: `Always for ${botName(world, request.bot_id)}`,
    project: `For all Bots in ${projectName(world, request.project_id)}`,
    global: "For every Bot",
  };
}

function AccessCard(props: CardProps<AccessRequestView>) {
  const request = props.item;
  const client = useSkinClient();
  const labels = useScopeLabels(request);
  const [more, setMore] = useState(false);
  const decision = useDecision(props);
  const answer = (scope: GrantScope | null) =>
    decision.run(async () => {
      await client.access_resolve({ request_id: request.id, approve: scope !== null, scope });
    });
  // Core lists the narrowest scope first. Without one the request can only be denied.
  const [narrowest, ...wider] = request.scopes;
  const fields: Array<[string, string]> = [
    ["Asked by", request.bot_id ? `Bot ${request.bot_id}` : `Session ${request.session_id}`],
    ["Source", ACCESS_SOURCES[request.source] ?? request.source],
  ];
  if (request.project_id) fields.push(["Project", request.project_id]);
  return (
    <div className="bs-approval-card">
      {request.reason ? (
        <BotWords label={UNCHECKED} text={request.reason} />
      ) : request.source === "bot" ? (
        <div className="bs-approval-sub">The Bot gave no reason.</div>
      ) : null}
      {!narrowest && <div className="bs-approval-sub">Bot Swarm cannot allow this. You can only refuse it.</div>}
      <Meta fields={fields} />
      {decision.status}
      <Actions>
        {narrowest && (
          <button
            type="button"
            className="bs-btn bs-btn-primary"
            data-action="approve"
            data-scope={narrowest}
            disabled={decision.busy}
            onClick={() => answer(narrowest)}
          >
            {labels[narrowest]}
          </button>
        )}
        <button
          type="button"
          className="bs-btn"
          data-action="reject"
          disabled={decision.busy}
          onClick={() => answer(null)}
        >
          Don't allow
        </button>
        {wider.length > 0 && (
          <button
            type="button"
            className="bs-approval-link"
            data-action="more-choices"
            aria-expanded={more}
            onClick={() => setMore(!more)}
          >
            More choices
            <Icon name={more ? "chevron-down" : "chevron-right"} />
          </button>
        )}
      </Actions>
      {more && (
        <Actions>
          {wider.map((scope) => (
            <button
              key={scope}
              type="button"
              className="bs-btn"
              data-scope={scope}
              disabled={decision.busy}
              onClick={() => answer(scope)}
            >
              {labels[scope]}
            </button>
          ))}
        </Actions>
      )}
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
      <div className="bs-approval-sub bs-approval-path">{item.url || "(blank page)"}</div>
      <BotWords label={UNCHECKED} text={item.reason} />
      <div className="bs-approval-sub">
        The browser opens in this window. While you have it, the Bot waits and cannot see your
        screen or what you type.
      </div>
      <Meta fields={fields} />
      {decision.status}
      <Answers
        yes={item.status === "active" ? "Open the browser" : "Take over"}
        no="Don't take over"
        disabled={decision.busy}
        onAnswer={(yes) => (yes ? openTakeover() : cancelTakeover())}
      />
    </div>
  );
}

function asString(val: unknown): string {
  return typeof val === "string" ? val : "";
}

function asStringArray(val: unknown): string[] {
  return Array.isArray(val) ? val.filter((v): v is string => typeof v === "string") : [];
}

function asRecord(val: unknown): Record<string, unknown> | null {
  return val && typeof val === "object" && !Array.isArray(val) ? (val as Record<string, unknown>) : null;
}

function McpRequestCard(props: CardProps<McpRequestView>) {
  const item = props.item;
  const client = useSkinClient();
  const decision = useDecision(props);
  const [secretValue, setSecretValue] = useState("");
  const [envValues, setEnvValues] = useState<Record<string, string>>({});
  const [note, setNote] = useState("");
  const [oauthOpening, setOauthOpening] = useState(false);
  const [oauthWaiting, setOauthWaiting] = useState(false);
  const [oauthError, setOauthError] = useState<string | null>(null);

  const payload = item.payload ?? {};
  const isAuthorize = item.kind === "authorize";
  const proposed = asRecord(payload.proposed);
  const authKind = asString(payload.auth_kind) || asString(proposed?.auth_kind) || "none";
  const oauthAvailable = payload.oauth_available === true || authKind === "oauth2";
  const secretEnvKeys = asStringArray(payload.secret_env_keys);
  const changes = asStringArray(payload.changes);
  const transportObj = asRecord(payload.transport) ?? asRecord(proposed?.transport);
  const targetBotId = asString(payload.bot_id) || asString(proposed?.bot_id);
  const targetProjectId = asString(payload.project_id) || asString(proposed?.project_id);

  let targetSummary = "";
  if (transportObj) {
    if (transportObj.kind === "http") {
      targetSummary = `HTTP · ${asString(transportObj.url)}`;
    } else if (transportObj.kind === "stdio") {
      const cmd = asString(transportObj.command);
      const args = asStringArray(transportObj.args).join(" ");
      targetSummary = `Stdio · ${cmd}${args ? ` ${args}` : ""}`;
    }
  }

  const needsTokenInput =
    isAuthorize &&
    (authKind === "bearer_token" || authKind === "api_key") &&
    secretEnvKeys.length === 0;

  const buildAuth = (): SetMcpAuthInput | null => {
    if (!isAuthorize) return null;
    if (secretEnvKeys.length > 0) {
      const cleaned: Record<string, string> = {};
      for (const k of secretEnvKeys) {
        const v = (envValues[k] ?? "").trim();
        if (v) cleaned[k] = v;
      }
      if (Object.keys(cleaned).length > 0) return { secret_env: cleaned };
    }
    const trimmed = secretValue.trim();
    if (!trimmed) return null;
    if (authKind === "api_key") {
      return { auth_kind: "api_key", api_key: trimmed };
    }
    return { auth_kind: "bearer_token", bearer_token: trimmed };
  };

  const resolve = (approve: boolean) =>
    decision.run(async () => {
      await client.mcp_request_resolve({
        request_id: item.request_id,
        approve,
        auth: approve ? buildAuth() : null,
        user_note: note.trim() || null,
      });
    });

  // Start OAuth without holding the card on the panel, so it disappears automatically
  // as soon as Core receives the browser callback and resolves the request.
  const startOAuth = async () => {
    setOauthOpening(true);
    setOauthError(null);
    try {
      await client.mcp_request_start_oauth({ request_id: item.request_id });
      setOauthWaiting(true);
    } catch (err) {
      setOauthError(String(err));
    } finally {
      setOauthOpening(false);
    }
  };

  const requestLabel = (() => {
    switch (item.kind) {
      case "create":
        return "Create MCP server";
      case "update":
        return "Update MCP server";
      case "set_enabled":
        return payload.enabled === true ? "Enable MCP server" : "Disable MCP server";
      case "delete":
        return "Delete MCP server";
      case "revoke_auth":
        return "Revoke MCP credentials";
      default:
        return "Authorize MCP server";
    }
  })();

  const approveLabel = (() => {
    switch (item.kind) {
      case "create":
        return "Approve & Create";
      case "update":
        return "Approve & Update";
      case "set_enabled":
        return payload.enabled === true ? "Approve & Enable" : "Approve & Disable";
      case "delete":
        return "Approve & Delete";
      case "revoke_auth":
        return "Approve & Revoke";
      default:
        return "Authorize";
    }
  })();

  const scopeTarget = (() => {
    if (item.scope === "bot" && targetBotId) return `bot (${targetBotId})`;
    if (item.scope === "project" && targetProjectId) return `project (${targetProjectId})`;
    return item.scope;
  })();

  const fields: Array<[string, string]> = [
    ["Request", requestLabel],
    ["Server", item.server_name],
    ["Scope", scopeTarget],
    ["Asked by", item.bot_id ? `Bot ${item.bot_id}` : `Session ${item.session_id}`],
  ];
  if (item.kind === "create" || item.kind === "update" || item.kind === "authorize" || item.kind === "revoke_auth") {
    fields.push(["Auth", authKind.replaceAll("_", " ")]);
  }
  if (item.project_id) fields.push(["Project", item.project_id]);

  return (
    <div className="bs-approval-card">
      <Meta fields={fields} />
      {targetSummary ? <div className="bs-approval-sub bs-approval-path">{targetSummary}</div> : null}
      {changes.length > 0 ? (
        <ul className="bs-approval-sub">
          {changes.map((line, i) => (
            <li key={i}>{line}</li>
          ))}
        </ul>
      ) : null}
      {item.kind === "delete" ? (
        <div className="bs-approval-box" data-tone="risk">
          Removes this MCP server and deletes any credentials stored for it in Bot Swarm&apos;s vault.
        </div>
      ) : null}
      {item.reason ? (
        <BotWords
          label="The Bot's reason. Bot Swarm did not check it."
          text={item.reason}
        />
      ) : null}
      {needsTokenInput ? (
        <label className="bs-approval-sub">
          {authKind === "api_key" ? "API key (stored encrypted in Vault)" : "Bearer token (stored encrypted in Vault)"}
          <input
            type="password"
            className="bs-input"
            value={secretValue}
            disabled={decision.busy}
            placeholder="Paste secret credential"
            onChange={(event) => setSecretValue(event.target.value)}
          />
        </label>
      ) : null}
      {isAuthorize && secretEnvKeys.length > 0
        ? secretEnvKeys.map((key) => (
            <label key={key} className="bs-approval-sub">
              {key} (stored encrypted in Vault)
              <input
                type="password"
                className="bs-input"
                value={envValues[key] ?? ""}
                disabled={decision.busy}
                placeholder={`Value for ${key}`}
                onChange={(event) =>
                  setEnvValues((prev) => ({ ...prev, [key]: event.target.value }))
                }
              />
            </label>
          ))
        : null}
      <Note value={note} onChange={setNote} placeholder="Optional note for the Bot" />
      {oauthError != null && (
        <div className="bs-approval-error" role="alert">
          Error: {oauthError}
        </div>
      )}
      {oauthWaiting && (
        <div className="bs-approval-status" role="status">
          Opened your browser for OAuth sign-in. This request completes automatically once you authorize.
        </div>
      )}
      {decision.status}
      <Actions>
        {isAuthorize && oauthAvailable ? (
          <button
            type="button"
            className="bs-btn bs-btn-primary"
            data-action="approve"
            disabled={decision.busy || oauthOpening}
            onClick={() => void startOAuth()}
          >
            {oauthWaiting ? "Open Browser Again" : "Authorize in Browser"}
          </button>
        ) : (
          <button
            type="button"
            className="bs-btn bs-btn-primary"
            data-action="approve"
            disabled={decision.busy}
            onClick={() => resolve(true)}
          >
            {approveLabel}
          </button>
        )}
        <button
          type="button"
          className="bs-btn"
          data-action="reject"
          disabled={decision.busy || oauthOpening}
          onClick={() => resolve(false)}
        >
          Deny
        </button>
      </Actions>
    </div>
  );
}
