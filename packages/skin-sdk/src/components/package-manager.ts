import { BsElement } from "../base-element.js";
import type { PackageSummary, UpstreamPrStatus } from "../types.js";
import { clearElement, el } from "../utils/dom.js";

const EXTRA_CSS = `
.bs-pkg-card {
  padding: 10px;
  border-radius: calc(var(--bs-radius, 8px) - 2px);
  border: 1px solid var(--bs-border, #2c3344);
  background: var(--bs-surface-elevated, #1f2430);
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.bs-pr-form {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding-top: 8px;
  border-top: 1px solid var(--bs-border, #2c3344);
}
`;

/** `<bs-package-manager>` — 3-layer overlay packages, `.zip` import, rollback, Override Graduation, & Zero-Git Upstream PRs. */
export class BsPackageManager extends BsElement {
  static readonly tagName = "bs-package-manager";

  private _packages: PackageSummary[] = [];
  private loading = false;
  private prTargetId: string | null = null;
  private prFields = {
    upstream_owner: "bot-swarm",
    upstream_repo: "packages",
    base_branch: "main",
    branch_name: "",
    title: "",
    body: "",
  };
  private prStatus: UpstreamPrStatus | null = null;
  private prPoll: ReturnType<typeof setTimeout> | null = null;
  private statusMsg: string | null = null;
  private errorMsg: string | null = null;

  constructor() {
    super(EXTRA_CSS);
  }

  get packages(): PackageSummary[] {
    return this._packages;
  }

  set packages(val: PackageSummary[]) {
    this._packages = [...val];
    this.render();
  }

  protected onConnect(): void {
    if (this._packages.length === 0) {
      void this.loadPackages();
    }
  }

  async loadPackages(): Promise<void> {
    this.loading = true;
    this.errorMsg = null;
    this.render();
    try {
      const result = await this.client.package_list_all();
      this._packages = Array.isArray(result) ? result : [];
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      this.loading = false;
      this.render();
    }
  }

  async importZip(filename: string, bytesBase64: string): Promise<void> {
    this.errorMsg = null;
    this.statusMsg = null;
    try {
      const res = await this.client.package_import_zip({
        filename,
        bytes_base64: bytesBase64,
      });
      if (res.outcome === "validation_failed") {
        this.errorMsg = `Import rejected: ${res.errors.join("; ")}`;
        this.render();
        return;
      }
      this.statusMsg =
        res.outcome === "queued_for_approval"
          ? `Import of ${res.package_id} is waiting for your approval in the Bot Swarm approval window.`
          : `Imported ${res.package_id} (${res.version})`;
      await this.loadPackages();
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
      this.render();
    }
  }

  async rollback(packageId: string, snapshotId?: string): Promise<void> {
    this.errorMsg = null;
    this.statusMsg = null;
    try {
      const res = await this.client.package_rollback({
        package_id: packageId,
        snapshot_id: snapshotId,
      });
      this.statusMsg = res.rolled_back
        ? `Rolled back ${packageId}`
        : `No rollback performed for ${packageId}`;
      await this.loadPackages();
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
      this.render();
    }
  }

  async graduateOverride(packageId: string): Promise<void> {
    this.errorMsg = null;
    this.statusMsg = null;
    try {
      await this.client.package_graduate_override({ package_id: packageId });
      this.statusMsg = `Graduated ${packageId} back to bundled release.`;
      await this.loadPackages();
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
      this.render();
    }
  }

  async submitUpstreamPr(): Promise<void> {
    if (!this.prTargetId) return;
    this.errorMsg = null;
    this.statusMsg = null;
    try {
      const status = await this.client.package_submit_upstream_pr({
        package_id: this.prTargetId,
        ...this.prFields,
      });
      this.prTargetId = null;
      this.showPrStatus(status);
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    }
    this.render();
  }

  /** Shows the state of the queued PR and follows it until the user decides. */
  private showPrStatus(status: UpstreamPrStatus): void {
    this.prStatus = status;
    switch (status.state) {
      case "awaiting_approval":
        this.statusMsg =
          `Pull request for ${status.package_id} waits for your approval in the approval ` +
          `window (${status.file_count} files, ${status.redaction_count} redactions).`;
        this.schedulePrPoll(status.request_id);
        break;
      case "submitted":
        this.statusMsg = `Opened PR #${status.pr_number}: ${status.pr_url}`;
        break;
      case "failed":
        this.errorMsg = `The pull request was not submitted: ${status.error}`;
        break;
      case "discarded":
        this.statusMsg = `The pull request for ${status.package_id} was discarded.`;
        break;
    }
  }

  private schedulePrPoll(requestId: string): void {
    if (this.prPoll) clearTimeout(this.prPoll);
    this.prPoll = setTimeout(() => {
      this.prPoll = null;
      void this.client
        .package_upstream_pr_status(requestId)
        .then((status) => {
          this.showPrStatus(status);
          this.render();
        })
        .catch(() => {
          // The request is gone (the app restarted); stop following it.
        });
    }, 3000);
  }

