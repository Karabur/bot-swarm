import { useRef, useState, type ChangeEvent, type ReactNode } from "react";
import { useLoad } from "../../hooks/useLoad.js";
import { useSkinClient } from "../../sdk-context.js";
import type { PackageReview } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";
import { ApprovalSlot } from "../approvals/ApprovalSlot.js";
import { PackageCard } from "./PackageCard.js";
import { UpstreamPrForm } from "./UpstreamPrForm.js";
import { useUpstreamPr, type Notice } from "./useUpstreamPr.js";
import "./PackageManager.css";

/**
 * The packages of the three overlay layers (local, installed, bundled). It imports a `.zip`
 * (installed only after the Core security review passes), reviews an installed package again,
 * rolls a local package back, graduates a local override, and queues an upstream pull request.
 */
export function PackageManager(): ReactNode {
  const client = useSkinClient();
  const packages = useLoad(async () => {
    const list = await client.package_list_all();
    return Array.isArray(list) ? list : [];
  }, [client]);
  const [notice, setNotice] = useState<Notice | null>(null);
  const pr = useUpstreamPr(setNotice);
  const fileInput = useRef<HTMLInputElement>(null);

  /** Runs a package action, shows the status line it returns, and loads the list again. */
  async function run(action: () => Promise<string>): Promise<void> {
    setNotice(null);
    try {
      setNotice({ kind: "status", text: await action() });
      packages.reload();
    } catch (err) {
      setNotice({ kind: "error", text: errorMessage(err) });
    }
  }

  const importZip = (file: File): Promise<void> =>
    run(async () => {
      const res = await client.package_import_zip({
        filename: file.name,
        bytes_base64: await readAsBase64(file),
      });
      if (res.outcome === "validation_failed") {
        throw new Error(`Import rejected: ${res.errors.join("; ")}`);
      }
      if (res.outcome === "review_failed") {
        throw new Error(
          `Not installed: the security review of ${res.package_id} failed. ${reviewText(res.review)}`,
        );
      }
      return `Imported ${res.package_id} (${res.version}): the security review passed.`;
    });

  /** Runs the security review of `packageId` again. */
  const review = (packageId: string): Promise<void> =>
    run(async () => {
      const res = await client.package_review({ package_id: packageId });
      if (res.verdict !== "pass") {
        throw new Error(`The security review of ${packageId} failed. ${reviewText(res)}`);
      }
      return `The security review of ${packageId} passed.`;
    });

  /** Restores the latest snapshot of `packageId`. */
  const rollback = (packageId: string): Promise<void> =>
    run(async () => {
      const res = await client.package_rollback({ package_id: packageId });
      return `Rolled back ${res.package_id} to snapshot ${res.snapshot_id}`;
    });

  const graduate = (packageId: string): Promise<void> =>
    run(async () => {
      await client.package_graduate_override({ package_id: packageId });
      return `Graduated ${packageId} back to bundled release.`;
    });

  const activateSkin = (skinId: string): void => {
    client.skin_activate({ skin_id: skinId }).catch((err: unknown) => {
      setNotice({ kind: "error", text: errorMessage(err) });
    });
  };

  function onPickFile(event: ChangeEvent<HTMLInputElement>): void {
    const file = event.target.files?.[0];
    // An empty input lets the user pick the same file again.
    event.target.value = "";
    if (file) void importZip(file);
  }

  return (
    <div className="bs-root bs-panel bs-col bs-package-manager">
      <div className="bs-header">
        <h3 className="bs-title">Packages &amp; Overlay</h3>
        <div className="bs-row">
          <button
            type="button"
            className="bs-btn"
            data-action="import-zip"
            onClick={() => fileInput.current?.click()}
          >
            Import .zip
          </button>
          <button
            type="button"
            className="bs-btn"
            data-action="refresh-packages"
            onClick={packages.reload}
          >
            Refresh
          </button>
        </div>
      </div>
      {/* Core shows the approvals that belong to no Bot and no Project here. */}
      <ApprovalSlot packages />
      <input
        ref={fileInput}
        type="file"
        accept=".zip"
        hidden
        data-field="zip-upload"
        onChange={onPickFile}
      />

      {packages.loading && <div className="bs-muted">Loading packages...</div>}
      {(packages.data ?? []).map((pkg) => (
        <PackageCard
          key={pkg.id}
          pkg={pkg}
          onActivateSkin={() => activateSkin(pkg.id)}
          onReview={() => void review(pkg.id)}
          onRollback={() => void rollback(pkg.id)}
          onGraduate={() => void graduate(pkg.id)}
          onOpenPrForm={() => pr.open(pkg)}
        >
          {pr.targetId === pkg.id && (
            <UpstreamPrForm
              fields={pr.fields}
              onChange={pr.setField}
              onSubmit={() => void pr.submit()}
              onCancel={pr.close}
            />
          )}
        </PackageCard>
      ))}

      {packages.error && <div className="bs-error">{packages.error}</div>}
      {notice && (
        <div className={notice.kind === "error" ? "bs-error" : "bs-muted"}>{notice.text}</div>
      )}
    </div>
  );
}

/** The summary and the findings of a review, as one line. */
function reviewText(review: PackageReview): string {
  const findings = review.findings.map((f) => `${f.severity}${f.file ? ` ${f.file}` : ""}: ${f.issue}`);
  return [review.summary, ...findings].filter(Boolean).join(" · ");
}

/** The content of `file` as base64: the part of its data URL after the comma. */
function readAsBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const url = typeof reader.result === "string" ? reader.result : "";
      resolve(url.includes(",") ? url.split(",")[1] : url);
    };
    reader.onerror = () => reject(reader.error ?? new Error(`${file.name} could not be read.`));
    reader.readAsDataURL(file);
  });
}
