import type { ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import type { SessionId, SubagentTreeNode } from "../../types.js";
import { StatusDot } from "../../ui/StatusDot.js";

/** The subagents of a session as a nested tree. Shows nothing when the session has none. */
export function SubagentTree({ sessionId }: { sessionId: SessionId }): ReactNode {
  const tree = useWorld().getSubagentTree(sessionId);
  if (tree.length === 0) return null;
  return (
    <div className="bs-col">
      <div className="bs-title">Subagents</div>
      {tree.map((node) => (
        <SubagentNode key={node.subagent.id} node={node} />
      ))}
    </div>
  );
}

function SubagentNode({ node }: { node: SubagentTreeNode }): ReactNode {
  const { subagent, children } = node;
  return (
    <div className="bs-tree-node" data-subagent-id={subagent.id}>
      <div className="bs-row">
        <StatusDot state={subagent.state} />
        <strong>{subagent.role}</strong>
        <span className="bs-badge">{subagent.state}</span>
        <span className="bs-muted">{subagent.activity}</span>
      </div>
      {children.map((child) => (
        <SubagentNode key={child.subagent.id} node={child} />
      ))}
    </div>
  );
}
