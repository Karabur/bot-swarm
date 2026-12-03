import { BsElement } from "../base-element.js";
import { PENDING_CONFIG_TRUST_NOTICE, type ProjectManifestView } from "../ipc.js";
import type { ContextMountSpec, ProjectId, ProjectManifest } from "../types.js";
import { clearElement, el } from "../utils/dom.js";

const EXTRA_CSS = `
.bs-mount-card {
  padding: 8px 10px;
  border-radius: calc(var(--bs-radius, 8px) - 2px);
  background: var(--bs-surface-elevated, #1f2430);
  border: 1px solid var(--bs-border, #2c3344);
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 8px;
}
.bs-mount-form {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 6px;
  padding-top: 8px;
  border-top: 1px solid var(--bs-border, #2c3344);
}
.bs-mount-form .bs-full {
  grid-column: 1 / -1;
}
`;

type MountKind = "local_dir" | "ssh_dir" | "google_drive" | "linear";

/** Stored mounts first, then local ones that are not already stored. */
function mergeMounts(stored: ContextMountSpec[], local: ContextMountSpec[]): ContextMountSpec[] {
  const seen = new Set(stored.map((m) => JSON.stringify(m)));
  return [...stored, ...local.filter((m) => !seen.has(JSON.stringify(m)))];
}

/** `<bs-context-mounts-manager>` — configure `local_dir`, `ssh_dir`, `google_drive`, and `linear` mounts. */
export class BsContextMountsManager extends BsElement {
  static readonly tagName = "bs-context-mounts-manager";

  private _projectId: ProjectId = "";
  private _projectName = "";
  private _mounts: ContextMountSpec[] = [];
  private newKind: MountKind = "local_dir";
  private draftFields: Record<string, string> = {};
  private draftMirror = false;
  private statusMsg: string | null = null;
  private errorMsg: string | null = null;
  /** The stored manifest of the Project (review-3 U6); `null` for a Project the host lacks. */
  private existing: ProjectManifestView | null = null;
  private loadedFor: ProjectId | null = null;
  private loadPromise: Promise<void> | null = null;
  private loading = false;
  private loadError: string | null = null;

  constructor() {
    super(EXTRA_CSS);
  }

  get projectId(): ProjectId {
    return this._projectId;
  }

  set projectId(val: ProjectId) {
    if (val !== this._projectId) {
      this._mounts = [];
      this.existing = null;
      this.loadedFor = null;
      this.loadPromise = null;
      this.loadError = null;
      this.statusMsg = null;
      this.errorMsg = null;
      this._projectName = "";
    }
    this._projectId = val;
    const proj = this.store.getProjects().find((p) => p.id === val);
    if (proj && !this._projectName) {
      this._projectName = proj.name;
    }
    if (val) queueMicrotask(() => void this.ensureLoaded());
    this.render();
  }

  /**
   * Loads the Project's stored mounts and repo path once (review-3 U6). Mounts added before
   * the load finished are kept after the stored ones.
   */
  ensureLoaded(): Promise<void> {
    const pid = this._projectId;
    if (!pid) return Promise.resolve();
    if (this.loadedFor === pid && this.loadPromise) return this.loadPromise;
    this.loadedFor = pid;
    this.loading = true;
    this.render();
    this.loadPromise = (async () => {
      try {
        const view = await this.client.project_read_manifest({ project_id: pid });
        if (pid !== this._projectId) return;
        this.existing = view ?? null;
        this.loadError = null;
        if (view) {
          if (view.manifest.name) this._projectName = view.manifest.name;
          this._mounts = mergeMounts(view.manifest.context ?? [], this._mounts);
        }
      } catch (err) {
        if (pid !== this._projectId) return;
        this.loadError = err instanceof Error ? err.message : String(err);
        // Let the next save or project switch try again.
        this.loadedFor = null;
      } finally {
        if (pid === this._projectId) {
          this.loading = false;
          this.render();
        }
      }
    })();
    return this.loadPromise;
  }

  get projectName(): string {
    return this._projectName;
  }

  set projectName(val: string) {
    this._projectName = val;
    this.render();
  }

  get mounts(): ContextMountSpec[] {
    return [...this._mounts];
  }

  set mounts(val: ContextMountSpec[]) {
    this._mounts = [...val];
    this.render();
  }

