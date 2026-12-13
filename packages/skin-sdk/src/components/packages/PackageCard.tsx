import type { ReactNode } from "react";
import type { PackageReview, PackageSummary } from "../../types.js";

export interface PackageCardProps {
  pkg: PackageSummary;
  onActivateSkin: () => void;
  /** Runs the Core security review of an installed package again. */
  onReview: () => void;
  onRollback: () => void;
  onGraduate: () => void;
  onOpenPrForm: () => void;
  /** The pull request form, while it is open for this package. */
  children?: ReactNode;
}

/**
 * One package: its layer and version, its security review, the actions its layer allows, and
 * its upgrade state.
 */
export function PackageCard(props: PackageCardProps): ReactNode {
  const { pkg } = props;
  const isLocal = pkg.layer === "local";
  const isInstalled = pkg.layer === "installed";
  return (
    <div className="bs-pkg-card" data-package-id={pkg.id}>
      <div className="bs-header">
        <div className="bs-row">
          <strong>{pkg.name ?? pkg.id}</strong>
          <span className="bs-badge">{pkg.kind}</span>
          <span className="bs-badge">{pkg.layer}</span>
          <span className="bs-muted">{`v${pkg.version}`}</span>
          {isInstalled && (
            <span className="bs-badge" data-testid="review-status">
              {pkg.trusted ? "reviewed" : "not reviewed"}
            </span>
          )}
        </div>
        <div className="bs-row">
          {isInstalled && (
            <button
              type="button"
              className="bs-btn"
              data-action="review-package"
              onClick={props.onReview}
            >
              Review
            </button>
          )}
          {pkg.kind === "skin" && pkg.trusted && (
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

      {isInstalled && !pkg.trusted && <ReviewNotice review={pkg.review} />}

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

/** Why an installed package does not run: no review of its current files, or a failed one. */
function ReviewNotice(props: { review?: PackageReview | null }): ReactNode {
  const { review } = props;
  if (!review) {
    return (
      <div className="bs-banner" data-testid="review-notice">
        Not reviewed: its files have no passing security review, so it does not run.
      </div>
    );
  }
  return (
    <div className="bs-banner" data-testid="review-notice">
      <div>{`Security review failed: ${review.summary}`}</div>
      {review.findings.length > 0 && <ReviewFindings review={review} />}
    </div>
  );
}

/** The findings of a security review, one line each. */
function ReviewFindings(props: { review: PackageReview }): ReactNode {
  return (
    <ul className="bs-review-findings">
      {props.review.findings.map((f, i) => (
        <li key={i}>{`${f.severity}${f.file ? ` · ${f.file}` : ""}: ${f.issue}`}</li>
      ))}
    </ul>
  );
}
