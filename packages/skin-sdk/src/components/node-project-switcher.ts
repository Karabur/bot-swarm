import { BsElement } from "../base-element.js";
import type { NodeId, ProjectId } from "../types.js";
import { clearElement, el } from "../utils/dom.js";

const EXTRA_CSS = `
.bs-switcher-grid { display: flex; flex-direction: column; gap: 10px; }
.bs-pill-list { display: flex; flex-wrap: wrap; gap: 6px; }
.bs-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 10px;
  border-radius: 999px;
  border: 1px solid var(--bs-border, #2c3344);
  background: var(--bs-surface-elevated, #1f2430);
  color: var(--bs-text, #eef1f7);
  cursor: pointer;
  font-size: 12px;
}
.bs-pill[data-active="true"] {
  border-color: var(--bs-accent, #5b8cff);
  background: rgba(91, 140, 255, 0.16);
}
.bs-new-proj {
  display: flex;
  gap: 6px;
  margin-top: 4px;
}
`;

/** `<bs-node-project-switcher>` — switch active Node / Project and create new Projects. */
export class BsNodeProjectSwitcher extends BsElement {
  static readonly tagName = "bs-node-project-switcher";

  private _selectedNodeId?: NodeId;
  private _selectedProjectId?: ProjectId;
  private creating = false;
  private newProjectName = "";
  private errorMsg: string | null = null;

  constructor() {
    super(EXTRA_CSS);
  }

  get selectedNodeId(): NodeId | undefined {
    return this._selectedNodeId;
  }

  set selectedNodeId(val: NodeId | undefined) {
    this._selectedNodeId = val;
    this.render();
  }

  get selectedProjectId(): ProjectId | undefined {
    return this._selectedProjectId;
  }

  set selectedProjectId(val: ProjectId | undefined) {
    this._selectedProjectId = val;
    this.render();
  }

  private async handleCreateProject(): Promise<void> {
    const name = this.newProjectName.trim();
    if (!name) return;
    const slug = name
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "_")
      .replace(/^_+|_+$/g, "");
    const project_id = `proj_${slug || Date.now()}`;
    this.errorMsg = null;
    try {
      await this.client.project_save_manifest({
        manifest: { project_id, name, context: [] },
      });
      this._selectedProjectId = project_id;
      this.creating = false;
      this.newProjectName = "";
      this.emitEvent("bs-project-select", { projectId: project_id });
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    }
    this.render();
  }

  protected render(): void {
    clearElement(this.bodyEl);
    const nodes = this.store.getNodes();
    const activeNodeId =
      this._selectedNodeId ?? nodes.find((n) => n.is_local)?.id ?? nodes[0]?.id;
    const projects = this.store.getProjects(activeNodeId);

    const panel = el("div", { className: "bs-panel bs-switcher-grid" });
    const header = el("div", { className: "bs-header" }, [
      el("h3", { className: "bs-title", text: "Nodes & Projects" }),
      el("button", {
        className: "bs-btn",
        text: this.creating ? "Cancel" : "+ New Project",
        attrs: { type: "button", "data-action": "toggle-create" },
        onClick: () => {
          this.creating = !this.creating;
          this.render();
        },
      }),
    ]);
    panel.appendChild(header);

    // Nodes row
    const nodeList = el("div", { className: "bs-pill-list" });
    for (const node of nodes) {
      const pill = el(
        "button",
        {
          className: "bs-pill",
          attrs: {
            type: "button",
            "data-node-id": node.id,
            "data-active": String(node.id === activeNodeId),
          },
          onClick: () => {
            this._selectedNodeId = node.id;
            this.emitEvent("bs-node-select", { nodeId: node.id });
            this.render();
          },
        },
        [
          el("span", {
            className: `bs-dot ${node.online ? "bs-dot-online" : "bs-dot-idle"}`,
          }),
          el("span", { text: node.name }),
          el("span", { className: "bs-muted", text: node.os }),
        ],
      );
      nodeList.appendChild(pill);
    }
    panel.appendChild(nodeList);

    // Projects row
    const projList = el("div", { className: "bs-pill-list" });
    for (const proj of projects) {
      const pill = el(
        "button",
        {
          className: "bs-pill",
          attrs: {
            type: "button",
            "data-project-id": proj.id,
            "data-active": String(proj.id === this._selectedProjectId),
          },
          onClick: () => {
            this._selectedProjectId = proj.id;
            this.emitEvent("bs-project-select", { projectId: proj.id });
            this.render();
          },
        },
        [
          el("span", { text: proj.name }),
          proj.pending_config_trust
            ? el("span", { className: "bs-badge", text: "pending trust" })
            : null,
        ],
      );
      projList.appendChild(pill);
    }
    if (projects.length === 0) {
      projList.appendChild(
        el("span", { className: "bs-muted", text: "No projects on this node." }),
      );
    }
    panel.appendChild(projList);

    if (this.creating) {
      const input = el("input", {
        className: "bs-input",
        attrs: {
          type: "text",
          placeholder: "Project name (e.g. Acme Billing)",
          "data-field": "new-project-name",
        },
      });
      input.value = this.newProjectName;
      input.addEventListener("input", () => {
        this.newProjectName = input.value;
      });
      const saveBtn = el("button", {
        className: "bs-btn bs-btn-primary",
        text: "Create",
        attrs: { type: "button", "data-action": "create-project" },
        onClick: () => void this.handleCreateProject(),
      });
      panel.appendChild(el("div", { className: "bs-new-proj" }, [input, saveBtn]));
    }

    if (this.errorMsg) {
      panel.appendChild(el("div", { className: "bs-error", text: this.errorMsg }));
    }

    this.bodyEl.appendChild(panel);
  }
}
