import type { SkinIpcTransport, WorldSnapshot } from "../src/index.js";

export interface RecordedCall {
  cmd: string;
  args?: Record<string, unknown>;
}

export class MockIpcTransport implements SkinIpcTransport {
  readonly calls: RecordedCall[] = [];
  private handlers = new Map<
    string,
    (args?: Record<string, unknown>) => unknown
  >();
  private listeners = new Map<string, Set<(payload: unknown) => void>>();

  onInvoke<T = unknown>(
    cmd: string,
    handler: (args?: Record<string, unknown>) => T | Promise<T>,
  ): this {
    this.handlers.set(cmd, handler);
    return this;
  }

  async invoke<T = unknown>(
    cmd: string,
    args?: Record<string, unknown>,
  ): Promise<T> {
    this.calls.push({ cmd, args });
    const handler = this.handlers.get(cmd);
    if (!handler) {
      return undefined as T;
    }
    return (await handler(args)) as T;
  }

  async listen<T = unknown>(
    event: string,
    cb: (payload: T) => void,
  ): Promise<() => void> {
    let set = this.listeners.get(event);
    if (!set) {
      set = new Set();
      this.listeners.set(event, set);
    }
    const wrapped = cb as (payload: unknown) => void;
    set.add(wrapped);
    return () => {
      set?.delete(wrapped);
    };
  }

  emitEvent(event: string, payload: unknown): void {
    const set = this.listeners.get(event);
    if (!set) return;
    for (const cb of set) {
      cb(payload);
    }
  }
}

export function createSampleSnapshot(): WorldSnapshot {
  return {
    generated_at_ms: 1_764_470_000_500,
    nodes: [
      {
        id: "node_local",
        name: "MacBook Pro",
        online: true,
        os: "macos",
        is_local: true,
        last_seen_ms: 1_764_470_000_500,
      },
      {
        id: "node_linux",
        name: "Build Box",
        online: false,
        os: "linux",
        is_local: false,
        last_seen_ms: 1_764_469_000_000,
      },
    ],
    projects: [
      {
        id: "proj_acme",
        name: "Acme Billing",
        node_id: "node_local",
        anchor_path: "/Users/dev/acme",
        pending_config_trust: false,
      },
    ],
    bots: [
      {
        id: "bot_main",
        node_id: "node_local",
        project_id: "proj_acme",
        name: "Main",
        role: "Coordinator",
        state: "working",
        activity: "editing",
        paused: false,
      },
      {
        id: "bot_reviewer",
        node_id: "node_local",
        project_id: "proj_acme",
        name: "Reviewer",
        role: "Security Auditor",
        state: "idle",
        activity: "idle",
        paused: false,
      },
    ],
    sessions: [
      {
        id: "sess_chat_1",
        kind: "chat",
        node_id: "node_local",
        project_id: "proj_acme",
        bot_id: "bot_main",
        origin_session_id: null,
        title: "Main Chat",
        state: "waiting_input",
        activity: "chatting",
        worktree_branch: null,
        progress: null,
        complexity: null,
        dag_steps: [],
        created_at_ms: 1_764_470_000_000,
        updated_at_ms: 1_764_470_000_200,
      },
      {
        id: "sess_task_1",
        kind: "task",
        node_id: "node_local",
        project_id: "proj_acme",
        bot_id: "bot_main",
        origin_session_id: "sess_chat_1",
        title: "Fix billing tax rounding",
        state: "acting",
        activity: "testing",
        worktree_branch: "bs/main/billing-tax-fix",
        progress: 0.65,
        complexity: 3,
        dag_steps: [
          {
            step_id: "plan",
            label: "Analyze",
            status: "completed",
            depends_on: [],
            iteration: 1,
          },
          {
            step_id: "edit",
            label: "Edit code",
            status: "completed",
            depends_on: ["plan"],
            iteration: 1,
          },
          {
            step_id: "test",
            label: "Run tests",
            status: "running",
            depends_on: ["edit"],
            iteration: 2,
          },
        ],
        created_at_ms: 1_764_470_000_100,
        updated_at_ms: 1_764_470_000_500,
      },
    ],
    subagents: [
      {
        id: "sub_root",
        session_id: "sess_task_1",
        parent_subagent_id: null,
        role: "test-runner",
        state: "acting",
        activity: "running_cli",
      },
      {
        id: "sub_child",
        session_id: "sess_task_1",
        parent_subagent_id: "sub_root",
        role: "fixture-gen",
        state: "completed",
        activity: "idle",
      },
    ],
    recent_flows: [
      {
        id: "flow_1",
        timestamp_ms: 1_764_470_000_250,
        from_id: "sess_chat_1",
        to_id: "sess_task_1",
        kind: "task_spawned",
        summary: "Spawned tax rounding task",
      },
    ],
  };
}