  private addMount(): void {
    this.errorMsg = null;
    let spec: ContextMountSpec;
    switch (this.newKind) {
      case "local_dir": {
        const path = (this.draftFields.path ?? "").trim();
        if (!path) {
          this.errorMsg = "Local directory path is required.";
          this.render();
          return;
        }
        spec = {
          kind: "local_dir",
          path,
          label: this.draftFields.label?.trim() || null,
        };
        break;
      }
      case "ssh_dir": {
        const host = (this.draftFields.host ?? "").trim();
        const path = (this.draftFields.path ?? "").trim();
        const credential = (this.draftFields.credential ?? "").trim();
        if (!host || !path || !credential) {
          this.errorMsg = "SSH host, path, and credential are required.";
          this.render();
          return;
        }
        const portRaw = Number(this.draftFields.port);
        spec = {
          kind: "ssh_dir",
          host,
          port: Number.isFinite(portRaw) && portRaw > 0 ? portRaw : null,
          user: this.draftFields.user?.trim() || null,
          path,
          credential,
        };
        break;
      }
      case "google_drive": {
        const folder_id = (this.draftFields.folder_id ?? "").trim();
        const credential = (this.draftFields.credential ?? "").trim();
        if (!folder_id || !credential) {
          this.errorMsg = "Google Drive folder_id and credential are required.";
          this.render();
          return;
        }
        spec = {
          kind: "google_drive",
          folder_id,
          credential,
          cache_mirror: this.draftMirror,
        };
        break;
      }
      case "linear": {
        const team = (this.draftFields.team ?? "").trim();
        const credential = (this.draftFields.credential ?? "").trim();
        if (!team || !credential) {
          this.errorMsg = "Linear team and credential are required.";
          this.render();
          return;
        }
        spec = {
          kind: "linear",
          team,
          project: this.draftFields.project?.trim() || null,
          credential,
          cache_mirror: this.draftMirror,
        };
        break;
      }
    }
    this._mounts = [...this._mounts, spec];
    this.draftFields = {};
    this.draftMirror = false;
    this.render();
  }

  private async saveManifest(): Promise<void> {
    if (!this._projectId) {
      this.errorMsg = "Select a project before saving context mounts.";
      this.render();
      return;
    }
    this.errorMsg = null;
    this.statusMsg = null;
    // Never save over mounts this editor has not seen (review-3 U6).
    await this.ensureLoaded();
    if (this.loadError) {
      this.errorMsg = `Existing mounts could not be loaded, so nothing was saved: ${this.loadError}`;
      this.render();
      return;
    }
    const proj = this.store.getProjects().find((p) => p.id === this._projectId);
    const existing = this.existing;
    // Start from the stored manifest and change only the mounts.
    const manifest: ProjectManifest = {
      ...(existing?.manifest ?? {}),
      project_id: this._projectId,
      name: this._projectName || existing?.manifest.name || proj?.name || this._projectId,
      context: this._mounts,
    };
    try {
      const res = await this.client.project_save_manifest({
        manifest,
        repo_path: existing?.repo_path ?? null,
      });
      this.statusMsg = res?.pending_config_trust
        ? PENDING_CONFIG_TRUST_NOTICE
        : "Context mounts saved.";
      this.emitEvent("bs-context-saved", { manifest });
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    }
    this.render();
  }

  private summarizeMount(m: ContextMountSpec): string {
    switch (m.kind) {
      case "local_dir":
        return `local_dir: ${m.path}${m.label ? ` (${m.label})` : ""}`;
      case "ssh_dir":
        return `ssh_dir: ${m.user ? `${m.user}@` : ""}${m.host}:${m.path}`;
      case "google_drive":
        return `google_drive: ${m.folder_id}${m.cache_mirror ? " [mirrored]" : ""}`;
      case "linear":
        return `linear: ${m.team}${m.project ? ` / ${m.project}` : ""}`;
      case "plugin":
        return `plugin: ${m.connector_id}`;
    }
  }

  private fieldInput(key: string, placeholder: string): HTMLInputElement {
    const inp = el("input", {
      className: "bs-input",
      attrs: { type: "text", placeholder, "data-mount-field": key },
    });
    inp.value = this.draftFields[key] ?? "";
    inp.addEventListener("input", () => {
      this.draftFields[key] = inp.value;
    });
    return inp;
  }

