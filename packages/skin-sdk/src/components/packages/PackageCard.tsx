import type { ReactNode } from "react";
import type { PackageSummary } from "../../types.js";

export interface PackageCardProps {
  pkg: PackageSummary;
  onActivateSkin: () => void;
  onRollback: () => void;
  onGraduate: () => void;
  onOpenPrForm: () => void;
  /** The pull request form, while it is open for this package. */
  children?: ReactNode;
}

/** One package: its layer and version, the actions its layer allows, and its upgrade state. */
export function PackageCard(props: PackageCardProps): ReactNode {
  const { pkg } = props;
  const isLocal = pkg.layer === "local";
  return (
    <div className="bs-pkg-card" data-package-id={pkg.id}>
      <div className="bs-header">
        <div className="bs-row">
          <strong>{pkg.name ?? pkg.id}</strong>
          <span className="bs-badge">{pkg.kind}</span>
          <span className="bs-badge">{pkg.layer}</span>
          <span className="bs-muted">{`v${pkg.version}`}</span>
        </div>
        <div className="bs-row">
          {pkg.kind === "skin" && (
            <button
              type="button"
              className="bs-btn"
              data-action="activate-skin"
              onClick={props.onActivateSkin}
            >
              Activate Skin
            </button>
          )}
          {isLocal && pkg.has_snapshots && (
            <button
              type="button"
              className="bs-btn"
              data-action="rollback-package"
              onClick={props.onRollback}
            >
              Rollback
            </button>
          )}
          {isLocal && (
            <button
              type="button"
              className="bs-btn"
              data-action="open-pr-form"
              onClick={props.onOpenPrForm}
            >
              Submit Upstream PR
            </button>
          )}
        </div>
      </div>

      {pkg.upgrade_status.status === "graduation_ready" && (
        <div className="bs-banner" data-testid="graduation-banner">
          <div className="bs-header">
            <span>Override Graduation Ready: your local override matches bundled upstream.</span>
            <button
              type="button"
              className="bs-btn bs-btn-success"
              data-action="graduate-override"
              onClick={props.onGraduate}
            >
              Graduate Override
            </button>
          </div>
        </div>
      )}
      {pkg.upgrade_status.status === "merge_required" && (
        <div className="bs-banner">
          <span>Upstream update available (3-way merge required). Local override remains active.</span>
        </div>
      )}

      {props.children}
    </div>
  );
}