  protected render(): void {
    clearElement(this.bodyEl);
    const panel = el("div", { className: "bs-panel bs-col" });

    const fileInput = el("input", {
      attrs: {
        type: "file",
        accept: ".zip",
        style: "display:none",
        "data-field": "zip-upload",
      },
    });
    fileInput.addEventListener("change", () => {
      const file = fileInput.files?.[0];
      if (!file) return;
      const reader = new FileReader();
      reader.onload = () => {
        const result = typeof reader.result === "string" ? reader.result : "";
        const b64 = result.includes(",") ? result.split(",")[1] : result;
        void this.importZip(file.name, b64);
      };
      reader.readAsDataURL(file);
    });

    panel.appendChild(
      el("div", { className: "bs-header" }, [
        el("h3", { className: "bs-title", text: "Packages & Overlay" }),
        el("div", { className: "bs-row" }, [
          el("button", {
            className: "bs-btn",
            text: "Import .zip",
            attrs: { type: "button", "data-action": "import-zip" },
            onClick: () => fileInput.click(),
          }),
          el("button", {
            className: "bs-btn",
            text: "Refresh",
            attrs: { type: "button", "data-action": "refresh-packages" },
            onClick: () => void this.loadPackages(),
          }),
        ]),
      ]),
    );
    panel.appendChild(fileInput);

    if (this.loading) {
      panel.appendChild(el("div", { className: "bs-muted", text: "Loading packages..." }));
    }

    for (const pkg of this._packages) {
      const card = el("div", {
        className: "bs-pkg-card",
        attrs: { "data-package-id": pkg.id },
      });
      card.appendChild(
        el("div", { className: "bs-header" }, [
          el("div", { className: "bs-row" }, [
            el("strong", { text: pkg.name ?? pkg.id }),
            el("span", { className: "bs-badge", text: pkg.kind }),
            el("span", { className: "bs-badge", text: pkg.layer }),
            el("span", { className: "bs-muted", text: `v${pkg.version}` }),
          ]),
          el("div", { className: "bs-row" }, [
            pkg.kind === "skin"
              ? el("button", {
                  className: "bs-btn",
                  text: "Activate Skin",
                  attrs: { type: "button", "data-action": "activate-skin" },
                  onClick: () => void this.client.skin_activate({ skin_id: pkg.id }),
                })
              : null,
            pkg.layer === "local"
              ? el("button", {
                  className: "bs-btn",
                  text: "Rollback",
                  attrs: { type: "button", "data-action": "rollback-package" },
                  onClick: () =>
                    void this.rollback(pkg.id, pkg.snapshots?.[0]?.snapshot_id),
                })
              : null,
            pkg.layer === "local"
              ? el("button", {
                  className: "bs-btn",
                  text: "Submit Upstream PR",
                  attrs: { type: "button", "data-action": "open-pr-form" },
                  onClick: () => {
                    this.prTargetId = pkg.id;
                    this.prFields.branch_name = `contrib/${pkg.id}`;
                    this.prFields.title = `Update ${pkg.name ?? pkg.id}`;
                    this.render();
                  },
                })
              : null,
          ]),
        ]),
      );

      if (pkg.upgrade_status.status === "graduation_ready") {
        card.appendChild(
          el("div", { className: "bs-banner", attrs: { "data-testid": "graduation-banner" } }, [
            el("div", { className: "bs-header" }, [
              el("span", {
                text: `Override Graduation Ready: your local override matches bundled upstream.`,
              }),
              el("button", {
                className: "bs-btn bs-btn-success",
                text: "Graduate Override",
                attrs: { type: "button", "data-action": "graduate-override" },
                onClick: () => void this.graduateOverride(pkg.id),
              }),
            ]),
          ]),
        );
      } else if (pkg.upgrade_status.status === "merge_required") {
        card.appendChild(
          el("div", { className: "bs-banner" }, [
            el("span", {
              text: `Upstream update available (3-way merge required). Local override remains active.`,
            }),
          ]),
        );
      }

      if (this.prTargetId === pkg.id) {
        const prForm = el("div", { className: "bs-pr-form" });
        const mkInput = (
          key: keyof typeof this.prFields,
          placeholder: string,
        ): HTMLInputElement => {
          const inp = el("input", {
            className: "bs-input",
            attrs: { type: "text", placeholder, "data-pr-field": key },
          });
          inp.value = this.prFields[key];
          inp.addEventListener("input", () => {
            this.prFields[key] = inp.value;
          });
          return inp;
        };
        prForm.appendChild(mkInput("upstream_owner", "Upstream Owner"));
        prForm.appendChild(mkInput("upstream_repo", "Upstream Repo"));
        prForm.appendChild(mkInput("branch_name", "Branch Name"));
        prForm.appendChild(mkInput("title", "PR Title"));
        const bodyTa = el("textarea", {
          className: "bs-textarea",
          attrs: { placeholder: "PR description (sanitized automatically)", "data-pr-field": "body" },
        });
        bodyTa.value = this.prFields.body;
        bodyTa.addEventListener("input", () => {
          this.prFields.body = bodyTa.value;
        });
        prForm.appendChild(bodyTa);
        prForm.appendChild(
          el("div", { className: "bs-row" }, [
            el("button", {
              className: "bs-btn bs-btn-primary",
              text: "Submit Sanitized PR",
              attrs: { type: "button", "data-action": "submit-upstream-pr" },
              onClick: () => void this.submitUpstreamPr(),
            }),
            el("button", {
              className: "bs-btn",
              text: "Cancel",
              attrs: { type: "button" },
              onClick: () => {
                this.prTargetId = null;
                this.render();
              },
            }),
          ]),
        );
        card.appendChild(prForm);
      }

      panel.appendChild(card);
    }

    if (this.errorMsg) {
      panel.appendChild(el("div", { className: "bs-error", text: this.errorMsg }));
    }
    if (this.statusMsg) {
      panel.appendChild(el("div", { className: "bs-muted", text: this.statusMsg }));
    }
    this.bodyEl.appendChild(panel);
  }
}