  protected render(): void {
    clearElement(this.bodyEl);
    const panel = el("div", { className: "bs-panel bs-col" });
    panel.appendChild(
      el("div", { className: "bs-header" }, [
        el("h3", { className: "bs-title", text: "Context Mounts" }),
        el("button", {
          className: "bs-btn bs-btn-primary",
          text: "Save Manifest",
          attrs: { type: "button", "data-action": "save-mounts" },
          onClick: () => void this.saveManifest(),
        }),
      ]),
    );

    if (this.existing?.repo_path) {
      panel.appendChild(
        el("div", {
          className: "bs-muted",
          attrs: { "data-testid": "project-repo-path" },
          text: `Repository: ${this.existing.repo_path}`,
        }),
      );
    }
    if (this.loadError) {
      panel.appendChild(
        el("div", {
          className: "bs-error",
          attrs: { "data-testid": "mounts-load-error" },
          text: `Could not load existing mounts: ${this.loadError}`,
        }),
      );
    }

    if (this._mounts.length === 0) {
      panel.appendChild(
        el("div", {
          className: "bs-muted",
          text: this.loading ? "Loading existing mounts…" : "No context mounts configured.",
        }),
      );
    } else {
      for (let idx = 0; idx < this._mounts.length; idx++) {
        const mount = this._mounts[idx];
        panel.appendChild(
          el("div", { className: "bs-mount-card" }, [
            el("span", { text: this.summarizeMount(mount) }),
            el("button", {
              className: "bs-btn",
              text: "Remove",
              attrs: { type: "button", "data-remove-index": String(idx) },
              onClick: () => {
                this._mounts = this._mounts.filter((_, i) => i !== idx);
                this.render();
              },
            }),
          ]),
        );
      }
    }

    const form = el("div", { className: "bs-mount-form" });
    const kindSelect = el(
      "select",
      {
        className: "bs-select bs-full",
        attrs: { "data-field": "mount-kind" },
      },
      [
        el("option", { text: "Local Directory (local_dir)", attrs: { value: "local_dir" } }),
        el("option", { text: "SSH Directory (ssh_dir)", attrs: { value: "ssh_dir" } }),
        el("option", { text: "Google Drive (google_drive)", attrs: { value: "google_drive" } }),
        el("option", { text: "Linear (linear)", attrs: { value: "linear" } }),
      ],
    );
    kindSelect.value = this.newKind;
    kindSelect.addEventListener("change", () => {
      this.newKind = kindSelect.value as MountKind;
      this.draftFields = {};
      this.render();
    });
    form.appendChild(kindSelect);

    switch (this.newKind) {
      case "local_dir":
        form.appendChild(this.fieldInput("path", "Directory path (e.g. . or /repo)"));
        form.appendChild(this.fieldInput("label", "Optional label"));
        break;
      case "ssh_dir":
        form.appendChild(this.fieldInput("host", "SSH host (e.g. staging.internal)"));
        form.appendChild(this.fieldInput("path", "Remote path (e.g. /srv/app)"));
        form.appendChild(this.fieldInput("user", "SSH user (optional)"));
        form.appendChild(this.fieldInput("credential", "Vault ref ({{BS_SECRET:ssh_key}})"));
        break;
      case "google_drive":
        form.appendChild(this.fieldInput("folder_id", "Google Drive Folder ID"));
        form.appendChild(this.fieldInput("credential", "Vault ref ({{BS_SECRET:gdrive_oauth}})"));
        break;
      case "linear":
        form.appendChild(this.fieldInput("team", "Linear Team Key (e.g. ACME)"));
        form.appendChild(this.fieldInput("credential", "Vault ref ({{BS_SECRET:linear_token}})"));
        form.appendChild(this.fieldInput("project", "Linear Project (optional)"));
        break;
    }

    if (this.newKind === "google_drive" || this.newKind === "linear") {
      const chk = el("input", { attrs: { type: "checkbox" } });
      chk.checked = this.draftMirror;
      chk.addEventListener("change", () => {
        this.draftMirror = chk.checked;
      });
      form.appendChild(
        el("label", { className: "bs-row bs-full" }, [
          chk,
          el("span", { text: "Enable local context-cache mirror" }),
        ]),
      );
    }

    form.appendChild(
      el("button", {
        className: "bs-btn bs-full",
        text: "+ Add Mount",
        attrs: { type: "button", "data-action": "add-mount" },
        onClick: () => this.addMount(),
      }),
    );

    panel.appendChild(form);
    if (this.errorMsg) {
      panel.appendChild(el("div", { className: "bs-error", text: this.errorMsg }));
    }
    if (this.statusMsg) {
      panel.appendChild(el("div", { className: "bs-muted", text: this.statusMsg }));
    }
    this.bodyEl.appendChild(panel);
  }
}
