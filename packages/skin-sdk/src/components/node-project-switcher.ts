import { BsElement } from "../base-element.js";
import type { NodeId, ProjectId } from "../types.js";
import { clearElement, el } from "../utils/dom.js";
import { icon } from "../utils/icons.js";

const EXTRA_CSS = `
.bs-switcher {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.bs-section-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 2px 8px 4px;
}
.bs-section-label {
  font-size: 10.5px;
  font-weight: 600;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  color: var(--bs-text-muted, #8b95a7);
}
.bs-icon-btn {
  appearance: none;
  background: transparent;
  color: var(--bs-text-muted, #8b95a7);
  border: none;
  border-radius: 5px;
  width: 22px;
  height: 22px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 14px;
  line-height: 1;
  cursor: pointer;
  transition: background 120ms ease, color 120ms ease;
}
.bs-icon-btn:hover {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.07);
  color: var(--bs-text, #eceff4);
}
.bs-proj-list {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.bs-proj-row {
  appearance: none;
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 8px;
  border-radius: 6px;
  border: none;
  background: transparent;
  color: var(--bs-text-muted, #8b95a7);
  font-family: inherit;
  font-size: 13px;
  font-weight: 500;
  text-align: left;
  cursor: pointer;
  transition: background 120ms ease, color 120ms ease;
}
.bs-proj-row:hover {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.04);
  color: var(--bs-text, #eceff4);
}
.bs-proj-row[data-active="true"] {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.08);
  color: var(--bs-text, #eceff4);
}
.bs-proj-title {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.bs-proj-glyph {
  width: 16px;
  height: 16px;
  border-radius: 4px;
  background: rgba(var(--bs-accent-rgb, 94, 139, 255), 0.18);
  color: var(--bs-accent, #5e8bff);
  font-size: 10px;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}
.bs-node-strip {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
  padding: 2px 6px 0;
}
.bs-node-chip {
  appearance: none;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 7px;
  border-radius: 999px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--bs-text-muted, #8b95a7);
  font-family: inherit;
  font-size: 11px;
  cursor: pointer;
}
.bs-node-chip[data-single="false"][data-active="true"] {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.06);
  border-color: var(--bs-border, rgba(255, 255, 255, 0.07));
  color: var(--bs-text, #eceff4);
}
.bs-new-proj {
  display: flex;
  gap: 5px;
  padding: 4px 6px 2px;
}
`;

/** `<bs-node-project-switcher>` — lean workspace & federated node selector. */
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
    const activeProjectId = this._selectedProjectId ?? projects[0]?.id;

    const panel = el("div", { className: "bs-panel bs-switcher" });

    panel.appendChild(
      el("div", { className: "bs-section-head" }, [
        el("span", { className: "bs-section-label", text: "Projects" }),
        el("button", {
          className: "bs-icon-btn",
          attrs: {
            type: "button",
            "data-action": "toggle-create",
            title: this.creating ? "Cancel" : "New Project",
            "aria-label": this.creating ? "Cancel" : "New Project",
          },
          onClick: () => {
            // A skin that shows the "New Project" popup handles this event and cancels it.
            const req = new CustomEvent("bs-project-create-request", {
              bubbles: true,
              composed: true,
              cancelable: true,
            });
            if (!this.creating && !this.dispatchEvent(req)) return;
            this.creating = !this.creating;
            this.render();
            if (this.creating) {
              this.root
                .querySelector<HTMLInputElement>('[data-field="new-project-name"]')
                ?.focus();
            }
          },
        }, [icon(this.creating ? "x" : "plus")]),
      ]),
    );

    const projList = el("div", { className: "bs-proj-list" });
    for (const proj of projects) {
      const initial = (proj.name.trim()[0] ?? "W").toUpperCase();
      projList.appendChild(
        el(
          "button",
          {
            className: "bs-proj-row",
            attrs: {
              type: "button",
              "data-project-id": proj.id,
              "data-active": String(proj.id === activeProjectId),
            },
            onClick: () => {
              this._selectedProjectId = proj.id;
              this.emitEvent("bs-project-select", { projectId: proj.id });
              this.render();
            },
          },
          [
            el("span", { className: "bs-proj-title" }, [
              el("span", { className: "bs-proj-glyph", text: initial }),
              el("span", { text: proj.name }),
            ]),
            proj.pending_config_trust
              ? el("span", { className: "bs-badge", text: "review" })
              : null,
          ],
        ),
      );
    }
    if (projects.length === 0) {
      projList.appendChild(
        el("span", {
          className: "bs-muted",
          attrs: { style: "padding: 4px 8px;" },
          text: "No Projects yet.",
        }),
      );
    }
    panel.appendChild(projList);

    if (this.creating) {
      const input = el("input", {
        className: "bs-input",
        attrs: {
          type: "text",
          placeholder: "Project name…",
          "data-field": "new-project-name",
        },
      });
      input.value = this.newProjectName;
      input.addEventListener("input", () => {
        this.newProjectName = input.value;
      });
      input.addEventListener("keydown", (ev) => {
        if (ev.key === "Enter") {
          ev.preventDefault();
          void this.handleCreateProject();
        } else if (ev.key === "Escape") {
          this.creating = false;
          this.render();
        }
      });
      const saveBtn = el("button", {
        className: "bs-btn bs-btn-primary",
        text: "Add",
        attrs: { type: "button", "data-action": "create-project" },
        onClick: () => void this.handleCreateProject(),
      });
      panel.appendChild(el("div", { className: "bs-new-proj" }, [input, saveBtn]));
    }

    if (nodes.length > 0) {
      const single = String(nodes.length === 1);
      const nodeStrip = el("div", { className: "bs-node-strip" });
      for (const node of nodes) {
        nodeStrip.appendChild(
          el(
            "button",
            {
              className: "bs-node-chip",
              attrs: {
                type: "button",
                "data-node-id": node.id,
                "data-active": String(node.id === activeNodeId),
                "data-single": single,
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
            ],
          ),
        );
      }
      panel.appendChild(nodeStrip);
    }

    if (this.errorMsg) {
      panel.appendChild(el("div", { className: "bs-error", text: this.errorMsg }));
    }

    this.bodyEl.appendChild(panel);
  }
}
